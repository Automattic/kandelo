//! The standalone KIFS volume behind the guest rootfs dispatch.

use super::*;
use crate::kifs_v3::{Copy, ImageNote, InodeRecord, KifsNamespace, KifsVolume, ROOT_INODE, Timestamp};
use crate::kifs_v3::redo_journal::{
    MAX_BATCH_WRITE_BYTES, MountStorage, Mutation, RedoJournal, apply_live_mutation, open_checkpoint, open_in_memory,
};
use crate::positioned_storage::PositionedStorage;

use crate::ofd::{DirectoryResume, OfdPath};

pub(super) struct MountedKifs {
    pub(super) directory_paths: crate::IoBuffer<(u64, OfdPath)>,
    pub(super) namespace: KifsNamespace<MountStorage>,
    exec_content_ids: BTreeMap<u64, core::num::NonZeroU64>,
    journal: Option<RedoJournal<Box<dyn PositionedStorage + Send>>>,
    /// Changes stay in memory and are lost with the computer.
    in_memory: bool,
    orphan_error: Option<Errno>,
    /// It is open which root or generation a restart finds, so this mount
    /// must not acknowledge another edit.
    fenced: Option<Errno>,
}

/// Whether the disk has changes that are only in memory.
static UNWRITTEN_CHANGES: AtomicBool = AtomicBool::new(false);

pub(super) fn has_unwritten_changes() -> bool {
    UNWRITTEN_CHANGES.load(Ordering::Relaxed)
}

pub(super) fn forget_unwritten_changes() {
    UNWRITTEN_CHANGES.store(false, Ordering::Relaxed);
}

/// The first one starts the time after which the disk is written back.
fn note_unwritten_change() {
    if !UNWRITTEN_CHANGES.load(Ordering::Relaxed) {
        UNWRITTEN_CHANGES.store(true, Ordering::Relaxed);
        crate::wakeup::push_timer_deadline_changed();
    }
}

pub(super) enum OpenTarget<'a> {
    Existing(u64, InodeRecord),
    Create { parent: u64, name: &'a [u8] },
}

impl MountedKifs {
    pub(super) fn open(
        storage: Box<dyn PositionedStorage + Send>,
        identity: [u8; 32],
    ) -> Result<Self, Errno> {
        let mut namespace = KifsNamespace::open(KifsVolume::open(MountStorage::direct(storage), identity)?)?;
        namespace.recover_orphans()?;
        namespace.enable_group_commit();
        Ok(Self {
            namespace,
            exec_content_ids: BTreeMap::new(),
            directory_paths: crate::IoBuffer::new(),
            journal: None,
            in_memory: false,
            orphan_error: None,
            fenced: None,
        })
    }

    /// A volume that nobody writes to. Changes to it stay in memory.
    pub(super) fn open_in_memory(
        image: Box<dyn PositionedStorage + Send>,
        identity: [u8; 32],
        note: ImageNote,
    ) -> Result<Self, Errno> {
        let mut namespace = open_in_memory(image, identity)?;
        namespace.set_image_note(note);
        Ok(Self {
            namespace,
            exec_content_ids: BTreeMap::new(),
            directory_paths: crate::IoBuffer::new(),
            journal: None,
            in_memory: true,
            orphan_error: None,
            fenced: None,
        })
    }

    pub(super) fn open_journaled(
        storage: Box<dyn PositionedStorage + Send>,
        journal_storage: Box<dyn PositionedStorage + Send>,
        identity: [u8; 32],
        initialize: bool,
    ) -> Result<Self, Errno> {
        let checkpoint = KifsVolume::open(storage, identity)?;
        let (mut namespace, binding) = open_checkpoint(checkpoint)?;
        let mut journal = if initialize {
            RedoJournal::create(journal_storage, binding)?
        } else {
            RedoJournal::open(journal_storage, binding)?
        };
        journal.replay(|mutation| match apply_live_mutation(&mut namespace, mutation) {
            // The computer that wrote the journal can have had more memory.
            // Its edits are not in the volume yet, so this is no checkpoint.
            Err(Errno::EAGAIN | Errno::ENOMEM) if namespace.has_tail() => {
                namespace.spill()?;
                apply_live_mutation(&mut namespace, mutation)
            }
            result => result,
        })?;
        let mut mount = Self {
            namespace,
            exec_content_ids: BTreeMap::new(),
            directory_paths: crate::IoBuffer::new(),
            journal: Some(journal),
            in_memory: false,
            orphan_error: None,
            fenced: None,
        };
        // 2026-11-30: Replay restores detached inodes before the new mount
        // forgets their old pins. Record reclamation in the same order as any
        // later allocations so another replay sees the same quota and inode state.
        while let Some(inode) = mount.namespace.first_orphan()? {
            mount.mutate(Mutation::Reclaim { inode }, |namespace| namespace.reclaim_unlinked(inode))?;
        }
        Ok(mount)
    }

