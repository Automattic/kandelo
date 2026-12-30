//! Namespace operations for a `/` whose changes stay in memory.

use super::*;

pub(super) fn mkdir(comps: &[&[u8]], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let (parent, last, target) = state.resolve(comps)?;
        if target.is_some() {
            return Err(Errno::EEXIST);
        }
        let last = last.ok_or(Errno::ENOENT)?;
        let ino = state.alloc_ino();
        let new_idx = state.insert_inode(Inode::new(
            InodeKind::Dir(DirectoryEntries::new()),
            mode & 0o7777,
            uid,
            gid,
            2,
            ino,
        ))?;
        state.link_unpublished_inode(parent, last, new_idx)?;
        // A new subdirectory bumps the parent's link count (its `..`).
        if let Some(parent_inode) = state.get_mut(parent) {
            parent_inode.nlink += 1;
        }
        Ok(())
    })
}

pub(super) fn rmdir(comps: &[&[u8]]) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let (parent, last, target) = state.resolve(comps)?;
        let target = target.ok_or(Errno::ENOENT)?;
        let last = last.ok_or(Errno::ENOENT)?;
        match &state.get(target).ok_or(Errno::ENOENT)?.kind {
            InodeKind::Dir(entries) => {
                if !entries.is_empty() {
                    return Err(Errno::ENOTEMPTY);
                }
            }
            InodeKind::ImageDirectory { .. } => return Err(Errno::ENOTEMPTY),
            _ => return Err(Errno::ENOTDIR),
        }
        if let Some(InodeKind::Dir(entries)) = state.get_mut(parent).map(|i| &mut i.kind) { entries.remove(last); }
        if let Some(parent_inode) = state.get_mut(parent) {
            parent_inode.nlink = parent_inode.nlink.saturating_sub(1);
        }
        if let Some(inode) = state.get_mut(target) {
            inode.nlink = 0;
        }
        state.stamp_namespace_timestamps(&[(parent, NamespaceTimestamp::Modified)]);
        state.maybe_free(target);
        Ok(())
    })
}

pub(super) fn unlink(comps: &[&[u8]]) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let (parent, last, target) = state.resolve(comps)?;
        let target = target.ok_or(Errno::ENOENT)?;
        let last = last.ok_or(Errno::ENOENT)?;
        if state.get(target).ok_or(Errno::ENOENT)?.is_dir() {
            return Err(Errno::EISDIR);
        }
        if let Some(InodeKind::Dir(entries)) = state.get_mut(parent).map(|i| &mut i.kind) { entries.remove(last); }
        if let Some(inode) = state.get_mut(target) {
            inode.nlink = inode.nlink.saturating_sub(1);
        }
        state.stamp_namespace_timestamps(&[
            (parent, NamespaceTimestamp::Modified),
            (target, NamespaceTimestamp::Changed),
        ]);
        state.maybe_free(target);
        Ok(())
    })
}

