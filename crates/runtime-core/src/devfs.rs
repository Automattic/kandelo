//! Devfs implementation — synthetic /dev filesystem.
//!
//! Device files are handled as special-case opens in sys_open (match_virtual_device,
//! match_dev_fd, PTY paths). This module adds directory listing support so that
//! `ls /dev` and `ls /dev/pts` work by synthesizing getdents64 entries for all
//! known device nodes.

extern crate alloc;

use alloc::vec::Vec;
use kandelo_shared::mode::{S_IFDIR, S_IFLNK, S_IFSOCK};
use kandelo_shared::{Errno, WasmStat, device_groups};

use crate::syscalls::VirtualDevice;

/// Owner, group and permissions of a device. `stat` shows them, and `open`
/// checks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

impl Access {
    /// What a device has when the computer starts. Root owns them all.
    const fn first(device: VirtualDevice) -> Self {
        let (gid, mode) = match device {
            // What a person types, points at and pastes, passwords too.
            VirtualDevice::InputEvent { .. } | VirtualDevice::Mice | VirtualDevice::Clipboard => {
                (device_groups::INPUT, 0o660)
            }
            // What a person sees. The render node shows nothing.
            VirtualDevice::Fb0 | VirtualDevice::DriCard0 => (device_groups::VIDEO, 0o660),
            // What a person hears. Only so many programs can play at once.
            VirtualDevice::Dsp => (device_groups::AUDIO, 0o660),
            // The kernel log is readable by everyone and writable by no one: a write
            // is refused whoever asks, so the mode must not promise otherwise.
            VirtualDevice::Kmsg => (0, 0o444),
            _ => (0, 0o666),
        };
        Self { uid: 0, gid, mode }
    }
}

/// What `chmod` and `chown` changed, by device. It lasts until the computer
/// ends, as in the device file systems of Linux and the BSDs.
type Changes = [Option<Access>; 15];

#[cfg(not(test))]
static CHANGES: spin::Mutex<Changes> = spin::Mutex::new([None; 15]);
#[cfg(test)]
std::thread_local! {
    // Unit tests run side by side, each as a computer of its own.
    static CHANGES: spin::Mutex<Changes> = const { spin::Mutex::new([None; 15]) };
}

fn with_change<T>(device: VirtualDevice, run: impl FnOnce(&mut Option<Access>) -> T) -> T {
    // The handles count down from -1.
    let index = (-1 - device.host_handle()) as usize;
    #[cfg(not(test))]
    return run(&mut CHANGES.lock()[index]);
    #[cfg(test)]
    CHANGES.with(|changes| run(&mut changes.lock()[index]))
}

pub fn access(device: VirtualDevice) -> Access {
    with_change(device, |change| *change).unwrap_or(Access::first(device))
}

pub(crate) fn set_access(device: VirtualDevice, access: Access) {
    with_change(device, |change| *change = Some(access));
}

/// Open the devices that have a group to everyone. Only before the first
/// program: later it would undo what root has set.
pub(crate) fn open_to_everyone() {
    use VirtualDevice::*;
    for device in [InputEvent { device: 0 }, InputEvent { device: 1 }, Mice, Clipboard, Fb0, DriCard0, Dsp] {
        set_access(device, Access { mode: 0o666, ..Access::first(device) });
    }
}

#[cfg(test)]
pub(crate) fn reset_access() {
    CHANGES.with(|changes| *changes.lock() = [None; 15]);
}

/// Sentinel host_handle for devfs directory OFDs.
pub const DEVFS_DIR_HANDLE: i64 = -160;
pub(crate) const DEVFS_DEV: u64 = 5;

const DT_DIR: u8 = 4;
const DT_CHR: u8 = 2;
const DT_LNK: u8 = 10;
const DT_SOCK: u8 = 12;

/// Devfs directory entries that can be listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevfsEntry {
    /// /dev
    Root,
    /// /dev/pts
    PtsDir,
    /// /dev/mqueue
    MqueueDir,
    /// /dev/fd
    FdDir,
    /// /dev/input
    InputDir,
    /// /dev/dri
    DriDir,
    /// /dev/kandelo — Kandelo's own devices (the host clipboard)
    KandeloDir,
}