    /// Write a successor and its empty log, then `publish` it. Until then an
    /// error leaves this mount as it was.
    pub(super) fn rotate_journal(
        &mut self,
        checkpoint: Box<dyn PositionedStorage + Send>,
        log: Box<dyn PositionedStorage + Send>,
        identity: [u8; 32],
        pins: &[Option<Inode>],
        publish: impl FnOnce([u8; 32]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.admit_journal_mutation()?;
        let journal = self.journal.as_mut().ok_or(Errno::ENOTSUP)?;
        journal.sync()?;
        let mut checkpoint = self.namespace.compact_journal_checkpoint(checkpoint, identity)?;
        if self.orphan_error.is_some() {
            // 2026-11-30: When a last close cannot log its reclaim, apply
            // it only to the successor. The old pair must still replay its
            // original quota, and live descriptor or mapping pins must survive.
            let mut successor = KifsNamespace::open(checkpoint)?;
            successor.recover_orphans_matching(|number| {
                !pins.iter().flatten().any(|inode| inode.ino == number)
            })?;
            successor.sync()?;
            checkpoint = successor.into_volume();
            checkpoint.verify()?;
        }
        let (namespace, binding) = open_checkpoint(checkpoint)?;
        let journal = RedoJournal::create(log, binding)?;
        // 2026-11-30: An uncertain authority write leaves both pairs
        // available for reopen. The old mount must stop acknowledging edits.
        if let Err(error) = publish(binding) {
            self.fenced = Some(error);
            return Err(error);
        }
        self.namespace = namespace;
        self.journal = Some(journal);
        self.orphan_error = None;
        Ok(())
    }

    pub(super) fn needs_compaction(&self) -> Result<bool, Errno> {
        Ok(self.fenced.is_none()
            && (self.orphan_error.is_some() || self.namespace.needs_compaction()?))
    }

    fn admit_journal_mutation(&self) -> Result<(), Errno> {
        self.fenced.map_or(Ok(()), Err)
    }

    /// [`Self::admit_journal_mutation`] for a change, which a disk then has to
    /// write back.
    fn admit_change(&self) -> Result<(), Errno> {
        self.admit_journal_mutation()?;
        if !self.in_memory {
            note_unwritten_change();
        }
        Ok(())
    }

    /// Files in memory leave a part of it to the rest of the kernel.
    fn admit_bytes(&mut self, inode: u64, offset: u64, length: usize) -> Result<(), Errno> {
        if !self.in_memory || crate::kernel_memory::has_room_for(length) {
            return Ok(());
        }
        let size = self.size(inode)? as u64;
        let changes = offset.checked_add(length as u64).is_some_and(|end| end <= size);
        if changes && crate::kernel_memory::has_room_to_change(length) { Ok(()) } else { Err(Errno::ENOSPC) }
    }

    pub(super) fn is_in_memory(&self) -> bool {
        self.in_memory
    }

    pub(super) fn is_journaled(&self) -> bool {
        self.journal.is_some()
    }

    pub(super) fn copy_as_image<T: PositionedStorage>(
        &mut self,
        target: T,
        copy: Copy<'_>,
    ) -> Result<KifsVolume<T>, Errno> {
        // 2026-12-02: An exported image must come from a known generation.
        // Reuse the handoff fence before touching the snapshot target.
        self.admit_journal_mutation()?;
        self.namespace.copy_as_image(target, crate::image_reader::IMAGE_IDENTITY, copy)
    }

    /// Do `edit`, which stages a mutation in the journal and applies it. A full
    /// journal or tail is written into the volume first. So is a tail that
    /// other users of kernel memory leave no room to grow.
    fn journaled<R>(
        &mut self,
        mut edit: impl FnMut(
            &mut RedoJournal<Box<dyn PositionedStorage + Send>>,
            &mut KifsNamespace<MountStorage>,
        ) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        self.admit_journal_mutation()?;
        let journal = self.journal.as_mut().ok_or(Errno::EIO)?;
        match edit(journal, &mut self.namespace) {
            Err(Errno::EAGAIN) => {}
            Err(Errno::ENOMEM) if self.namespace.has_tail() || journal.has_pending() => {}
            result => return result,
        }
        let checkpoint = self.namespace.checkpoint(journal);
        self.fenced = self.namespace.publication_error();
        checkpoint?;
        // An empty journal and tail take any one edit. EAGAIN on a file would
        // make its program wait for something that never comes.
        edit(journal, &mut self.namespace)
            .map_err(|error| if error == Errno::EAGAIN { Errno::EIO } else { error })
    }

    // 2026-11-30: Admit the redo record before the regular namespace
    // applies quota and mutates its live tree. VFS watches then observe
    // exactly the accepted operation.
    fn mutate<R>(
        &mut self,
        mutation: Mutation<'_>,
        mut apply: impl FnMut(&mut KifsNamespace<MountStorage>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        self.admit_change()?;
        if self.journal.is_none() {
            return apply(&mut self.namespace);
        }
        self.journaled(|journal, namespace| {
            journal.stage_buffered(mutation, || {
                namespace.prepare_journal_metadata(mutation)?;
                apply(namespace)
            })
        })
    }

    pub(super) fn sync(&mut self) -> Result<(), Errno> {
        match &mut self.journal {
            Some(journal) => {
                if let Some(error) = self.fenced {
                    // Nothing can be written before the computer starts again.
                    forget_unwritten_changes();
                    return Err(error);
                }
                journal.sync()?;
                forget_unwritten_changes();
                self.orphan_error.map_or(Ok(()), Err)
            }
            None if self.in_memory => Ok(()),
            None => {
                self.namespace.sync()?;
                forget_unwritten_changes();
                Ok(())
            }
        }
    }

    fn create(
        &mut self,
        parent: u64,
        name: &[u8],
        record: InodeRecord,
        symlink: Option<&[u8]>,
    ) -> Result<u64, Errno> {
        // The records of a file and its name take memory too.
        if self.in_memory && !crate::kernel_memory::has_room_for(4096) {
            return Err(Errno::ENOSPC);
        }
        self.mutate(Mutation::Create { parent, name, record, symlink }, |namespace| {
            namespace.create(parent, name, record, symlink)
        })
    }

    pub(super) fn demote_setid(&mut self, inode: u64) -> Result<(), Errno> {
        self.namespace.update_inode(inode, |record| {
            record.mode &= !super::image_check::SETID;
            Ok(())
        })
    }

    fn release_orphan(&mut self, inode: u64) -> Result<(), Errno> {
        if self.in_memory {
            // Without memory to make the edit, the deleted file stays until the
            // computer ends. Nothing else is wrong with the volume.
            return self.namespace.reclaim_unlinked(inode);
        }
        if !self.is_journaled() {
            note_unwritten_change();
            return self.namespace.release_orphan(inode);
        }
        let result = self.mutate(Mutation::Reclaim { inode }, |namespace| {
            namespace.reclaim_unlinked(inode)
        });
        if let Err(error) = result {
            self.orphan_error.get_or_insert(error);
        }
        result
    }

    // KIFS drops the open inode pin on last close. Keep a bounded set of IDs
    // on the mount so an unchanged file can be recognized after reopening.
    pub(super) fn exec_content_id(&mut self, inode: &Inode) -> Option<core::num::NonZeroU64> {
        if let Some(id) = self.exec_content_ids.get(&inode.ino) {
            return Some(*id);
        }
        // A file in a lazy archive is as stable as the archive, whose digest is
        // checked before anything is read from it. Without a digest a deferred
        // read cannot attest stable bytes.
        let stable = match &inode.kind {
            InodeKind::Regular => true,
            InodeKind::LazyMember { archive_id, .. } => self.archive(*archive_id)
                .is_ok_and(|(_, digest, _)| digest != crate::sdef::DIGEST_NONE),
            _ => inode.has_verified_deferred_bytes(),
        };
        if !stable {
            return None;
        }
        let id = crate::exec_target::allocate_exec_content_id()?;
        if self.exec_content_ids.len() >= 128 {
            self.exec_content_ids.pop_first();
        }
        self.exec_content_ids.insert(inode.ino, id);
        Some(id)
    }

    pub(super) fn retire_exec_content_id(&mut self, ino: u64) {
        self.exec_content_ids.remove(&ino);
    }

    pub(super) fn lookup(&mut self, components: &[&[u8]]) -> Result<(u64, InodeRecord), Errno> {
        self.namespace.walk(ROOT_INODE, components.iter().copied())
    }

    pub(super) fn inode(&mut self, number: u64) -> Result<InodeRecord, Errno> {
        self.namespace.inode(number)?.ok_or(Errno::EIO)
    }

    pub(super) fn archive(&mut self, id: u32) -> Result<(u64, [u8; 32], Vec<u8>), Errno> {
        let archive = self.namespace.archive(id)?;
        Ok((archive.reference, archive.digest, archive.address.to_vec()))
    }

    pub(super) fn directory_handle_path(&self, inode: &Inode) -> Result<OfdPath, Errno> {
        if !inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        if inode.nlink == 0 {
            return Err(Errno::ENOENT);
        }
        self.directory_paths.iter()
            .find(|(number, _)| *number == inode.ino)
            .map(|(_, path)| path.clone())
            .ok_or(Errno::EIO)
    }

    pub(super) fn getdents_for_inode(
        &mut self,
        number: u64,
        buf: &mut [u8],
        offset: i64,
        mount_entries: &[(&[u8], u8, u64)],
        resume: &mut DirectoryResume,
    ) -> Result<(usize, i64, bool), Errno> {
        let record = self.inode(number)?;
        self.getdents(number, record, buf, offset, mount_entries, resume)
    }

    pub(super) fn size(&mut self, number: u64) -> Result<i64, Errno> {
        let record = self.namespace.record(number)?.ok_or(Errno::EIO)?;
        if record.mode & S_IFMT != S_IFREG {
            return Err(Errno::EISDIR);
        }
        i64::try_from(record.size).map_err(|_| Errno::EOVERFLOW)
    }

    pub(super) fn symlink_target(
        &mut self,
        components: &[&[u8]],
    ) -> Result<Option<crate::IoBuffer<u8>>, Errno> {
        let (number, record) = self.lookup(components)?;
        if record.mode & S_IFMT != S_IFLNK {
            return Ok(None);
        }
        if record.size > wasm_posix_shared::platform_limits::PATH_MAX_BYTES as u64 {
            return Err(Errno::ENAMETOOLONG);
        }
        let mut target = crate::IoBuffer::try_filled(record.size as usize, 0)?;
        if self.namespace.read_link(number, &mut target)? != target.len() {
            return Err(Errno::EIO);
        }
        Ok(Some(target))
    }

    pub(super) fn write_file(
        &mut self,
        pins: &mut [Option<Inode>],
        index: u32,
        offset: u64,
        buf: &[u8],
    ) -> Result<usize, Errno> {
        let inode = pins.get_mut(index as usize).and_then(Option::as_mut).ok_or(Errno::EBADF)?;
        if buf.is_empty() {
            return self.admit_journal_mutation().map(|()| 0);
        }
        self.admit_change()?;
        self.admit_bytes(inode.ino, offset, buf.len())?;
        let time = now_timestamp();
        let number = inode.ino;
        let buf = if buf.len() > MAX_BATCH_WRITE_BYTES && self.journal.is_some() {
            offset
                .checked_add(buf.len() as u64)
                .filter(|end| *end <= i64::MAX as u64)
                .ok_or(Errno::EFBIG)?;
            // 2026-11-30: A large request can make short-write progress
            // without admitting more than one recoverable journal batch.
            &buf[..MAX_BATCH_WRITE_BYTES]
        } else {
            buf
        };
        // 2026-12-03: Retire the compiled-image key on both write paths.
        // Buffered bytes are visible to exec before the journal is synced.
        self.retire_exec_content_id(number);
        if self.in_memory {
            self.namespace.write_file(number, offset, buf, time)?;
        } else if self.is_journaled() {
            self.journaled(|journal, namespace| {
                journal.stage_live_write(namespace, number, offset, buf, time)
            })?;
        } else {
            self.namespace.write_file(number, offset, buf, time)?;
        }
        inode.content_gen = inode.content_gen.wrapping_add(1);
        Ok(buf.len())
    }

    /// Every regular file under the directory at `path`, or the file there.
    /// False when nothing of the kind is there.
    pub(super) fn visit_files_below(
        &mut self,
        path: &[&[u8]],
        mut visit: impl FnMut(u64, &InodeRecord),
    ) -> Result<bool, Errno> {
        let (start, record) = match self.lookup(path) {
            Err(Errno::ENOENT | Errno::ENOTDIR) => return Ok(false),
            found => found?,
        };
        if record.mode & S_IFMT == S_IFREG {
            visit(start, &record);
        }
        let mut directories = crate::IoBuffer::new();
        if record.mode & S_IFMT == S_IFDIR {
            directories.try_push(start)?;
        }
        let found = !directories.is_empty();
        while let Some(directory) = directories.pop() {
            let mut files = crate::IoBuffer::new();
            self.namespace.visit_dirents(directory, None, |_, inode, mode| {
                match mode & S_IFMT {
                    S_IFDIR => directories.try_push(inode)?,
                    S_IFREG => files.try_push(inode)?,
                    _ => {}
                }
                Ok(true)
            })?;
            for &inode in files.iter() {
                let record = self.namespace.inode(inode)?.ok_or(Errno::EIO)?;
                visit(inode, &record);
            }
        }
        Ok(found)
    }

    pub(super) fn parent<'a>(&mut self, components: &[&'a [u8]]) -> Result<(u64, &'a [u8]), Errno> {
        let (&name, ancestors) = components.split_last().ok_or(Errno::EBUSY)?;
        let (parent, _) = self.lookup(ancestors)?;
        Ok((parent, name))
    }

