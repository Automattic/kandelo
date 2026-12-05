//! Stable mapping handles for regular files the kernel owns.
//!
//! A `MAP_SHARED` mapping must keep reaching the same file after the
//! descriptor that created it is closed, and after the file is unlinked or
//! renamed (POSIX: `mmap` adds a reference to the file that a later `close`
//! does not remove). The shared-mapping table
//! ([`crate::memory::SharedMappingTable`]) therefore keys each backing on a
//! *stable handle* it can read, write and keep alive on its own, never on a
//! guest descriptor number a later `close` or `dup2` could retire or repoint.
//!
//! For the files the kernel owns itself — the root filesystem, the tmpfs
//! scratch mounts (`/tmp`, `/dev/shm`, ...) and memfds — that handle is a
//! *kernel mapping handle*, defined here. Rootfs and tmpfs file handles are
//! already per-inode and machine-unique, so they serve as-is. A memfd handle
//! is a small negative index that collides with the other descriptor-backing
//! tables (eventfd, timerfd, ...), so it is moved into its own band.
//!
//! Each object also reports a *content generation* that its storage layer
//! advances on every write, truncation and `O_TRUNC` open. Because every
//! writer of these files runs in the kernel, comparing it detects descriptor
//! I/O. Truncation also notifies the mapping table at publication so a later
//! growth cannot conceal an intervening shrink from pending dirty bytes.

use alloc::string::String;
use wasm_posix_shared::Errno;

use crate::descriptor_backing::with_memfds;
use crate::ofd::FileType;
use crate::process::HostIO;

/// Base of the memfd mapping-handle band, encoded like the rootfs and tmpfs
/// bands as `-(BASE + index)`. Disjoint from both (`2e9`, `4e9`) and from
/// `SYNTHETIC_REGULAR_HANDLE_BASE` (`1e9`).
const MEMFD_MAPPING_HANDLE_BASE: i64 = 6_000_000_000;

/// Width of each handle band; matches the inode-index space of rootfs/tmpfs.
const BAND_WIDTH: i64 = 1_000_000_000;

enum Object {
    Rootfs(i64),
    Tmpfs(i64),
    MemFd(usize),
    Executable(i64),
}

fn decode(handle: i64) -> Result<Object, Errno> {
    if crate::executable_backing::is_executable_handle(handle) { return Ok(Object::Executable(handle)); }
    if crate::rootfs::is_rootfs_file_handle(handle) {
        return Ok(Object::Rootfs(handle));
    }
    if crate::tmpfs::is_tmpfs_file_handle(handle) {
        return Ok(Object::Tmpfs(handle));
    }
    let offset = handle
        .checked_neg()
        .and_then(|value| value.checked_sub(MEMFD_MAPPING_HANDLE_BASE))
        .filter(|value| (0..BAND_WIDTH).contains(value))
        .ok_or(Errno::EBADF)?;
    usize::try_from(offset)
        .map(Object::MemFd)
        .map_err(|_| Errno::EBADF)
}

/// The kernel mapping handle for an open description, or `None` when the
/// description is not a regular file the kernel owns.
pub fn mapping_handle_for(file_type: FileType, host_handle: i64) -> Option<i64> {
    match file_type {
        FileType::Regular
            if crate::rootfs::is_rootfs_file_handle(host_handle)
                || crate::tmpfs::is_tmpfs_file_handle(host_handle) =>
        {
            Some(host_handle)
        }
        FileType::Regular if crate::executable_backing::is_executable_handle(host_handle) => Some(host_handle),
        FileType::MemFd => {
            // A memfd OFD carries `-(index + 1)`.
            let index = host_handle.checked_neg()?.checked_sub(1)?;
            if !(0..BAND_WIDTH).contains(&index) {
                return None;
            }
            Some(-(MEMFD_MAPPING_HANDLE_BASE + index))
        }
        _ => None,
    }
}

/// Whether `handle` is a kernel mapping handle rather than a host handle.
pub fn is_kernel_mapping_handle(handle: i64) -> bool {
    decode(handle).is_ok()
}

pub(crate) fn notify_truncated(file_type: FileType, host_handle: i64, size: u64) {
    if let Some(handle) = mapping_handle_for(file_type, host_handle) {
        unsafe { crate::memory::global_shared_mapping_table() }.notify_file_truncated(handle, size);
    }
}

/// The backing key for a kernel mapping handle.
///
/// The handle names one live object for as long as a backing pins it, so it
/// is a complete identity on its own; no `(st_dev, st_ino)` pair is needed,
/// and none is trusted (memfds report a synthetic inode in a shared device).
pub fn identity_key(handle: i64) -> Option<String> {
    is_kernel_mapping_handle(handle).then(|| alloc::format!("kernel:{handle}"))
}