/// Whether `path` is inside the `/dev` namespace at all.
pub fn is_namespace_path(path: &[u8]) -> bool {
    path == b"/dev" || path.starts_with(b"/dev/")
}

/// Whether `path` names a `/dev` subtree that some OTHER kernel authority
/// serves.
///
/// `/dev/shm` is POSIX shared memory. It used to be the sole exception to
/// kernel ownership of this namespace, served by a host mount on both hosts;
/// it is now served by the in-kernel tmpfs, which owns `/tmp` and every other
/// scratch prefix. So the exception is no longer to KERNEL ownership, only to
/// ownership by this module — and the dispatch has to route it onward rather
/// than answering `ENOENT` for names devfs does not know.
pub fn is_delegated_path(path: &[u8]) -> bool {
    path == b"/dev/shm" || path.starts_with(b"/dev/shm/")
}

/// Whether `path` is the one name under `/dev` that `bind(2)` may create.
///
/// `/dev/log` is where `syslog(3)` connects a datagram socket (musl hardcodes
/// the path), so a syslog daemon has to be able to listen there. This is a
/// chosen design for a facility POSIX does not describe, and it is exactly one
/// name: `/dev` does not become writable. Every other new name under it still
/// fails with `EROFS`, and `/dev/log` itself cannot be created by anything but
/// `bind` (not `open(O_CREAT)`, `mknod`, `mkdir`, `symlink`, `link` or
/// `rename`), nor chmod'ed, chown'ed, or renamed.
///
/// This is deliberately not an extension of [`is_delegated_path`]. Delegation
/// hands a whole subtree to some other authority; devfs stays the authority
/// for `/dev/log`. Devfs owns only the name's existence, `stat(2)` and
/// `unlink(2)`. The endpoint (who is bound, who may connect, the datagram
/// queue) lives in the path-keyed unix socket registry like any other
/// pathname socket, and the name exists exactly while that registry holds an
/// entry for it: devfs keeps no second record that could disagree. A pathname
/// socket's entry survives the last close until `unlink`, which is what makes
/// the name behave like a socket inode.
pub fn is_bindable_socket_path(path: &[u8]) -> bool {
    path == b"/dev/log"
}

/// Whether a bindable socket name currently exists, i.e. has been bound and
/// not yet unlinked.
pub fn bindable_socket_exists(path: &[u8]) -> bool {
    is_bindable_socket_path(path)
        && unsafe { crate::unix_socket::global_unix_socket_registry() }.contains(path)
}

/// Release a bindable socket name (`unlink(2)`). The caller has already
/// resolved `path` and checked privilege; returns whether a name was removed.
pub fn unlink_bindable_socket(path: &[u8]) -> bool {
    is_bindable_socket_path(path)
        && unsafe { crate::unix_socket::global_unix_socket_registry() }.unregister(path)
}

/// Whether the kernel's devfs — not a host mount and not the rootfs overlay —
/// is the authority for `path`.
///
/// `rootfs::owns_path` consults this the same way it consults `tmpfs::owns_path`.
/// It used to rely instead on the host declaring `/dev` as a foreign prefix,
/// which made the overlay's view of a kernel-owned namespace depend on the
/// host's mount list.
pub fn owns_path(path: &[u8]) -> bool {
    is_namespace_path(path) && !is_delegated_path(path)
}

/// Match a resolved path to a devfs directory entry.
pub fn match_devfs_dir(path: &[u8]) -> Option<DevfsEntry> {
    match path {
        b"/dev" => Some(DevfsEntry::Root),
        b"/dev/pts" => Some(DevfsEntry::PtsDir),
        b"/dev/mqueue" => Some(DevfsEntry::MqueueDir),
        b"/dev/fd" => Some(DevfsEntry::FdDir),
        b"/dev/input" => Some(DevfsEntry::InputDir),
        b"/dev/dri" => Some(DevfsEntry::DriDir),
        b"/dev/kandelo" => Some(DevfsEntry::KandeloDir),
        _ => None,
    }
}