    pub(super) fn create_named(
        &mut self,
        components: &[&[u8]],
        mode: u32,
        uid: u32,
        gid: u32,
        target: Option<&[u8]>,
    ) -> Result<(), Errno> {
        let (parent, name) = self.parent(components)?;
        self.create(parent, name, self.new_record(mode, uid, gid), target)?;
        Ok(())
    }

    fn new_record(&self, mode: u32, uid: u32, gid: u32) -> InodeRecord {
        let mut record = InodeRecord::new(mode, uid, gid, now_timestamp());
        record.changed = self.namespace.change_time(record.changed);
        record
    }

    /// Make a directory that a mount needs. Nobody who uses the computer made
    /// it, so it gets the change time of the directory it is in and is no
    /// change by itself: see [`super::unchanged_until`].
    pub(super) fn create_mount_directory(&mut self, components: &[&[u8]]) -> Result<(), Errno> {
        let (parent, name) = self.parent(components)?;
        let mut record = InodeRecord::new(S_IFDIR | 0o755, 0, 0, now_timestamp());
        record.changed = self.inode(parent)?.changed;
        self.create(parent, name, record, None)?;
        Ok(())
    }

    pub(super) fn update_metadata(
        &mut self,
        pins: &[Option<Inode>],
        target: MetadataTarget<'_>,
        update: impl FnOnce(&mut InodeMetadata) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let number = match target {
            MetadataTarget::Path(path) => self.lookup(&split_components(path))?.0,
            MetadataTarget::Handle(handle) => {
                let index = file_handle_to_inode(handle)? as usize;
                pins.get(index).and_then(Option::as_ref).ok_or(Errno::EBADF)?.ino
            }
        };
        let after_image = self.namespace.change_time(Timestamp { seconds: i64::MIN, nanoseconds: 0 });
        let apply = |record: &mut InodeRecord| {
            let before = record.changed;
            let mut fields = InodeMetadata::from_kifs(record);
            update(&mut fields)?;
            fields.apply_to_kifs(record);
            if record.changed != before {
                record.changed = record.changed.max(after_image);
            }
            Ok(())
        };
        self.admit_change()?;
        if !self.is_journaled() {
            return self.namespace.update_inode(number, apply);
        }
        let mut record = self.inode(number)?;
        apply(&mut record)?;
        self.mutate(Mutation::SetInode { inode: number, record }, |namespace| {
            namespace.update_inode(number, |current| {
                *current = record;
                Ok(())
            })
        })
    }