pub(super) fn rename(old_comps: &[&[u8]], new_comps: &[&[u8]]) -> Result<Option<u64>, Errno> {
    let into_own_subtree = new_comps.len() > old_comps.len()
        && new_comps.starts_with(old_comps);
    ROOTFS.with(|state| {
        let (old_parent, old_name, old_target) = state.resolve(old_comps)?;
        let old_target = old_target.ok_or(Errno::ENOENT)?;
        if into_own_subtree && state.get(old_target).ok_or(Errno::ENOENT)?.is_dir() {
            return Err(Errno::EINVAL);
        }
        let old_name = old_name.ok_or(Errno::ENOENT)?.to_vec();
        let (new_parent, new_name, new_existing) = state.resolve(new_comps)?;
        let new_name = new_name.ok_or(Errno::ENOENT)?.to_vec();

        // Renaming a name to itself (same inode) is a no-op.
        if new_existing == Some(old_target) {
            return Ok(None);
        }

        let source = state.get(old_target).ok_or(Errno::ENOENT)?;
        let ino = source.ino;
        let old_is_dir = source.is_dir();

        if let Some(existing) = new_existing {
            let new_is_dir = state.get(existing).ok_or(Errno::ENOENT)?.is_dir();
            if old_is_dir && !new_is_dir {
                return Err(Errno::ENOTDIR);
            }
            if !old_is_dir && new_is_dir {
                return Err(Errno::EISDIR);
            }
            if new_is_dir {
                let empty = matches!(
                    &state.get(existing).ok_or(Errno::ENOENT)?.kind,
                    InodeKind::Dir(entries) if entries.is_empty()
                );
                if !empty {
                    return Err(Errno::ENOTEMPTY);
                }
            }
        }
        let prepared = PreparedDirectoryName::new(&ROOTFS_METADATA, &new_name)?;
        if let Some(existing) = new_existing {
            let new_is_dir = state.get(existing).ok_or(Errno::EIO)?.is_dir();
            // Detach and free the replaced destination.
            if let Some(InodeKind::Dir(entries)) = state.get_mut(new_parent).map(|i| &mut i.kind) { entries.remove(&new_name); }
            if let Some(inode) = state.get_mut(existing) {
                inode.nlink = if new_is_dir {
                    0
                } else {
                    inode.nlink.saturating_sub(1)
                };
            }
            state.stamp_namespace_timestamps(&[(existing, NamespaceTimestamp::Changed)]);
            state.maybe_free(existing);
        }

        // Detach the source name and reattach under the destination name.
        if let Some(InodeKind::Dir(entries)) = state.get_mut(old_parent).map(|i| &mut i.kind) { entries.remove(&old_name); }
        match state.get_mut(new_parent).map(|i| &mut i.kind) {
            Some(InodeKind::Dir(entries)) => {
                entries.insert_prepared(prepared, old_target);
            }
            _ => return Err(Errno::ENOTDIR),
        }

        state.recompute_dir_nlink(old_parent);
        if new_parent != old_parent {
            state.recompute_dir_nlink(new_parent);
        }
        state.stamp_namespace_timestamps(&[
            (old_parent, NamespaceTimestamp::Modified),
            (new_parent, NamespaceTimestamp::Modified),
            (old_target, NamespaceTimestamp::Changed),
        ]);
        Ok(Some(ino))
    })
}

pub(super) fn link(old_comps: &[&[u8]], new_comps: &[&[u8]]) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let old_idx = {
            let root = state.mount_root()?;
            state.walk(root, old_comps)?
        };
        let source = state.get(old_idx).ok_or(Errno::ENOENT)?;
        if source.is_dir() {
            return Err(Errno::EPERM); // no hard links to directories
        }
        if source.nlink == u32::MAX {
            return Err(Errno::EMLINK);
        }
        let (new_parent, new_name, new_existing) = state.resolve(new_comps)?;
        if new_existing.is_some() {
            return Err(Errno::EEXIST);
        }
        let new_name = new_name.ok_or(Errno::ENOENT)?.to_vec();
        let prepared = PreparedDirectoryName::new(&ROOTFS_METADATA, &new_name)?;
        match state.get_mut(new_parent).map(|i| &mut i.kind) {
            Some(InodeKind::Dir(entries)) => {
                entries.insert_prepared(prepared, old_idx);
            }
            _ => return Err(Errno::ENOTDIR),
        }
        if let Some(inode) = state.get_mut(old_idx) {
            inode.nlink += 1;
        }
        state.stamp_namespace_timestamps(&[
            (new_parent, NamespaceTimestamp::Modified),
            (old_idx, NamespaceTimestamp::Changed),
        ]);
        Ok(())
    })
}

pub(super) fn symlink(target: &[u8], comps: &[&[u8]], uid: u32, gid: u32) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let (parent, last, existing) = state.resolve(comps)?;
        if existing.is_some() {
            return Err(Errno::EEXIST);
        }
        let last = last.ok_or(Errno::ENOENT)?;
        let ino = state.alloc_ino();
        let new_idx = state.insert_inode(Inode::new(
            InodeKind::Symlink(own_metadata(target)?),
            0o777,
            uid,
            gid,
            1,
            ino,
        ))?;
        state.link_unpublished_inode(parent, last, new_idx)?;
        Ok(())
    })
}