/// Match a resolved path to any devfs entry (directory or file) for stat purposes.
pub fn match_devfs_stat(path: &[u8]) -> Option<WasmStat> {
    if let Some(_entry) = match_devfs_dir(path) {
        return Some(WasmStat {
            st_dev: DEVFS_DEV,
            st_ino: devfs_ino(path),
            st_mode: S_IFDIR | 0o755,
            st_nlink: 2,
            st_uid: 0,
            st_gid: 0,
            st_size: 0,
            st_atime_sec: 0,
            st_atime_nsec: 0,
            st_mtime_sec: 0,
            st_mtime_nsec: 0,
            st_ctime_sec: 0,
            st_ctime_nsec: 0,
            _pad: 0,
            st_rdev: 0,
            st_blksize: crate::file_metadata::STREAM_IO_SIZE,
            st_blocks: 0,
        });
    }
    if bindable_socket_exists(path) {
        // The node carries no stored attributes of its own: mode and
        // timestamps are not recorded, so it reports what a logging socket
        // needs (connectable by anyone). Root owns it, as only root can bind
        // and unlink it. chmod and chown refuse with EROFS rather than
        // accepting a change nothing would remember.
        return Some(WasmStat {
            st_dev: 5,
            st_ino: devfs_ino(path),
            st_mode: S_IFSOCK | 0o666,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_size: 0,
            st_atime_sec: 0,
            st_atime_nsec: 0,
            st_mtime_sec: 0,
            st_mtime_nsec: 0,
            st_ctime_sec: 0,
            st_ctime_nsec: 0,
            _pad: 0,
            st_rdev: 0,
            st_blksize: crate::file_metadata::STREAM_IO_SIZE,
            st_blocks: 0,
        });
    }
    None
}

/// Build metadata for a synthetic symlink owned by devfs.
///
/// The inode comes from the same path-based namespace used by directory
/// entries, so repeated lstat calls and getdents report the same identity.
pub fn devfs_symlink_stat(path: &[u8], target_len: usize, uid: u32, gid: u32) -> WasmStat {
    WasmStat {
        st_dev: DEVFS_DEV,
        st_ino: devfs_ino(path),
        st_mode: S_IFLNK | 0o777,
        st_nlink: 1,
        st_uid: uid,
        st_gid: gid,
        st_size: target_len as u64,
        st_atime_sec: 0,
        st_atime_nsec: 0,
        st_mtime_sec: 0,
        st_mtime_nsec: 0,
        st_ctime_sec: 0,
        st_ctime_nsec: 0,
        _pad: 0,
        st_rdev: 0,
        st_blksize: crate::file_metadata::STREAM_IO_SIZE,
        st_blocks: 0,
    }
}

/// Open a devfs directory, creating an OFD with the sentinel handle.
/// Returns the new fd number.
pub fn devfs_open_dir(
    proc: &mut crate::process::Process,
    path: Vec<u8>,
    oflags: u32,
) -> Result<i32, Errno> {
    use crate::ofd::FileType;

    crate::syscalls::refuse_writable_directory(oflags)?;
    let creation_flags = 0o100 | 0o200 | 0o1000; // O_CREAT | O_EXCL | O_TRUNC
    let status_flags = oflags & !creation_flags;
    let fd_flags = if oflags & 0o2000000 != 0 { 1 } else { 0 }; // O_CLOEXEC -> FD_CLOEXEC
    proc.open_descriptor(FileType::Directory, status_flags, &path, fd_flags, |_, description| {
        description.dir_host_handle = DEVFS_DIR_HANDLE;
        Ok(DEVFS_DIR_HANDLE)
    })
}