    pub(super) fn statfs(&self) -> WasmStatfs {
        let usage = self.namespace.usage();
        let free = usage.capacity_blocks.saturating_sub(usage.allocated_blocks());
        let room = usage.room_for_files();
        WasmStatfs {
            f_type: crate::kifs_v3::SUPER_MAGIC,
            f_bsize: crate::kifs_v3::BLOCK_BYTES as u32,
            f_blocks: usage.capacity_blocks,
            f_bfree: free,
            f_bavail: free,
            // POSIX counts file serial numbers. A deleted file's stays used.
            f_files: self.namespace.inodes_given() + room,
            f_ffree: room,
            f_fsid: 0,
            f_namelen: 255,
            f_frsize: crate::kifs_v3::BLOCK_BYTES as u32,
            f_flags: if is_nosuid() { wasm_posix_shared::statfs_flags::ST_NOSUID } else { 0 },
            _pad: 0,
        }
    }

    pub(super) fn link(&mut self, old: &[&[u8]], new: &[&[u8]]) -> Result<(), Errno> {
        let (inode, _) = self.lookup(old)?;
        let (parent, name) = self.parent(new)?;
        let time = now_timestamp();
        self.mutate(Mutation::Link { inode, parent, name, time }, |namespace| {
            namespace.link(inode, parent, name, time)
        })
    }