pub(super) fn update_metadata(
    target: MetadataTarget<'_>,
    update: impl FnOnce(&mut InodeMetadata) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let (index, missing) = match target {
        MetadataTarget::Path(path) => (walk_to_inode(path)?, Errno::ENOENT),
        MetadataTarget::Handle(handle) => (file_handle_to_inode(handle)?, Errno::EBADF),
    };
    ROOTFS.with(|state| {
        let inode = state.get_mut(index).ok_or(missing)?;
        let mut fields = InodeMetadata::from_inode(inode);
        update(&mut fields)?;
        fields.apply(inode);
        Ok(())
    })
}

pub(super) fn mknod_special(
    comps: &[&[u8]],
    mode: u32,
    uid: u32,
    gid: u32,
    type_bits: u32,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let (parent, last, existing) = state.resolve(comps)?;
        if existing.is_some() {
            return Err(Errno::EEXIST);
        }
        let last = last.ok_or(Errno::ENOENT)?;
        let ino = state.alloc_ino();
        let new_idx = state.insert_inode(Inode::new(
            InodeKind::Special(type_bits & S_IFMT),
            mode & 0o7777,
            uid,
            gid,
            1,
            ino,
        ))?;
        state.link_unpublished_inode(parent, last, new_idx)?;
        Ok(())
    })
}

pub(super) fn statfs() -> Result<WasmStatfs, Errno> {
    let stored = ROOTFS.with(|state| {
        state.inodes.iter().flatten()
            .map(|inode| if let InodeKind::Regular(data) = &inode.kind { data.stored() } else { 0 })
            .sum()
    });
    let (blocks, free) = crate::kernel_memory::blocks_for_statfs(stored);
    Ok(WasmStatfs {
        f_type: 0x858458f6, // RAMFS_MAGIC
        f_bsize: 4096,
        f_blocks: blocks,
        f_bfree: free,
        f_bavail: free,
        f_files: 65_536,
        f_ffree: 65_536,
        f_fsid: 0,
        f_namelen: 255,
        f_frsize: 4096,
        f_flags: if is_nosuid() {
            wasm_posix_shared::statfs_flags::ST_NOSUID
        } else {
            0
        },
        _pad: 0,
    })
}