/// Generate getdents64 entries for a devfs directory.
/// Returns (bytes_written, new_offset, exhausted).
pub fn devfs_getdents64(
    proc: &crate::process::Process,
    path: &[u8],
    buf: &mut [u8],
    offset: i64,
) -> Result<(usize, i64, bool), Errno> {
    let entry = match_devfs_dir(path).ok_or(Errno::ENOENT)?;
    let entries = dir_entries(proc, &entry)?;
    crate::procfs::write_virtual_dirents64(buf, offset, devfs_ino(path), 1, &entries)
}

/// Build directory entries for a devfs directory.
pub(crate) fn dir_entries(
    proc: &crate::process::Process,
    entry: &DevfsEntry,
) -> Result<crate::procfs::VirtualDirectoryEntries, Errno> {
    let mut entries = crate::IoBuffer::new();

    match entry {
        DevfsEntry::Root => {
            // Character devices
            entries.try_push((crate::IoBuffer::copy_from(b"null")?, DT_CHR, devfs_ino(b"/dev/null")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"zero")?, DT_CHR, devfs_ino(b"/dev/zero")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"full")?, DT_CHR, devfs_ino(b"/dev/full")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"random")?, DT_CHR, devfs_ino(b"/dev/random")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"urandom")?, DT_CHR, devfs_ino(b"/dev/urandom")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"tty")?, DT_CHR, devfs_ino(b"/dev/tty")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"console")?, DT_CHR, devfs_ino(b"/dev/console")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"ptmx")?, DT_CHR, devfs_ino(b"/dev/ptmx")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"fb0")?, DT_CHR, devfs_ino(b"/dev/fb0")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"dsp")?, DT_CHR, devfs_ino(b"/dev/dsp")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"kmsg")?, DT_CHR, devfs_ino(b"/dev/kmsg")))?;

            // A socket name, present while a syslog daemon holds it bound.
            if bindable_socket_exists(b"/dev/log") {
                entries.try_push((crate::IoBuffer::copy_from(b"log")?, DT_SOCK, devfs_ino(b"/dev/log")))?;
            }

            // Symlinks
            entries.try_push((crate::IoBuffer::copy_from(b"stdin")?, DT_LNK, devfs_ino(b"/dev/stdin")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"stdout")?, DT_LNK, devfs_ino(b"/dev/stdout")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"stderr")?, DT_LNK, devfs_ino(b"/dev/stderr")))?;

            // Subdirectories
            entries.try_push((crate::IoBuffer::copy_from(b"fd")?, DT_DIR, devfs_ino(b"/dev/fd")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"pts")?, DT_DIR, devfs_ino(b"/dev/pts")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"shm")?, DT_DIR, devfs_ino(b"/dev/shm")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"mqueue")?, DT_DIR, devfs_ino(b"/dev/mqueue")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"input")?, DT_DIR, devfs_ino(b"/dev/input")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"dri")?, DT_DIR, devfs_ino(b"/dev/dri")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"kandelo")?, DT_DIR, devfs_ino(b"/dev/kandelo")))?;
        }
        DevfsEntry::KandeloDir => {
            if cfg!(feature = "vfs-events") {
                entries.try_push((crate::IoBuffer::copy_from(b"fs-events")?, DT_CHR, devfs_ino(b"/dev/kandelo/fs-events")))?;
            }
            // /dev/kandelo/clipboard — host clipboard text for the guest's
            // clipboard agent (crate::clipboard).
            entries.try_push((
                crate::IoBuffer::copy_from(b"clipboard")?,
                DT_CHR,
                devfs_ino(b"/dev/kandelo/clipboard"),
            ))?;
        }
        DevfsEntry::InputDir => {
            // /dev/input/mice — Linux-compatible PS/2 mouse stream.
            entries.try_push((crate::IoBuffer::copy_from(b"mice")?, DT_CHR, devfs_ino(b"/dev/input/mice")))?;
            // /dev/input/event0 — keyboard evdev (plan 5).
            // /dev/input/event1 — pointer evdev.
            entries.try_push((crate::IoBuffer::copy_from(b"event0")?, DT_CHR, devfs_ino(b"/dev/input/event0")))?;
            entries.try_push((crate::IoBuffer::copy_from(b"event1")?, DT_CHR, devfs_ino(b"/dev/input/event1")))?;
        }
        DevfsEntry::DriDir => {
            // /dev/dri/card0 — KMS / display side.
            // /dev/dri/renderD128 — render / GPU side.
            entries.try_push((crate::IoBuffer::copy_from(b"card0")?, DT_CHR, devfs_ino(b"/dev/dri/card0")))?;
            entries.try_push((
                crate::IoBuffer::copy_from(b"renderD128")?,
                DT_CHR,
                devfs_ino(b"/dev/dri/renderD128"),
            ))?;
        }
        DevfsEntry::PtsDir => {
            // List active PTY slaves
            for i in 0..crate::pty::MAX_PTYS {
                if let Some(pty) = crate::pty::get_pty(i) {
                    if pty.slave_refs > 0 || pty.master_refs > 0 {
                        let name = crate::IoBuffer::formatted(format_args!("{}", i))?;
                        entries.try_push((name, DT_CHR, devfs_ino(b"/dev/pts/0") + i as u64))?;
                    }
                }
            }
        }
        DevfsEntry::FdDir => {
            // List open file descriptors for this process
            for fd in 0..1024i32 {
                if proc.fd_table.get(fd).is_ok() {
                    let name = crate::IoBuffer::formatted(format_args!("{}", fd))?;
                    let path = crate::IoBuffer::formatted(format_args!("/dev/fd/{}", fd))?;
                    entries.try_push((name, DT_LNK, devfs_ino(&path)))?;
                }
            }
        }
        DevfsEntry::MqueueDir => {
            // Empty directories for now
        }
    }

    Ok(entries)
}