    pub(super) fn remove_name(
        &mut self,
        path: &[&[u8]],
        directory: bool,
        pins: &mut [Option<Inode>],
    ) -> Result<(), Errno> {
        let (parent, name) = self.parent(path)?;
        let time = now_timestamp();
        let mut pin = None;
        self.admit_change()?;
        let (_, links) = if self.is_journaled() {
            let (inode, _) = self.namespace.lookup(parent, name)?.ok_or(Errno::ENOENT)?;
            pin = pins.iter().position(|slot| slot.as_ref().is_some_and(|entry| entry.ino == inode));
            let pinned = pin.is_some();
            self.mutate(Mutation::RemoveName { parent, name, directory, pinned, time }, |namespace| {
                namespace.remove_journaled_name(parent, name, directory, pinned, time)
            })?
        } else {
            self.namespace.remove_name_with_pin(parent, name, directory, time, |inode| {
                pin = pins.iter().position(|entry| entry.as_ref().is_some_and(|entry| entry.ino == inode));
                pin.is_some()
            })?
        };
        // The VFS pin table is updated only after the transaction succeeds.
        if let Some(index) = pin {
            pins[index].as_mut().expect("the transaction cannot change the pin table").nlink = links;
        }
        Ok(())
    }

    pub(super) fn rename(
        &mut self,
        old: &[u8],
        new: &[u8],
        pins: &mut [Option<Inode>],
    ) -> Result<Option<u64>, Errno> {
        let origin = self.parent(&split_components(old))?;
        let (source, record) = self
            .namespace
            .lookup(origin.0, origin.1)?
            .ok_or(Errno::ENOENT)?;
        let target = self.parent(&split_components(new))?;
        let replaced = self.namespace.lookup(target.0, target.1)?;
        if replaced.is_some_and(|(number, _)| number == source) {
            return Ok(None);
        }
        // Only live directory descriptions own paths. Admit every replacement
        // before committing so an allocation error leaves the namespace intact.
        let mut moved = crate::IoBuffer::new();
        if record.mode & S_IFMT == S_IFDIR {
            for (index, (_, path)) in self.directory_paths.iter().enumerate() {
                if let Some(suffix) = path.strip_prefix(old) {
                    if suffix.is_empty() || suffix.starts_with(b"/") {
                        let mut bytes = crate::IoBuffer::try_with_capacity(
                            new.len().checked_add(suffix.len()).ok_or(Errno::ENOMEM)?,
                        )?;
                        bytes.extend_from_slice(new);
                        bytes.extend_from_slice(suffix);
                        moved.try_push((index, OfdPath::copy_from(&bytes)?))?;
                    }
                }
            }
        }
        let pin = replaced.and_then(|(number, record)| {
            pins.iter_mut()
                .flatten()
                .find(|inode| inode.ino == number)
                .map(|inode| (inode, record.links))
        });
        let time = now_timestamp();
        let target_pinned = pin.is_some();
        self.mutate(Mutation::ReplaceName { from: origin, to: target, target_pinned, time }, |namespace| {
            namespace.rename(origin, target, true, target_pinned, time)
        })?;
        if let Some((pin, links)) = pin {
            pin.nlink = if pin.is_dir() { 0 } else { links - 1 };
        }
        for (index, path) in moved.iter() {
            self.directory_paths[*index].1 = path.clone();
        }
        Ok(Some(source))
    }