pub(crate) fn inode_generation(handle: i64) -> Option<u64> {
    match decode(handle).ok()? {
        // Inode numbers in these namespaces are allocated monotonically.
        Object::Rootfs(_) | Object::Tmpfs(_) => Some(0),
        Object::MemFd(index) => with_memfds(|table| table.generation(index)),
        Object::Executable(_) => None,
    }
}

/// File types eligible for direct in-memory group storage. Persistent rootfs
/// files retain their separate immutable-read lease policy.
pub(crate) fn supports_group_storage(handle: i64) -> bool {
    matches!(decode(handle), Ok(Object::Tmpfs(_) | Object::MemFd(_)))
}

pub(crate) fn prepare_group_storage(handle: i64, group: u32, id: u64, mapped_len: usize)
    -> Result<crate::memory::GroupSharedMapping, Errno> {
    match decode(handle)? {
        Object::Tmpfs(handle) => crate::tmpfs::prepare_group_storage(handle, group, id, mapped_len),
        Object::MemFd(index) => with_memfds(|table| {
            let pins = table.mapping_pin_count(index).ok_or(Errno::EBADF)?;
            table.get_mut(index).ok_or(Errno::EBADF)?.prepare_group_storage(group, id, mapped_len, pins)
        }),
        _ => Err(Errno::EOPNOTSUPP),
    }
}

pub(crate) fn group_storage_committed(handle: i64) -> bool {
    match decode(handle) {
        Ok(Object::Tmpfs(handle)) => crate::tmpfs::group_storage_committed(handle),
        Ok(Object::MemFd(index)) => with_memfds(|table| table.get(index).is_some_and(|backing| backing.group_storage_committed())),
        _ => false,
    }
}

pub fn group_storage_alive(group: u32, id: u64) -> bool {
    crate::tmpfs::group_storage_alive(group, id)
        || with_memfds(|table| table.iter_mut().any(|(_, backing)| backing.group_storage_alive(group, id)))
}

pub(crate) fn commit_group_storage(handle: i64, id: u64) -> Result<(), Errno> {
    match decode(handle)? {
        Object::Tmpfs(handle) => crate::tmpfs::commit_group_storage(handle, id),
        Object::MemFd(index) => with_memfds(|table| table.get_mut(index).ok_or(Errno::EBADF)?.commit_group_storage(id)),
        _ => Err(Errno::EOPNOTSUPP),
    }
}

pub(crate) fn cancel_group_storage(handle: i64, id: u64) {
    match decode(handle) {
        Ok(Object::Tmpfs(handle)) => crate::tmpfs::cancel_group_storage(handle, id),
        Ok(Object::MemFd(index)) => with_memfds(|table| {
            if let Some(backing) = table.get_mut(index) { backing.cancel_group_storage(id); }
        }),
        _ => (),
    }
}

/// Positional read.
pub fn pread(
    handle: i64,
    offset: u64,
    dst: &mut [u8],
    host: &mut dyn HostIO,
) -> Result<usize, Errno> {
    let offset = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
    match decode(handle)? {
        Object::Executable(handle) => crate::executable_backing::read(handle, offset, dst, host),
        Object::Rootfs(h) => crate::rootfs::read(h, offset, dst, |req, buf| match req {
            crate::rootfs::ByteReq::Deferred { uri, offset, size } => {
                host.fetch_deferred(&uri, buf, offset, size)
            }
            crate::rootfs::ByteReq::DiscardDeferred { uri } => {
                host.discard_deferred(&uri);
                Ok(0)
            }
            crate::rootfs::ByteReq::Image { offset } => host.image_read(buf, offset),
        }),
        Object::Tmpfs(h) => crate::tmpfs::read_with_host(h, offset, dst, host),
        Object::MemFd(index) => with_memfds(|table| {
            let backing = table.get(index).ok_or(Errno::EBADF)?;
            backing.read_at(usize::try_from(offset).map_err(|_| Errno::EOVERFLOW)?, dst, host)
        }),
    }
}