pub(super) fn open(path: &[u8], flags: u32, mode: u32, uid: u32, gid: u32) -> Result<i64, Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let (parent, last, target) = state.resolve(&comps)?;
        let inode_idx = match target {
            Some(existing) => {
                if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                    return Err(Errno::EEXIST);
                }
                let inode = state.get(existing).ok_or(Errno::ENOENT)?;
                if flags & O_TRUNC != 0 && flags & O_ACCMODE != O_RDONLY && inode.group_read_leases != 0 {
                    return Err(Errno::EOPNOTSUPP);
                }
                if matches!(inode.kind, InodeKind::Symlink(_)) {
                    // The caller resolves symlinks before open; a symlink reaching
                    // here means O_NOFOLLOW on the final component.
                    return Err(Errno::ELOOP);
                }
                if matches!(inode.kind, InodeKind::Special(_)) {
                    // A socket/FIFO node cannot be opened as a regular file; the
                    // fifo path is handled before rootfs::open is reached.
                    return Err(Errno::ENXIO);
                }
                if inode.is_dir() {
                    return Err(Errno::EISDIR);
                }
                if flags & O_DIRECTORY != 0 {
                    return Err(Errno::ENOTDIR);
                }
                if flags & O_TRUNC != 0 && flags & O_ACCMODE != O_RDONLY {
                    // A lazy-archive member truncates like anything else, and
                    // discarding its `(archive_id, source_path, size)` is the
                    // POINT rather than a loss: `O_TRUNC` means "this file is
                    // now empty", and what its bytes used to be backed by stops
                    // mattering the moment they stop existing.
                    //
                    // This used to be a deliberate `ENOSYS` guarding against
                    // "an empty writable file instead of the real content" --
                    // which is a description of truncation. It cost the derived
                    // image builders: replacing `/usr/bin/node` with eager
                    // bytes is a whole-file replace, and it failed `ENOSYS`.
                    //
                    // The case that genuinely needs the old bytes is a PARTIAL
                    // write, which does not set `O_TRUNC` and still reaches the
                    // materialization path that cannot serve them.
                    if let Some(node) = state.get_mut(existing) {
                        let shrank = match &node.kind {
                            InodeKind::Regular(d) => d.len() != 0,
                            InodeKind::BaseRegular { size, .. } => *size > 0,
                            InodeKind::LazyMember { size, .. } => *size > 0,
                            _ => false,
                        };
                        node.kind = InodeKind::Regular(FileBytes::default());
                        if shrank {
                            node.clear_setid_on_modify();
                        }
                        node.touch_modified();
                    }
                }
                existing
            }
            None => {
                if flags & O_CREAT == 0 {
                    return Err(Errno::ENOENT);
                }
                if flags & O_DIRECTORY != 0 {
                    return Err(Errno::ENOTDIR);
                }
                let last = last.ok_or(Errno::ENOENT)?;
                let ino = state.alloc_ino();
                let new_idx = state.insert_inode(Inode::new(
                    InodeKind::Regular(FileBytes::default()),
                    mode & 0o7777,
                    uid,
                    gid,
                    1,
                    ino,
                ))?;
                state.link_unpublished_inode(parent, last, new_idx)?;
                new_idx
            }
        };
        // A directory opened without opendir is rejected so callers never treat a
        // dir handle as a file.
        if state.get(inode_idx).ok_or(Errno::ENOENT)?.is_dir() {
            return Err(Errno::EISDIR);
        }
        state.get_mut(inode_idx).ok_or(Errno::ENOENT)?.open_count += 1;
        Ok(inode_to_file_handle(inode_idx))
    })
}

pub(super) fn write<F>(idx: u32, offset: i64, buf: &[u8], mut byte_source: F) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let buf = var_log_clamp_write(idx, offset as u64, buf)?;
    offset.checked_add(buf.len() as i64).ok_or(Errno::EFBIG)?;
    ensure_materialized(idx, &mut byte_source)?;
    let mut attempt = || ROOTFS.with(|state| {
        let inode = state.get_mut(idx).ok_or(Errno::EBADF)?;
        {
            let InodeKind::Regular(data) = &mut inode.kind else {
                return Err(Errno::EISDIR);
            };
            if !buf.is_empty() {
                data.write(offset as u64, buf)?;
            }
        }
        if !buf.is_empty() {
            inode.clear_setid_on_modify();
        }
        inode.touch_modified();
        Ok(buf.len())
    });
    match attempt() {
        Err(Errno::ENOSPC) if drop_decoded_members() => attempt(),
        result => result,
    }
}