    pub(super) fn open_target<'a>(
        &mut self,
        components: &[&'a [u8]],
        flags: u32,
    ) -> Result<OpenTarget<'a>, Errno> {
        let Some((&name, ancestors)) = components.split_last() else {
            return Err(Errno::EISDIR);
        };
        let (parent, _) = self.lookup(ancestors)?;
        let Some((inode, record)) = self.namespace.lookup(parent, name)? else {
            if flags & O_CREAT == 0 {
                return Err(Errno::ENOENT);
            }
            if flags & O_DIRECTORY != 0 {
                return Err(Errno::ENOTDIR);
            }
            return Ok(OpenTarget::Create { parent, name });
        };
        if flags & (O_CREAT | O_EXCL) == (O_CREAT | O_EXCL) {
            return Err(Errno::EEXIST);
        }
        check_open_type(&record, flags)?;
        Ok(OpenTarget::Existing(inode, record))
    }

    pub(super) fn getdents(
        &mut self,
        inode: u64,
        record: InodeRecord,
        buf: &mut [u8],
        offset: i64,
        extra: &[(&[u8], u8, u64)],
        resume: &mut DirectoryResume,
    ) -> Result<(usize, i64, bool), Errno> {
        if offset < 0 {
            return Err(Errno::EINVAL);
        }
        if record.links == 0 {
            return Ok((0, offset, true));
        }
        if record.mode & S_IFMT != S_IFDIR {
            return Err(Errno::ENOTDIR);
        }

        let mut written = 0;
        let mut emit = |position: i64, ino: u64, kind: u8, name: &[u8]| {
            let next = position.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            let count = crate::procfs::write_dirent64(buf, written, ino, next, kind, name);
            if count == 0 {
                return if written == 0 {
                    Err(Errno::EINVAL)
                } else {
                    Ok(Some((written, position, false)))
                };
            }
            written += count;
            Ok(None)
        };
        for (position, ino, name) in [(0, inode, &b"."[..]), (1, record.parent, &b".."[..])] {
            if position >= offset {
                if let Some(full) = emit(position, ino, DT_DIR as u8, name)? {
                    return Ok(full);
                }
            }
        }
        let mut position = 2i64;
        for (index, &(name, kind, ino)) in extra.iter().enumerate() {
            if position >= offset
                && !extra[..index].iter().any(|(seen, _, _)| *seen == name)
                && self.namespace.lookup(inode, name)?.is_none()
            {
                if let Some(full) = emit(position, ino, kind, name)? {
                    return Ok(full);
                }
            }
            position = position.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        }

        // The on-disk iterator goes by name. Go on after the name that this
        // position belongs to, or count from the closest one before it.
        let mut prior = [0; 255];
        let mut prior_length = None;
        let (mut place, known) = resume.seek(offset.max(position), &mut prior);
        if let Some((cookie, length)) = known.filter(|(cookie, _)| *cookie > position) {
            prior_length = Some(length);
            position = cookie;
        }
        let mut exhausted = true;
        let start = prior;
        // Where the last name is that `buf` got.
        let mut last = None;
        self.namespace.visit_dirents(inode, prior_length.map(|n| &start[..n]), |name, child, mode| {
            if position < offset {
                position += 1;
                prior[..name.len()].copy_from_slice(name);
                prior_length = Some(name.len());
            } else {
                let next = resume.after(&place, name);
                let count = crate::procfs::write_dirent64(buf, written, child, next, dirent_type(mode), name);
                if count == 0 {
                    if written == 0 {
                        return Err(Errno::EINVAL);
                    }
                    exhausted = false;
                    return Ok(false);
                }
                last = Some((written + crate::procfs::DIRENT64_NAME, name.len()));
                written += count;
                resume.pass(&mut place, next, name);
            }
            Ok(true)
        })?;
        // Only on success: a call that meets a page missing from the cache is
        // repeated.
        if let Some((at, length)) = last {
            resume.stop(place, &buf[at..at + length]);
        } else if let Some(length) = prior_length {
            resume.stop(place, &prior[..length]);
        }
        Ok((written, place.cookie, exhausted))
    }
}

pub(super) fn now_timestamp() -> Timestamp {
    let (seconds, nanoseconds) = now();
    Timestamp {
        seconds,
        nanoseconds,
    }
}

impl InodeMetadata {
    pub(super) fn from_kifs(record: &InodeRecord) -> Self {
        Self {
            mode: record.mode & 0o7777,
            uid: record.uid,
            gid: record.gid,
            atime_sec: record.accessed.seconds,
            atime_nsec: record.accessed.nanoseconds,
            mtime_sec: record.modified.seconds,
            mtime_nsec: record.modified.nanoseconds,
            ctime_sec: record.changed.seconds,
            ctime_nsec: record.changed.nanoseconds,
        }
    }