/// Compute a stable inode number from a device path.
fn devfs_ino(path: &[u8]) -> u64 {
    // Simple hash to generate unique inodes
    let mut h: u64 = 0xDE0100;
    for &b in path {
        h = h.wrapping_mul(31).wrapping_add(b as u64);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_admission_failure_does_not_publish_an_empty_or_partial_listing() {
        let proc = crate::process::Process::new(1);
        let mut output = [0xa5u8; 256];
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert_eq!(dir_entries(&proc, &DevfsEntry::Root), Err(Errno::ENOMEM));
            assert_eq!(devfs_getdents64(&proc, b"/dev", &mut output, 0), Err(Errno::ENOMEM));
            assert_eq!(output, [0xa5; 256]);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        assert!(!dir_entries(&proc, &DevfsEntry::Root).unwrap().is_empty());
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    fn dirent_len(name: &[u8]) -> usize {
        (19 + name.len() + 1 + 7) & !7
    }

    fn decode_dirents(buf: &[u8]) -> Vec<(Vec<u8>, i64)> {
        let mut entries = Vec::new();
        let mut pos = 0usize;
        while pos < buf.len() {
            assert!(buf.len() - pos >= 19, "truncated dirent header at {pos}");
            let d_off = i64::from_le_bytes(buf[pos + 8..pos + 16].try_into().unwrap());
            let reclen = u16::from_le_bytes(buf[pos + 16..pos + 18].try_into().unwrap()) as usize;
            assert!(reclen >= 20, "invalid dirent record length {reclen}");
            assert!(pos + reclen <= buf.len(), "dirent extends past result");
            let name_start = pos + 19;
            let name_end = buf[name_start..pos + reclen]
                .iter()
                .position(|byte| *byte == 0)
                .map(|end| name_start + end)
                .expect("dirent name is not NUL-terminated");
            entries.push((buf[name_start..name_end].to_vec(), d_off));
            pos += reclen;
        }
        entries
    }

    #[test]
    fn test_match_devfs_dir() {
        assert_eq!(match_devfs_dir(b"/dev"), Some(DevfsEntry::Root));
        assert_eq!(match_devfs_dir(b"/dev/pts"), Some(DevfsEntry::PtsDir));
        // `/dev/shm` is NOT a devfs entry: the in-kernel tmpfs serves it, and
        // devfs answering for it would shadow the mount with an empty
        // directory that never lists anything.
        assert_eq!(match_devfs_dir(b"/dev/shm"), None);
        assert_eq!(match_devfs_dir(b"/dev/mqueue"), Some(DevfsEntry::MqueueDir));
        assert_eq!(match_devfs_dir(b"/dev/fd"), Some(DevfsEntry::FdDir));
        assert_eq!(match_devfs_dir(b"/dev/null"), None);
        assert_eq!(match_devfs_dir(b"/tmp"), None);
    }

    #[test]
    fn test_match_devfs_stat() {
        let st = match_devfs_stat(b"/dev").unwrap();
        assert_eq!(st.st_dev, 5);
        assert_eq!(st.st_mode & 0o170000, S_IFDIR);
        assert_eq!(st.st_mode & 0o777, 0o755);

        let st = match_devfs_stat(b"/dev/pts").unwrap();
        assert_eq!(st.st_uid, 0);
        assert_eq!(st.st_mode & 0o170000, S_IFDIR);

        assert!(match_devfs_stat(b"/dev/null").is_none());
    }

    #[test]
    fn exactly_one_name_under_dev_is_bindable() {
        assert!(is_bindable_socket_path(b"/dev/log"));
        for other in [
            b"/dev".as_slice(),
            b"/dev/",
            b"/dev/logs",
            b"/dev/Log",
            b"/dev/log/",
            b"/dev/log/x",
            b"/dev/syslog",
            b"/dev/null",
            b"/dev/shm/log",
            b"/dev/kandelo/log",
            b"/tmp/log",
            b"/log",
        ] {
            assert!(!is_bindable_socket_path(other), "{:?}", core::str::from_utf8(other));
        }
        // It stays a devfs name, not a delegated subtree.
        assert!(owns_path(b"/dev/log"));
        assert!(!is_delegated_path(b"/dev/log"));
    }

    #[test]
    fn test_devfs_ino_uniqueness() {
        let ino1 = devfs_ino(b"/dev/null");
        let ino2 = devfs_ino(b"/dev/zero");
        let ino3 = devfs_ino(b"/dev/urandom");
        assert_ne!(ino1, ino2);
        assert_ne!(ino2, ino3);
        assert_ne!(ino1, ino3);
    }

    #[test]
    fn devfs_symlink_stat_uses_directory_entry_inode() {
        let st = devfs_symlink_stat(b"/dev/stdin", 9, 1000, 1001);
        assert_eq!(st.st_dev, 5);
        assert_eq!(st.st_ino, devfs_ino(b"/dev/stdin"));
        assert_eq!(st.st_mode & 0o170000, S_IFLNK);
        assert_eq!(st.st_size, 9);
        assert_eq!(st.st_uid, 1000);
        assert_eq!(st.st_gid, 1001);
    }

    #[test]
    fn fd_directory_entry_inode_matches_symlink_stat() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::FdDir).unwrap();
        let (_, entry_type, entry_ino) = entries
            .iter()
            .find(|(name, _, _)| name.as_slice() == b"0")
            .expect("stdin missing from /dev/fd");
        let st = devfs_symlink_stat(b"/dev/fd/0", 10, 0, 0);
        assert_eq!(*entry_type, DT_LNK);
        assert_eq!(*entry_ino, st.st_ino);
    }

    #[test]
    fn fb0_is_listed_in_dev_dir() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        let names: Vec<&[u8]> = entries.iter().map(|(n, _, _)| n.as_slice()).collect();
        assert!(
            names.iter().any(|n| *n == b"fb0"),
            "fb0 missing from /dev listing: {:?}",
            names
        );
        // Listed as a character device.
        for (name, dtype, _) in entries.iter() {
            if name == b"fb0" {
                assert_eq!(*dtype, DT_CHR);
            }
        }
    }

    #[test]
    fn input_dir_is_listed_under_dev() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        let mut found = false;
        for (name, dtype, _) in entries.iter() {
            if name.as_slice() == b"input" {
                assert_eq!(*dtype, DT_DIR);
                found = true;
            }
        }
        assert!(found, "input subdir missing from /dev listing");
    }

    #[test]
    fn dsp_is_listed_in_dev_dir() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        let mut found = false;
        for (name, dtype, _) in entries.iter() {
            if name.as_slice() == b"dsp" {
                assert_eq!(*dtype, DT_CHR);
                found = true;
            }
        }
        assert!(found, "dsp missing from /dev listing");
    }

    #[test]
    fn dri_dir_is_listed_under_dev() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        let mut found = false;
        for (name, dtype, _) in entries.iter() {
            if name.as_slice() == b"dri" {
                assert_eq!(*dtype, DT_DIR);
                found = true;
            }
        }
        assert!(found, "dri subdir missing from /dev listing");
    }

    #[test]
    fn kandelo_dir_lists_the_clipboard_device() {
        let proc = crate::process::Process::new(1);
        let root = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        assert!(root.iter().any(|(n, t, _)| n.as_slice() == b"kandelo" && *t == DT_DIR));
        let entries = dir_entries(&proc, &DevfsEntry::KandeloDir).unwrap();
        let names: Vec<&[u8]> = entries.iter().map(|(n, _, _)| n.as_slice()).collect();
        if cfg!(feature = "vfs-events") {
            assert_eq!(names, [b"fs-events".as_slice(), b"clipboard"]);
        } else {
            assert_eq!(names, [b"clipboard".as_slice()]);
        }
        assert_eq!(entries[0].1, DT_CHR);
        let st = match_devfs_stat(b"/dev/kandelo").unwrap();
        assert_eq!(st.st_mode & 0o170000, S_IFDIR);
    }

    #[test]
    fn dri_dir_lists_card0_and_renderd128() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::DriDir).unwrap();
        let names: Vec<&[u8]> = entries.iter().map(|(n, _, _)| n.as_slice()).collect();
        assert!(names.iter().any(|n| *n == b"card0"));
        assert!(names.iter().any(|n| *n == b"renderD128"));
        for (_, dtype, _) in entries.iter() {
            assert_eq!(*dtype, DT_CHR);
        }
        let st = match_devfs_stat(b"/dev/dri").unwrap();
        assert_eq!(st.st_mode & 0o170000, S_IFDIR);
    }

    #[test]
    fn mice_is_listed_in_dev_input_dir() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::InputDir).unwrap();
        let mut found = false;
        for (name, dtype, _) in entries.iter() {
            if name.as_slice() == b"mice" {
                assert_eq!(*dtype, DT_CHR);
                found = true;
            }
        }
        assert!(found, "mice missing from /dev/input listing");
        // /dev/input itself stats as a directory.
        let st = match_devfs_stat(b"/dev/input").unwrap();
        assert_eq!(st.st_mode & 0o170000, S_IFDIR);
    }

    #[test]
    fn devfs_getdents64_retries_one_byte_short_synthetic_entry_at_exact_cookie() {
        let proc = crate::process::Process::new(1);
        let dot_len = dirent_len(b".");
        let mut too_short = vec![0u8; dot_len - 1];

        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut too_short, 0),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; dot_len];
        let (bytes, cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut exact, 0).unwrap();
        assert_eq!(bytes, dot_len);
        assert_eq!(cookie, 1);
        assert!(!exhausted);
        assert_eq!(decode_dirents(&exact[..bytes]), vec![(b".".to_vec(), 1)]);

        // A too-small call that starts at `..` is also an error, and a retry
        // from the unchanged cookie returns that exact record.
        let dotdot_len = dirent_len(b"..");
        let mut too_short = vec![0u8; dotdot_len - 1];
        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut too_short, cookie),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; dotdot_len];
        let (bytes, cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut exact, cookie).unwrap();
        assert_eq!(bytes, dotdot_len);
        assert_eq!(cookie, 2);
        assert!(!exhausted);
        assert_eq!(decode_dirents(&exact[..bytes]), vec![(b"..".to_vec(), 2)]);
    }

    #[test]
    fn devfs_getdents64_retries_one_byte_short_real_entry_at_exact_cookie() {
        let proc = crate::process::Process::new(1);
        let null_len = dirent_len(b"null");
        let mut too_short = vec![0u8; null_len - 1];

        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut too_short, 2),
            Err(Errno::EINVAL)
        );

        let mut exact = vec![0u8; null_len];
        let (bytes, cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut exact, 2).unwrap();
        assert_eq!(bytes, null_len);
        assert_eq!(cookie, 3);
        assert!(!exhausted);
        assert_eq!(
            decode_dirents(&exact[..bytes]),
            vec![(b"null".to_vec(), 3)]
        );
    }

    #[test]
    fn devfs_getdents64_returns_a_short_prefix_and_resumes_without_loss() {
        let proc = crate::process::Process::new(1);
        let mut full_buf = [0u8; 4096];
        let (full_bytes, end_cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut full_buf, 0).unwrap();
        assert!(exhausted);
        let expected = decode_dirents(&full_buf[..full_bytes]);

        // Fit `.`, `..`, and `null`, then leave the buffer one byte short of
        // `zero`. Complete records are a valid short read and must be kept.
        let prefix_len = dirent_len(b".") + dirent_len(b"..") + dirent_len(b"null");
        let mut prefix_buf = vec![0u8; prefix_len + dirent_len(b"zero") - 1];
        let (prefix_bytes, resume_cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut prefix_buf, 0).unwrap();
        assert_eq!(prefix_bytes, prefix_len);
        assert_eq!(resume_cookie, 3);
        assert!(!exhausted);

        let mut suffix_buf = [0u8; 4096];
        let (suffix_bytes, resumed_end, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut suffix_buf, resume_cookie).unwrap();
        assert!(exhausted);
        assert_eq!(resumed_end, end_cookie);

        let mut resumed = decode_dirents(&prefix_buf[..prefix_bytes]);
        resumed.extend(decode_dirents(&suffix_buf[..suffix_bytes]));
        assert_eq!(resumed, expected);
        assert_eq!(
            resumed.iter().map(|(_, d_off)| *d_off).collect::<Vec<_>>(),
            (1..=end_cookie).collect::<Vec<_>>()
        );
    }

    #[test]
    fn devfs_getdents64_exact_last_entry_and_eof_preserve_cookies() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::Root).unwrap();
        let end_cookie = i64::try_from(entries.len()).unwrap() + 2;
        let last_name = entries.last().unwrap().0.as_slice().to_vec();
        let mut exact = vec![0u8; dirent_len(&last_name)];

        let (bytes, cookie, exhausted) =
            devfs_getdents64(&proc, b"/dev", &mut exact, end_cookie - 1).unwrap();
        assert_eq!(bytes, exact.len());
        assert_eq!(cookie, end_cookie);
        assert!(exhausted);
        assert_eq!(
            decode_dirents(&exact[..bytes]),
            vec![(last_name, end_cookie)]
        );

        let mut empty = [];
        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut empty, end_cookie),
            Ok((0, end_cookie, true))
        );
        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut empty, i64::MAX),
            Ok((0, i64::MAX, true))
        );
        assert_eq!(
            devfs_getdents64(&proc, b"/dev", &mut empty, -1),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn event0_and_event1_listed_in_dev_input_dir() {
        let proc = crate::process::Process::new(1);
        let entries = dir_entries(&proc, &DevfsEntry::InputDir).unwrap();
        let names: Vec<&[u8]> = entries.iter().map(|(n, _, _)| n.as_slice()).collect();
        assert!(names.iter().any(|n| *n == b"event0"), "event0 missing: {:?}", names);
        assert!(names.iter().any(|n| *n == b"event1"), "event1 missing: {:?}", names);
        // event2 deliberately NOT synthesised.
        assert!(!names.iter().any(|n| *n == b"event2"));
        for (name, dtype, _) in entries.iter() {
            if name.as_slice() == b"event0" || name.as_slice() == b"event1" {
                assert_eq!(*dtype, DT_CHR);
            }
        }
    }
}