pub(super) fn truncate<F>(idx: u32, length: i64, mut byte_source: F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    if let Ok(new_size) = u64::try_from(length) {
        // Growing a file under `/var/log` spends the same cap a write does,
        // but a truncate has no short form: all of it fits or none of it.
        ROOTFS.with(|state| {
            if !state.var_log_governs(idx) {
                return Ok(());
            }
            let old_size = state.var_log_file_size(idx)?;
            match state.var_log_admit(idx, old_size, new_size, old_size)? {
                admitted if admitted < new_size => Err(Errno::ENOSPC),
                _ => Ok(()),
            }
        })?;
    }
    let new_len = u64::try_from(length).map_err(|_| Errno::EINVAL)?;
    if new_len == 0 {
        return ROOTFS.with(|state| {
            let inode = state.get_mut(idx).ok_or(Errno::EBADF)?;
            let shrank = match &inode.kind {
                InodeKind::Regular(d) => d.len() != 0,
                InodeKind::BaseRegular { size, .. } => *size > 0,
                InodeKind::LazyMember { size, .. } => *size > 0,
                // Dir/Symlink/Special fall through to EISDIR.
                _ => return Err(Errno::EISDIR),
            };
            inode.kind = InodeKind::Regular(FileBytes::default());
            if shrank {
                inode.clear_setid_on_modify();
            }
            inode.touch_modified();
            Ok(())
        });
    }
    ensure_materialized(idx, &mut byte_source)?;
    ROOTFS.with(|state| {
        let inode = state.get_mut(idx).ok_or(Errno::EBADF)?;
        let changed = match &mut inode.kind {
            InodeKind::Regular(data) => {
                let old_len = data.len();
                data.truncate(new_len);
                old_len != new_len
            }
            _ => return Err(Errno::EISDIR),
        };
        if changed {
            inode.clear_setid_on_modify();
        }
        inode.touch_modified();
        Ok(())
    })
}

pub(super) fn size(inode: &Inode) -> Result<i64, Errno> {
    match &inode.kind {
        InodeKind::BaseRegular { size, .. } => {
            i64::try_from(*size).map_err(|_| Errno::EOVERFLOW)
        }
        InodeKind::Regular(data) => Ok(data.len() as i64),
        InodeKind::LazyMember { size, .. } => Ok(*size as i64),
        _ => Err(Errno::EISDIR),
    }
}

pub(super) fn pin_directory(state: &mut RootfsState, comps: &[&[u8]]) -> Result<u32, Errno> {
    let root = state.mount_root()?;
    let idx = state.walk(root, comps)?;
    state.read_directory(idx)?;
    match &state.get(idx).ok_or(Errno::ENOENT)?.kind {
        InodeKind::Dir(map) => {
            for &child_idx in map.values() {
                state.get(child_idx).ok_or(Errno::ENOENT)?;
            }
        }
        _ => return Err(Errno::ENOTDIR),
    }
    state.get_mut(idx).ok_or(Errno::ENOENT)?.open_count += 1;
    Ok(idx)
}

pub(super) fn read_directory_entry(
    inodes: &[Option<Inode>],
    directory: &Inode,
    iter: &mut DirIter,
    name_buf: &mut [u8],
) -> Result<Option<(u64, u32, usize)>, Errno> {
    let InodeKind::Dir(entries) = &directory.kind else {
        return Err(Errno::ENOTDIR);
    };
    let next = match iter.last_name.as_deref() {
        Some(last_name) => entries.next_after(last_name),
        None => entries.iter().next(),
    };
    let Some((name, &child_idx)) = next else {
        iter.exhausted = true;
        return Ok(None);
    };
    let n = name.len();
    if n > name_buf.len() {
        return Err(Errno::EINVAL);
    }
    let child = inodes
        .get(child_idx as usize)
        .and_then(|slot| slot.as_ref())
        .ok_or(Errno::ENOENT)?;
    name_buf[..n].copy_from_slice(name);
    let result = (child.ino, dirent_type(child) as u32, n);
    iter.last_name = Some(name.clone());
    Ok(Some(result))
}

impl RootfsState {
    /// Root ("/") inode index, created on first touch with default 0755 root:root
    /// metadata. The loader's `/` entry refines that metadata via
    /// [`super::insert_base_dir`].
    pub(super) fn mount_root(&mut self) -> Result<u32, Errno> {
        if self.kifs.is_some() {
            return Err(Errno::EOPNOTSUPP);
        }
        if let Some(root) = self.root {
            return Ok(root);
        }
        let ino = 1;
        let root = self.insert_inode(Inode::new(
            InodeKind::Dir(DirectoryEntries::new()),
            0o755,
            0,
            0,
            2,
            ino,
        ))?;
        self.bump_next_ino(ino);
        self.root = Some(root);
        Ok(root)
    }
}