    pub(super) fn apply_to_kifs(self, record: &mut InodeRecord) {
        record.mode = (record.mode & S_IFMT) | self.mode;
        record.uid = self.uid;
        record.gid = self.gid;
        record.accessed = Timestamp {
            seconds: self.atime_sec,
            nanoseconds: self.atime_nsec,
        };
        record.modified = Timestamp {
            seconds: self.mtime_sec,
            nanoseconds: self.mtime_nsec,
        };
        record.changed = Timestamp {
            seconds: self.ctime_sec,
            nanoseconds: self.ctime_nsec,
        };
    }
}

pub(super) fn stat(inode: u64, record: &InodeRecord) -> WasmStat {
    use crate::file_metadata::{REGULAR_IO_SIZE, STREAM_IO_SIZE, filesystem_blocks};
    WasmStat {
        st_dev: ROOTFS_DEV,
        st_ino: inode,
        st_mode: record.mode,
        st_nlink: record.links,
        st_uid: record.uid,
        st_gid: record.gid,
        st_size: record.size,
        st_atime_sec: record.accessed.seconds,
        st_atime_nsec: record.accessed.nanoseconds,
        st_mtime_sec: record.modified.seconds,
        st_mtime_nsec: record.modified.nanoseconds,
        st_ctime_sec: record.changed.seconds,
        st_ctime_nsec: record.changed.nanoseconds,
        st_rdev: record.device,
        _pad: 0,
        st_blksize: if record.mode & S_IFMT == S_IFREG { REGULAR_IO_SIZE } else { STREAM_IO_SIZE },
        // The v3 index pages are shared and charged to the volume.
        st_blocks: filesystem_blocks(record.data_blocks, crate::kifs_v3::BLOCK_BYTES as u64),
    }
}

pub(super) fn dirent_type(mode: u32) -> u8 {
    ((mode & S_IFMT) >> 12) as u8
}


fn check_open_type(record: &InodeRecord, flags: u32) -> Result<(), Errno> {
    match record.mode & S_IFMT {
        S_IFDIR => Err(Errno::EISDIR),
        S_IFLNK => Err(Errno::ELOOP),
        S_IFREG if flags & O_DIRECTORY != 0 => Err(Errno::ENOTDIR),
        S_IFREG => Ok(()),
        _ => Err(Errno::ENXIO),
    }
}

pub(super) fn open_inode(state: &mut RootfsState, number: u64, flags: u32) -> Result<i64, Errno> {
    let record = state.mounted().mount.inode(number)?;
    check_open_type(&record, flags)?;
    Ok(inode_to_file_handle(state.pin_kifs_inode(number, record, InodeKind::Regular)?))
}