/// Positional write. The mapping table clamps every writeback to the file's
/// size, so this never grows a file on its behalf.
///
/// The modification time is stamped from the host clock first, as for a
/// descriptor write: POSIX marks a shared writable mapping's file for an
/// mtime/ctime update between a store and the next `msync`.
pub fn pwrite(handle: i64, offset: u64, src: &[u8], host: &mut dyn HostIO) -> Result<usize, Errno> {
    let offset_i64 = i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
    let object = decode(handle)?;
    if matches!(object, Object::Executable(_)) { return Err(Errno::EPERM); }
    if !matches!(object, Object::MemFd(_)) {
        let (sec, nsec) = host.host_clock_gettime(wasm_posix_shared::clock::CLOCK_REALTIME)?;
        let sec = u64::try_from(sec).map_err(|_| Errno::EINVAL)?;
        let nsec = u32::try_from(nsec).map_err(|_| Errno::EINVAL)?;
        crate::tmpfs::set_now(sec, nsec);
        crate::rootfs::set_now(sec, nsec);
    }
    match object {
        Object::Executable(_) => Err(Errno::EPERM),
        Object::Rootfs(h) => crate::rootfs::write(h, offset_i64, src, |req, buf| match req {
            crate::rootfs::ByteReq::Deferred { uri, offset, size } => {
                host.fetch_deferred(&uri, buf, offset, size)
            }
            crate::rootfs::ByteReq::DiscardDeferred { uri } => {
                host.discard_deferred(&uri);
                Ok(0)
            }
            crate::rootfs::ByteReq::Image { offset } => host.image_read(buf, offset),
        }),
        Object::Tmpfs(h) => crate::tmpfs::write(h, offset_i64, src),
        Object::MemFd(index) => with_memfds(|table| {
            let backing = table.get_mut(index).ok_or(Errno::EBADF)?;
            let start = usize::try_from(offset).map_err(|_| Errno::EOVERFLOW)?;
            backing.write_at(start, src)
        }),
    }
}

/// Current size and `st_mode` of the object.
pub fn size_and_mode(handle: i64) -> Result<(u64, u32), Errno> {
    match decode(handle)? {
        Object::Executable(_) => Err(Errno::ENOSYS),
        Object::Rootfs(h) => {
            let stat = crate::rootfs::fstat(h)?;
            Ok((stat.st_size, stat.st_mode))
        }
        Object::Tmpfs(h) => {
            let stat = crate::tmpfs::fstat(h)?;
            Ok((stat.st_size, stat.st_mode))
        }
        Object::MemFd(index) => with_memfds(|table| {
            let backing = table.get(index).ok_or(Errno::EBADF)?;
            Ok((
                backing.len() as u64,
                wasm_posix_shared::mode::S_IFREG | 0o600,
            ))
        }),
    }
}

pub fn size_and_mode_with_io(handle: i64, host: &mut dyn HostIO) -> Result<(u64, u32), Errno> {
    if crate::executable_backing::is_executable_handle(handle) {
        let stat = crate::executable_backing::stat(handle, host)?;
        return Ok((stat.st_size, stat.st_mode));
    }
    size_and_mode(handle)
}

/// Keep the object alive for a backing. See the module documentation.
pub fn pin(handle: i64) -> Result<(), Errno> {
    match decode(handle)? {
        Object::Executable(handle) => crate::executable_backing::pin(handle),
        Object::Rootfs(h) => crate::rootfs::pin_mapping(h),
        Object::Tmpfs(h) => crate::tmpfs::pin_mapping(h),
        Object::MemFd(index) => with_memfds(|table| table.pin(index)),
    }
}

/// Drop a [`pin`]. Every unpin pairs with a pin the shared-mapping table
/// took; one with no pin behind it is a fatal kernel fault
/// ([`crate::writeback_loss::shared_mapping_fault`]), because ignoring it
/// would free the object under another live mapping or leak it.
pub fn unpin(handle: i64) {
    let held = match decode(handle) {
        Ok(Object::Executable(_)) => panic!("paired executable mappings require an IO-aware unpin"),
        Ok(Object::Rootfs(h)) => crate::rootfs::unpin_mapping(h),
        Ok(Object::Tmpfs(h)) => crate::tmpfs::unpin_mapping(h),
        Ok(Object::MemFd(index)) => crate::descriptor_backing::release_memfd(
            index, crate::descriptor_backing::SharedBackingTable::unpin,
        ),
        Err(_) => false,
    };
    if !held {
        crate::writeback_loss::shared_mapping_fault(format_args!(
            "released mapping handle {handle:#x}, which no backing held"
        ));
    }
}

pub fn unpin_with_io(handle: i64, host: &mut dyn HostIO) {
    if crate::executable_backing::is_executable_handle(handle) {
        let _ = crate::executable_backing::unpin(handle).close_with(host);
    } else { unpin(handle); }
}

/// The object's content generation. See the module documentation.
pub fn content_generation(handle: i64) -> Option<u64> {
    match decode(handle).ok()? {
        Object::Executable(handle) => crate::executable_backing::content_generation(handle),
        Object::Rootfs(h) => crate::rootfs::content_generation(h).ok(),
        Object::Tmpfs(h) => crate::tmpfs::content_generation(h).ok(),
        Object::MemFd(index) => {
            with_memfds(|table| table.get(index).map(|backing| backing.content_gen))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memfd_handle_moves_into_its_own_band_and_back() {
        let handle = mapping_handle_for(FileType::MemFd, -1).unwrap();
        assert_eq!(handle, -MEMFD_MAPPING_HANDLE_BASE);
        assert!(matches!(decode(handle), Ok(Object::MemFd(0))));
        let handle = mapping_handle_for(FileType::MemFd, -8).unwrap();
        assert!(matches!(decode(handle), Ok(Object::MemFd(7))));
    }

    #[test]
    fn only_kernel_owned_regular_files_have_a_mapping_handle() {
        assert_eq!(
            mapping_handle_for(FileType::Regular, 5),
            None,
            "a host handle"
        );
        assert_eq!(mapping_handle_for(FileType::EventFd, -1), None);
        assert_eq!(
            mapping_handle_for(FileType::MemFd, 3),
            None,
            "not a memfd encoding"
        );
        assert!(!is_kernel_mapping_handle(5));
        assert!(
            !is_kernel_mapping_handle(-1),
            "a raw memfd index is not a mapping handle"
        );
    }

    #[test]
    fn a_memfd_stays_readable_through_a_pin_after_its_last_descriptor() {
        let index = with_memfds(|table| {
            let mut backing = crate::descriptor_backing::MemFdBacking::new();
            backing.data = crate::IoBuffer::copy_from(b"abc").unwrap();
            table.alloc(backing)
        });
        let ofd_handle = -((index as i64) + 1);
        let handle = mapping_handle_for(FileType::MemFd, ofd_handle).unwrap();
        pin(handle).unwrap();

        // The last descriptor goes: its lifetime ends, the bytes do not.
        assert!(crate::descriptor_backing::release_for_ofd(
            FileType::MemFd,
            ofd_handle
        ));
        assert!(!crate::descriptor_backing::is_live_managed_ofd(
            FileType::MemFd,
            ofd_handle
        ));
        assert_eq!(size_and_mode(handle).unwrap().0, 3);
        let bytes = with_memfds(|table| table.get(index).unwrap().data.clone());
        assert_eq!(bytes, b"abc".to_vec());
        assert!(content_generation(handle).is_some());

        unpin(handle);
        assert!(
            content_generation(handle).is_none(),
            "the last pin frees the memfd"
        );
    }

    /// Every unpin pairs with a pin the shared-mapping table took. One with no
    /// pin left behind it can only come from broken kernel bookkeeping, and
    /// ignoring it would let the object be freed under a live mapping or
    /// leak it; the kernel stops instead.
    #[test]
    #[should_panic(expected = "fatal shared-mapping fault: released mapping handle")]
    fn an_unpin_with_no_pin_is_a_fatal_fault() {
        let index = with_memfds(|table| {
            let mut backing = crate::descriptor_backing::MemFdBacking::new();
            backing.data = crate::IoBuffer::copy_from(b"abc").unwrap();
            table.alloc(backing)
        });
        let handle = mapping_handle_for(FileType::MemFd, -((index as i64) + 1)).unwrap();
        pin(handle).unwrap();
        unpin(handle);
        unpin(handle);
    }

    #[test]
    #[should_panic(expected = "fatal shared-mapping fault: released mapping handle")]
    fn an_unpin_of_an_unknown_object_is_a_fatal_fault() {
        let handle = mapping_handle_for(FileType::MemFd, -900_001).unwrap();
        unpin(handle);
    }

    #[test]
    fn a_tmpfs_file_outlives_unlink_and_close_while_pinned() {
        let path = b"/tmp/kernel-file-mapping-pin";
        let fd = crate::tmpfs::open(
            path,
            wasm_posix_shared::flags::O_CREAT | wasm_posix_shared::flags::O_RDWR,
            0o600,
            0,
            0,
        )
        .unwrap();
        crate::tmpfs::write(fd, 0, b"live").unwrap();
        let handle = mapping_handle_for(FileType::Regular, fd).unwrap();
        pin(handle).unwrap();
        let before = content_generation(handle).unwrap();

        crate::tmpfs::unlink(path).unwrap();
        crate::tmpfs::release_handle(fd);

        assert_eq!(size_and_mode(handle).unwrap().0, 4);
        crate::tmpfs::write(handle, 0, b"L").unwrap();
        assert_ne!(content_generation(handle).unwrap(), before);

        unpin(handle);
        assert!(
            content_generation(handle).is_none(),
            "the last pin frees the inode"
        );
    }
}