// Creating a name can require a slot for a new open description. Reserve that
// slot through the shared inode arena before committing the filesystem change.
pub(super) fn open_file(
    state: &mut RootfsState,
    components: &[&[u8]],
    flags: u32,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<i64, Errno> {
    let kifs = state.mounted().mount;
    let target = kifs.open_target(components, flags)?;
    open_found(state, target, flags, mode, uid, gid)
}

/// Make the file `name` in the directory `parent` and open it. There is no such
/// name yet.
pub(super) fn create_file(
    state: &mut RootfsState,
    parent: u64,
    name: &[u8],
    flags: u32,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<i64, Errno> {
    open_found(state, OpenTarget::Create { parent, name }, flags, mode, uid, gid)
}

fn open_found(
    state: &mut RootfsState,
    target: OpenTarget<'_>,
    flags: u32,
    mode: u32,
    uid: u32,
    gid: u32,
) -> Result<i64, Errno> {
    let index = match target {
        OpenTarget::Existing(number, record) => {
            let index = state.pin_kifs_inode(number, record, InodeKind::Regular)?;
            if flags & O_TRUNC != 0 && flags & O_ACCMODE != O_RDONLY {
                if let Err(error) = state.truncate_kifs(index, 0) {
                    state.get_mut(index).unwrap().open_count -= 1;
                    state.release_unreferenced_inode(index)?;
                    return Err(error);
                }
            }
            index
        }
        OpenTarget::Create { parent, name } => {
            // Prepare the live handle before making the name durable.
            state.reserve_inode_slots(1)?;
            let kifs = state.kifs.as_mut().ok_or(Errno::EIO)?;
            let record = kifs.new_record(S_IFREG | (mode & 0o1777), uid, gid);
            let number = kifs.create(parent, name, record, None)?;
            let mut inode = Inode::new(InodeKind::Regular, 1, number);
            inode.open_count = 1;
            state.insert_prepared_inode(inode)
        }
    };
    Ok(inode_to_file_handle(index))
}

/// `found` is the inode at `path`, if the caller knows it.
pub(super) fn open_directory_handle(state: &mut RootfsState, path: &OfdPath, found: Option<u64>) -> Result<i64, Errno> {
    let kifs = state.mounted().mount;
    let (number, record) = match found {
        Some(number) => (number, kifs.inode(number)?),
        None => kifs.lookup(&split_components(path))?,
    };
    if record.mode & S_IFMT != S_IFDIR { return Err(Errno::ENOTDIR); }
    let add_path = !kifs.directory_paths.iter().any(|(id, _)| *id == number);
    if add_path { kifs.directory_paths.try_reserve(1)?; }
    let index = state.pin_kifs_inode(number, record, InodeKind::Dir)?;
    if add_path {
        state.kifs.as_mut().unwrap().directory_paths.push((number, path.clone()));
    }
    Ok(inode_to_file_handle(index))
}

pub(super) fn pin_directory(state: &mut RootfsState, comps: &[&[u8]]) -> Result<u32, Errno> {
    let kifs = state.mounted().mount;
    let (number, record) = kifs.lookup(comps)?;
    if record.mode & S_IFMT != S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    state.pin_kifs_inode(number, record, InodeKind::Dir)
}

impl MountedKifs {
    pub(super) fn read_directory_entry(
        &mut self,
        directory: &Inode,
        iter: &mut DirIter,
        name_buf: &mut [u8],
    ) -> Result<Option<(u64, u32, usize)>, Errno> {
        let mut name = [0; 255];
        let next = self.namespace.next_dirent(directory.ino, iter.last_name.as_deref(), &mut name)?;
        let Some((length, number, record)) = next else {
            iter.exhausted = true;
            return Ok(None);
        };
        name_buf.get_mut(..length).ok_or(Errno::EINVAL)?.copy_from_slice(&name[..length]);
        iter.last_name = Some(name[..length].to_vec());
        Ok(Some((number, u32::from(dirent_type(record.mode)), length)))
    }
}

pub(super) fn release_unreferenced_inode(state: &mut RootfsState, index: u32) -> Result<(), Errno> {
    if state.get(index).is_some_and(|inode| inode.open_count == 0 && inode.map_pins == 0) {
        let inode = state.inodes[index as usize].take().unwrap();
        state.free_inodes.push(index);
        let kifs = state.kifs.as_mut().unwrap();
        if inode.is_dir() {
            kifs.directory_paths.retain(|(number, _)| *number != inode.ino);
        }
        if inode.nlink == 0 {
            kifs.retire_exec_content_id(inode.ino);
            return kifs.release_orphan(inode.ino);
        }
    }
    Ok(())
}

impl Inode {
    /// Nothing of the file is elsewhere any more, for open descriptors too.
    fn keep_contents_here(&mut self) {
        self.kind = InodeKind::Regular;
        self.deferred_digest = crate::sdef::DIGEST_NONE;
        self.deferred_uri = OwnedMetadata::empty(&ROOTFS_METADATA);
    }
}

impl RootfsState {
    pub(super) fn pin_kifs_inode(
        &mut self,
        number: u64,
        record: crate::kifs_v3::InodeRecord,
        kind: InodeKind,
    ) -> Result<u32, Errno> {
        if let Some((index, inode)) = self.inodes.iter_mut().enumerate().find_map(|(index, slot)| {
            slot.as_mut().filter(|inode| inode.ino == number).map(|inode| (index, inode))
        }) {
            inode.open_count = inode.open_count.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            return Ok(index as u32);
        }
        let mut inode = Inode::new(kind, record.links, number);
        // One of its names could be under `/var/log`.
        inode.in_var_log = record.links > 1 && !inode.is_dir();
        if matches!(inode.kind, InodeKind::Regular) {
            let namespace = &mut self.kifs.as_mut().ok_or(Errno::EIO)?.namespace;
            // A deferred file has no blocks.
            if record.data_blocks == 0 && let Some(file) = namespace.deferred_file(number)? {
                inode.deferred_digest = file.digest;
                inode.kind = if file.reference == 0 {
                    inode.deferred_uri = own_metadata(&file.address)?;
                    InodeKind::Deferred { size: record.size }
                } else {
                    InodeKind::LazyMember {
                        archive_id: u32::try_from(file.reference).map_err(|_| Errno::EIO)?,
                        source_path: own_metadata(&file.address)?,
                        size: record.size,
                    }
                };
            }
        }
        inode.open_count = 1;
        self.insert_inode(inode)
    }

    /// The bytes of a deferred file have arrived: `contents` is all of them.
    pub(super) fn own_contents(&mut self, index: u32, contents: &[u8]) -> Result<(), Errno> {
        let inode = self.inodes.get_mut(index as usize).and_then(Option::as_mut).ok_or(Errno::EBADF)?;
        self.kifs.as_mut().ok_or(Errno::EIO)?.namespace.own_contents(inode.ino, contents)?;
        inode.keep_contents_here();
        Ok(())
    }

    pub(super) fn truncate_kifs(&mut self, index: u32, length: i64) -> Result<(), Errno> {
        let size = u64::try_from(length).map_err(|_| Errno::EINVAL)?;
        let inode = self.inodes.get_mut(index as usize).and_then(Option::as_mut).ok_or(Errno::EBADF)?;
        if inode.group_read_leases != 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        let kifs = self.kifs.as_mut().ok_or(Errno::EIO)?;
        let number = inode.ino;
        let time = now_timestamp();
        kifs.retire_exec_content_id(number);
        kifs.mutate(Mutation::Truncate { inode: number, size, time }, |namespace| {
            namespace.truncate_file(number, size, time)
        })?;
        if size == 0 {
            inode.keep_contents_here();
        }
        inode.content_gen = inode.content_gen.wrapping_add(1);
        Ok(())
    }
}
