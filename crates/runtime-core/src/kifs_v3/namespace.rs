//! Canonical inode encoding and on-demand namespace operations.
use crate::IoBuffer;
use super::image_note::mark_moved;
use super::{BLOCK_BYTES, Key, KifsVolume, KifsVolumeBuilder, Transaction};
use crate::filesystem_tree::{MAX_VALUE_BYTES, ORPHAN_KIND};
use crate::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{
    S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK, S_ISGID, S_ISUID,
};

pub(crate) mod deferred;
mod write_buffer;
pub(super) use write_buffer::WriteBuffer;
pub(super) use write_buffer::RANGE_BYTES;

pub const ROOT_INODE: u64 = 1;
pub const SYMLINK_TARGET: u32 = 1;
pub const DEFERRED_FILE: u32 = 2;
pub const IMAGE_METADATA: u32 = 3;
pub(crate) const INODE_BYTES: usize = 96;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InodeRecord {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub links: u32,
    pub size: u64,
    pub parent: u64,
    pub device: u64,
    pub data_blocks: u64,
    pub accessed: Timestamp,
    pub modified: Timestamp,
    pub changed: Timestamp,
}

impl InodeRecord {
    fn clear_setid_on_modify(&mut self) {
        self.mode &= !S_ISUID;
        if self.mode & 0o0010 != 0 {
            self.mode &= !S_ISGID;
        }
    }

    pub(crate) fn new(mode: u32, uid: u32, gid: u32, time: Timestamp) -> Self {
        Self {
            mode,
            uid,
            gid,
            links: 1,
            size: 0,
            parent: 0,
            device: 0,
            data_blocks: 0,
            accessed: time,
            modified: time,
            changed: time,
        }
    }

    fn is_valid(&self) -> bool {
        let file_type = self.mode & S_IFMT;
        self.mode & !(S_IFMT | 0o7777) == 0
            && matches!(
                file_type,
                S_IFREG | S_IFDIR | S_IFLNK | S_IFIFO | S_IFSOCK | S_IFBLK | S_IFCHR
            )
            && (file_type == S_IFDIR) == (self.parent != 0)
            && (matches!(file_type, S_IFBLK | S_IFCHR) || self.device == 0)
            && (file_type == S_IFREG || self.data_blocks == 0)
            && self.data_blocks <= self.size.div_ceil(BLOCK_BYTES as u64)
            && [self.accessed, self.modified, self.changed].iter().all(|time| time.nanoseconds < 1_000_000_000)
    }

    pub fn encode(self) -> Result<[u8; INODE_BYTES], Errno> {
        if !self.is_valid() {
            return Err(Errno::EINVAL);
        }
        let mut bytes = [0; INODE_BYTES];
        bytes[..4].copy_from_slice(&self.mode.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.uid.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.gid.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.links.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.size.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.parent.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.device.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.data_blocks.to_le_bytes());
        for (slot, time) in
            bytes[48..]
                .chunks_exact_mut(16)
                .zip([self.accessed, self.modified, self.changed])
        {
            slot[..8].copy_from_slice(&time.seconds.to_le_bytes());
            slot[8..12].copy_from_slice(&time.nanoseconds.to_le_bytes());
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8; INODE_BYTES]) -> Result<Self, Errno> {
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let wide = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let time = |at| Timestamp {
            seconds: i64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()),
            nanoseconds: word(at + 8),
        };
        let inode = Self {
            mode: word(0),
            uid: word(4),
            gid: word(8),
            links: word(12),
            size: wide(16),
            parent: wide(24),
            device: wide(32),
            data_blocks: wide(40),
            accessed: time(48),
            modified: time(64),
            changed: time(80),
        };
        // The times leave four bytes of each slot unused.
        if !inode.is_valid() || [60, 76, 92].iter().any(|&unused| word(unused) != 0) {
            return Err(Errno::EIO);
        }
        Ok(inode)
    }
}

/// Filesystem operations address an inode number or a name relative to a
/// directory inode. Path resolution and guest credentials belong to the VFS.
/// Directory-entry lookups, counted so tests can check a listing's cost.
#[cfg(test)]
pub(crate) static NEXT_DIRENT_CALLS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub struct KifsNamespace<S> {
    pub(super) volume: KifsVolume<S>,
    prepared: Option<KifsVolume<S>>,
    pub(super) write_buffer: WriteBuffer,
    /// The inode that [`Self::record`] found, when the cache does not have it.
    found: Option<InodeRecord>,
    /// `None` for a disk from before the note.
    pub(super) image: Option<super::ImageNote>,
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub fn format(
        storage: S,
        capacity_blocks: u64,
        identity: [u8; 32],
        time: Timestamp,
    ) -> Result<Self, Errno> {
        let mut builder = KifsVolumeBuilder::new(storage, capacity_blocks, identity)?;
        let root = InodeRecord {
            mode: S_IFDIR | 0o755,
            uid: 0,
            gid: 0,
            links: 2,
            size: 0,
            parent: ROOT_INODE,
            device: 0,
            data_blocks: 0,
            accessed: time,
            modified: time,
            changed: time,
        };
        builder.push_metadata(Key::Inode(ROOT_INODE), &root.encode()?)?;
        Self::open(builder.finish(ROOT_INODE + 1)?)
    }

    fn new(volume: KifsVolume<S>) -> Self {
        Self {
            volume,
            prepared: None,
            write_buffer: WriteBuffer::default(),
            found: None,
            image: None,
        }
    }

    pub fn open(volume: KifsVolume<S>) -> Result<Self, Errno> {
        let mut namespace = Self::new(volume);
        let root = namespace.inode(ROOT_INODE)?.ok_or(Errno::EIO)?;
        if root.mode & S_IFMT != S_IFDIR || root.parent != ROOT_INODE || root.links == 0 {
            return Err(Errno::EIO);
        }
        namespace.read_image_note()?;
        Ok(namespace)
    }

    pub fn into_volume(self) -> KifsVolume<S> {
        self.volume
    }

    pub(crate) fn compact_journal_checkpoint<T: PositionedStorage>(
        &mut self,
        target: T,
        identity: [u8; 32],
    ) -> Result<KifsVolume<T>, Errno> {
        if identity == self.volume.live.identity {
            return Err(Errno::EINVAL);
        }
        // Stream the admitted tree and buffered ranges into the successor
        // without allocating index or payload pages in the predecessor.
        let mut candidate = self.volume.build_checkpoint(target, identity, Some(&self.write_buffer), None)?;
        // It replaces the only disk, so read it all back before that.
        candidate.verify()?;
        Ok(candidate)
    }

    /// The file grows with every commit, even at constant logical usage. A copy
    /// is due when it would give back at least as much as it writes, so that
    /// copies never cost more than the writes that made them due.
    pub(crate) fn needs_compaction(&self) -> Result<bool, Errno> {
        let size = self.size()?;
        Ok(size.file > (32 * 1024 * 1024).max(size.live.saturating_mul(2)))
    }

    pub(crate) fn size(&self) -> Result<crate::rootfs::DiskSize, Errno> {
        Ok(crate::rootfs::DiskSize {
            file: super::offset(self.volume.live.end)?,
            live: self.volume.usage().allocated_blocks() * super::BLOCK_BYTES as u64,
        })
    }

    pub(crate) fn prepare_handoff(&mut self, target: S, identity: [u8; 32]) -> Result<(), Errno> {
        if self.prepared.is_some() { return Err(Errno::EBUSY); }
        if identity == self.volume.live.identity { return Err(Errno::EINVAL); }
        let candidate = self.volume.compact_into_as(target, identity)?;
        self.prepared = Some(Self::open(candidate)?.into_volume());
        self.volume.handoff_pending = true;
        Ok(())
    }

    pub(crate) fn cancel_handoff(&mut self) {
        self.prepared = None;
        self.volume.handoff_pending = false;
    }

    pub(crate) fn activate_handoff(&mut self, active_storage: S) -> Result<(), Errno> {
        let mut next = self.prepared.take().ok_or(Errno::EINVAL)?;
        // The adapter now routes the active import to the verified target.
        // Directory descriptions, open inodes, mappings and orphan pins stay
        // mounted. No read, allocation or orphan recovery occurs at cutover.
        next.storage = active_storage;
        next.group_commit = self.volume.group_commit;
        next.epoch.enabled = self.volume.epoch.enabled;
        self.volume = next;
        Ok(())
    }

    pub(crate) fn usage(&self) -> super::Usage {
        self.write_buffer.usage(self.volume.usage())
    }

    /// How many inode numbers were given to files so far. None is given twice.
    pub(crate) fn inodes_given(&self) -> u64 {
        self.volume.next_inode() - ROOT_INODE
    }

    fn transaction<R>(
        &mut self,
        apply: impl FnOnce(&mut Transaction<'_, S>) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        self.volume.transaction_with_buffered_blocks(self.write_buffer.reserved_blocks(), apply)
    }

    pub(crate) fn sync(&mut self) -> Result<(), Errno> {
        self.volume.publish_pending()
    }

    pub(crate) fn enable_group_commit(&mut self) {
        self.volume.group_commit = true;
        self.volume.epoch.enabled = true;
    }

    pub fn inode(&mut self, inode: u64) -> Result<Option<InodeRecord>, Errno> {
        Ok(self.record(inode)?.copied())
    }

    /// An inode, where it is in memory: most are only looked at.
    #[inline]
    pub(crate) fn record(&mut self, inode: u64) -> Result<Option<&InodeRecord>, Errno> {
        self.found = self.write_buffer.inode(inode);
        if self.found.is_none() {
            if self.volume.cached_inode(inode).is_some() {
                return Ok(self.volume.cached_inode(inode));
            }
            self.found = self.volume.uncached_inode(inode)?;
        }
        Ok(self.found.as_ref())
    }

    pub(crate) fn update_inode(
        &mut self,
        inode: u64,
        update: impl FnOnce(&mut InodeRecord) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.transaction(|tx| {
            let mut record = transaction_inode(tx, inode)?.ok_or(Errno::ENOENT)?;
            update(&mut record)?;
            tx.put_metadata(Key::Inode(inode), &record.encode()?)
        })
    }

    pub fn lookup(
        &mut self,
        parent: u64,
        name: &[u8],
    ) -> Result<Option<(u64, InodeRecord)>, Errno> {
        Ok(self.find(parent, name)?.map(|(inode, record)| (inode, *record)))
    }

    /// [`Self::lookup`], without a copy of the inode.
    #[optimize(speed)]
    pub(crate) fn find(&mut self, parent: u64, name: &[u8]) -> Result<Option<(u64, &InodeRecord)>, Errno> {
        let child = match name {
            b"." | b".." => None,
            _ => match self.volume.cached_name(parent, name) {
                Some(inode) => Some(inode),
                None => Some(self.volume.uncached_name(parent, name)?),
            }
            .filter(|&inode| inode != 0),
        };
        let child = match child {
            // Only a directory has names in it.
            Some(child) => child,
            None => {
                let directory = self.record(parent)?.ok_or(Errno::ENOENT)?;
                match (directory.mode & S_IFMT, name) {
                    (S_IFDIR, b".") => parent,
                    (S_IFDIR, b"..") => directory.parent,
                    (S_IFDIR, _) => return Ok(None),
                    _ => return Err(Errno::ENOTDIR),
                }
            }
        };
        let record = self.record(child)?.filter(|record| record.links != 0).ok_or(Errno::EIO)?;
        Ok(Some((child, record)))
    }

    /// Walk components that the VFS has resolved for this mount. The VFS
    /// handles permission checks, symlink expansion, and mount crossings.
    pub fn walk<'a>(
        &mut self,
        start: u64,
        components: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<(u64, InodeRecord), Errno> {
        let mut inode = start;
        for name in components {
            (inode, _) = self.find(inode, name)?.ok_or(Errno::ENOENT)?;
        }
        Ok((inode, self.inode(inode)?.ok_or(Errno::ENOENT)?))
    }

    pub(crate) fn lookup_path(&mut self, path: &[u8]) -> Result<(u64, InodeRecord), Errno> {
        self.walk(ROOT_INODE, path.split(|&byte| byte == b'/').filter(|name| !name.is_empty()))
    }

    pub fn for_directory(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        mut visit: impl FnMut(&[u8], u64) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if self.inode(parent)?.ok_or(Errno::ENOENT)?.mode & S_IFMT != S_IFDIR {
            return Err(Errno::ENOTDIR);
        }
        self.volume.for_directory(parent, after, |name, record| {
            let inode = u64::from_le_bytes(record.try_into().map_err(|_| Errno::EIO)?);
            if inode == 0 {
                return Err(Errno::EIO);
            }
            visit(name, inode)
        })
    }

    /// Advances with every committed change to the volume.
    #[cfg(test)]
    pub(crate) fn revision(&self) -> u64 {
        self.volume.revision
    }

    pub(crate) fn forget_records(&mut self) {
        self.volume.forget_records();
    }

    /// How many names the cache has room for.
    #[cfg(test)]
    pub(crate) fn remembered(&self) -> usize {
        self.volume.records.names()
    }

    /// Read one directory entry after the given name into caller-owned space.
    /// The caller has already checked the parent inode's type.
    /// The names in `parent` after `after`, with their inodes and modes, until
    /// `visit` returns false.
    pub(crate) fn visit_dirents(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        mut visit: impl FnMut(&[u8], u64, u32) -> Result<bool, Errno>,
    ) -> Result<(), Errno> {
        let prefix = super::key_prefix(2, parent);
        let mut from = match after {
            Some(name) => super::EncodedKey::new(Key::Dirent { parent, name })?,
            None => super::EncodedKey::from_bytes(&prefix),
        };
        let mut after = after;
        let mut bytes = IoBuffer::try_filled(super::PAGE_BYTES, 0)?;
        let mut listing = super::Listing::of(parent);
        while let Some(next) = self.volume.names_page(parent, &from, &mut bytes)? {
            let page = super::Page::open(&bytes, 0)?;
            for slot in page.lower_bound(from.bytes())?..page.count {
                let (key, inode) = page.record(slot)?;
                let Some(name) = key.strip_prefix(&prefix) else { return Ok(()) };
                if after.take() == Some(name) {
                    continue;
                }
                let inode = u64::from_le_bytes(inode.try_into().map_err(|_| Errno::EIO)?);
                let mode = self.volume.listed_mode(inode, &mut listing)?;
                #[cfg(test)]
                NEXT_DIRENT_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if !visit(name, inode, mode)? {
                    return Ok(());
                }
            }
            match next {
                Some(next) if next.bytes().starts_with(&prefix) => from = next,
                _ => return Ok(()),
            }
        }
        // Nothing is edited during a walk, so this is before the first page.
        self.visit_edited_dirents(parent, after, visit)
    }

    /// [`Self::visit_dirents`] while edits of these names are pending. Reads a few names at a
    /// time, because each read starts with a search.
    fn visit_edited_dirents(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        mut visit: impl FnMut(&[u8], u64, u32) -> Result<bool, Errno>,
    ) -> Result<(), Errno> {
        const NAMES_BYTES: usize = 2048;
        let mut last = IoBuffer::copy_from(after.unwrap_or(b""))?;
        let mut names = IoBuffer::try_with_capacity(NAMES_BYTES)?;
        loop {
            names.clear();
            let after = Some(&last[..]).filter(|name| !name.is_empty());
            let all = self.volume.visit_directory(parent, after, |name, inode| {
                if names.len() + 9 + name.len() > NAMES_BYTES {
                    return Ok(false);
                }
                names.push(name.len() as u8);
                names.extend_from_slice(inode);
                names.extend_from_slice(name);
                Ok(true)
            })?;
            let mut rest = &names[..];
            let mut name = &[][..];
            while let Some((&length, entry)) = rest.split_first() {
                let (inode, entry) = entry.split_first_chunk().ok_or(Errno::EIO)?;
                (name, rest) = entry.split_at_checked(usize::from(length)).ok_or(Errno::EIO)?;
                let inode = u64::from_le_bytes(*inode);
                let record = self.record(inode)?.filter(|record| record.links != 0).ok_or(Errno::EIO)?;
                #[cfg(test)]
                NEXT_DIRENT_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                if !visit(name, inode, record.mode)? {
                    return Ok(());
                }
            }
            if all {
                return Ok(());
            }
            last.clear();
            last.try_reserve(name.len())?;
            last.extend_from_slice(name);
        }
    }

    pub(crate) fn next_dirent(
        &mut self,
        parent: u64,
        after: Option<&[u8]>,
        name: &mut [u8],
    ) -> Result<Option<(usize, u64, InodeRecord)>, Errno> {
        #[cfg(test)]
        NEXT_DIRENT_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let Some((length, inode)) = self.volume.next_in_directory(parent, after, name)? else {
            return Ok(None);
        };
        let record = self
            .inode(inode)?
            .filter(|record| record.links != 0)
            .ok_or(Errno::EIO)?;
        Ok(Some((length, inode, record)))
    }

    pub fn read_file(
        &mut self,
        inode: u64,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize, Errno> {
        let record = self.record(inode)?.ok_or(Errno::ENOENT)?;
        let (size, data_blocks) = (record.size, record.data_blocks);
        match record.mode & S_IFMT {
            S_IFREG => {}
            S_IFDIR => return Err(Errno::EISDIR),
            _ => return Err(Errno::EINVAL),
        }
        // A deferred file has no blocks.
        if data_blocks == 0 && inode < self.volume.first_made {
            reject_deferred(Errno::ENOTSUP, self.volume.lookup(
                Key::Attribute {
                    inode,
                    kind: DEFERRED_FILE,
                    chunk: 0,
                },
                &mut [],
            ))?;
        }
        let length = output
            .len()
            .min(usize::try_from(size.saturating_sub(offset)).unwrap_or(usize::MAX));
        let mut read = 0;
        while read < length {
            let position = offset + read as u64;
            let within = (position % BLOCK_BYTES as u64) as usize;
            let full = ((length - read) / BLOCK_BYTES).min(super::BLOCK_BATCH);
            if within == 0 && full > 1 {
                let bytes = full * BLOCK_BYTES;
                self.volume.read_file_blocks(inode, position / BLOCK_BYTES as u64, &mut output[read..read + bytes])?;
                read += bytes;
                continue;
            }
            let amount = (length - read).min(BLOCK_BYTES - within);
            self.volume.read_in_block(
                inode, position / BLOCK_BYTES as u64, within, &mut output[read..read + amount],
            )?;
            read += amount;
        }
        self.write_buffer.read(inode, offset, &mut output[..length]);
        Ok(length)
    }

    pub fn write_file(
        &mut self,
        inode: u64,
        offset: u64,
        input: &[u8],
        time: Timestamp,
    ) -> Result<(), Errno> {
        self.write_file_with_times(inode, offset, input, time, self.change_time(time))
    }

    fn write_file_with_times(
        &mut self,
        inode: u64,
        offset: u64,
        input: &[u8],
        modified: Timestamp,
        changed: Timestamp,
    ) -> Result<(), Errno> {
        let end = offset
            .checked_add(input.len() as u64)
            .filter(|end| *end <= i64::MAX as u64)
            .ok_or(Errno::EFBIG)?;
        // Most writes change one block.
        let mut in_place: (Option<BlockChange>, IoBuffer<BlockChange>) = (None, IoBuffer::new());
        let first_made = self.volume.first_made;
        self.transaction(|transaction| {
            let mut record = transaction_inode(transaction, inode)?.ok_or(Errno::ENOENT)?;
            match record.mode & S_IFMT {
                S_IFREG => {}
                S_IFDIR => return Err(Errno::EISDIR),
                _ => return Err(Errno::EINVAL),
            }
            if record.data_blocks == 0 && inode < first_made {
                reject_deferred(Errno::EROFS, transaction.lookup(
                    Key::Attribute {
                        inode,
                        kind: DEFERRED_FILE,
                        chunk: 0,
                    },
                    &mut [],
                ))?;
            }
            if input.is_empty() {
                return Ok(());
            }
            let old_size = record.size;
            record.size = record.size.max(end);
            record.clear_setid_on_modify();
            record.modified = modified;
            record.changed = changed;
            let width = BLOCK_BYTES as u64;
            if offset / width > old_size / width {
                clear_past_end(transaction, inode, old_size)?;
            }
            let mut written = 0;
            let mut bytes = [0; BLOCK_BYTES];
            let mut is_clear = true;
            let mut last_block = None;
            while written < input.len() {
                let position = offset + written as u64;
                let block = position / BLOCK_BYTES as u64;
                let within = (position % BLOCK_BYTES as u64) as usize;
                let full = ((input.len() - written) / BLOCK_BYTES).min(super::BLOCK_BATCH);
                if within == 0 && position >= old_size && full != 0 {
                    let bytes = full * BLOCK_BYTES;
                    // An allocated block beyond EOF would contradict the inode.
                    let is_first = record.data_blocks == 0 && inode >= first_made;
                    record.data_blocks += full as u64;
                    let final_batch = written + bytes == input.len();
                    let encoded = final_batch.then(|| record.encode()).transpose()?;
                    transaction.append_file_blocks(inode, block, &input[written..written + bytes], encoded.as_ref().map(|record| record.as_slice()), is_first)?;
                    written += bytes;
                    if final_batch { return Ok(()); }
                    continue;
                }
                let count = (input.len() - written).min(BLOCK_BYTES - within);
                let beyond_eof = position - within as u64 >= old_size;
                if !beyond_eof
                    && let Some((location, _)) = transaction.tree.block_location(transaction.next, inode, block)?
                    && let Some(at) = super::block_in_memory(transaction.tree.journal_tail_start, location)?
                {
                    let end = (old_size - (position - within as u64)).min(width) as usize;
                    transaction.tree.storage.reserve(at + within as u64, count)?;
                    let change = BlockChange { at, end, within, input: written..written + count };
                    match &mut in_place.0 {
                        Some(_) => in_place.1.try_push(change)?,
                        first => *first = Some(change),
                    }
                    written += count;
                    continue;
                }
                let previous = if beyond_eof {
                    if !is_clear {
                        bytes.fill(0);
                    }
                    None
                } else {
                    let previous =
                        transaction.tree.read_block_location(transaction.next, inode, block, &mut bytes)?;
                    // See `clear_past_end`. This block is written anyway.
                    let end = (old_size - (position - within as u64)).min(width) as usize;
                    bytes[end..].fill(0);
                    previous
                };
                is_clear = false;
                let is_first = record.data_blocks == 0 && inode >= first_made;
                record.data_blocks += u64::from(previous.is_none());
                bytes[within..within + count].copy_from_slice(&input[written..written + count]);
                written += count;
                if beyond_eof {
                    // The append validates that insertion actually adds a
                    // block. An unexpected live reference is corruption.
                    let final_block = written == input.len();
                    let encoded = final_block.then(|| record.encode()).transpose()?;
                    transaction.append_file_blocks(
                        inode,
                        block,
                        &bytes,
                        encoded.as_ref().map(|value| value.as_slice()),
                        is_first,
                    )?;
                    if final_block {
                        return Ok(());
                    }
                } else if written == input.len() {
                    let reference = match previous.filter(|_| written == count) {
                        Some(previous) => transaction.tree.replace_block(previous, &bytes, within..within + count)?,
                        None => transaction.tree.append_block(&bytes)?,
                    };
                    last_block = Some((super::EncodedKey::new(Key::Block { inode, block })?,
                        reference.encode()));
                } else {
                    transaction.put_block(inode, block, &bytes)?;
                }
            }
            let encoded = record.encode()?;
            if let Some((block_key, reference)) = last_block {
                let key = super::EncodedKey::new(Key::Inode(inode))?;
                transaction.apply_edits(&[super::Edit::point(key.bytes(), Some(&encoded)),
                    super::Edit::point(block_key.bytes(), Some(&reference))])
            } else {
                transaction.put_metadata(Key::Inode(inode), &encoded)
            }
        })?;
        // Last, because a write that is refused must change nothing. The memory
        // for it is reserved, so this cannot fail.
        let (first, more) = in_place;
        for BlockChange { at, end, within, input: part } in first.iter().chain(more.iter()) {
            let storage = &mut self.volume.storage;
            if within > end {
                storage.write_all_at(at + *end as u64, &[0; BLOCK_BYTES][*end..*within])?;
            }
            storage.write_all_at(at + *within as u64, &input[part.clone()])?;
        }
        Ok(())
    }

    pub(crate) fn truncate_file(
        &mut self,
        inode: u64,
        size: u64,
        time: Timestamp,
    ) -> Result<(), Errno> {
        let changed = self.change_time(time);
        self.transaction(|tx| {
            let mut record = transaction_inode(tx, inode)?.ok_or(Errno::ENOENT)?;
            if record.mode & S_IFMT != S_IFREG {
                return Err(Errno::EINVAL);
            }
            if size == 0 {
                // An empty file needs no bytes from elsewhere.
                tx.remove_attribute(inode, DEFERRED_FILE)?;
            } else {
                reject_deferred(Errno::EROFS, tx.lookup(
                    Key::Attribute {
                        inode,
                        kind: DEFERRED_FILE,
                        chunk: 0,
                    },
                    &mut [],
                ))?;
            }
            if size < record.size {
                let width = BLOCK_BYTES as u64;
                let removed = tx.remove_blocks_from(inode, size.div_ceil(width))?;
                record.data_blocks = record.data_blocks.checked_sub(removed).ok_or(Errno::EIO)?;
                let tail = (size % width) as usize;
                if tail != 0 {
                    let mut bytes = [0; BLOCK_BYTES];
                    if tx.read_block(inode, size / width, &mut bytes)? {
                        bytes[tail..].fill(0);
                        tx.put_block(inode, size / width, &bytes)?;
                    }
                }
            } else if size > record.size {
                clear_past_end(tx, inode, record.size)?;
            }
            if record.size != size {
                record.clear_setid_on_modify();
            }
            record.size = size;
            record.modified = time;
            record.changed = changed;
            tx.put_metadata(Key::Inode(inode), &record.encode()?)
        })
    }

    pub fn read_link(&mut self, inode: u64, output: &mut [u8]) -> Result<usize, Errno> {
        let record = self.inode(inode)?.ok_or(Errno::ENOENT)?;
        if record.mode & S_IFMT != S_IFLNK {
            return Err(Errno::EINVAL);
        }
        let length = output
            .len()
            .min(usize::try_from(record.size).unwrap_or(usize::MAX));
        let mut read = 0;
        let mut piece = [0; MAX_VALUE_BYTES];
        for chunk in 0..length.div_ceil(MAX_VALUE_BYTES) {
            let key = Key::Attribute {
                inode,
                kind: SYMLINK_TARGET,
                chunk: u32::try_from(chunk).map_err(|_| Errno::EIO)?,
            };
            let actual = self.volume.lookup(key, &mut piece)?.ok_or(Errno::EIO)?;
            let expected = (record.size - read as u64).min(MAX_VALUE_BYTES as u64) as usize;
            if actual != expected {
                return Err(Errno::EIO);
            }
            let amount = (length - read).min(actual);
            output[read..read + amount].copy_from_slice(&piece[..amount]);
            read += amount;
        }
        Ok(read)
    }

    /// Publish a new filesystem object with its first name. A symlink is
    /// stored as bounded metadata chunks in the same transaction.
    pub fn create(
        &mut self,
        parent: u64,
        name: &[u8],
        record: InodeRecord,
        symlink: Option<&[u8]>,
    ) -> Result<u64, Errno> {
        if (record.mode & S_IFMT == S_IFLNK) != symlink.is_some()
            || symlink.is_some_and(|target| target.is_empty() || target.contains(&0))
        {
            return Err(Errno::EINVAL);
        }
        let size = symlink.map_or(0, |target| target.len() as u64);
        self.create_with(parent, name, record, size, |inode, mut put| {
            let key = |chunk| Key::Attribute { inode, kind: SYMLINK_TARGET, chunk };
            symlink.map_or(Ok(()), |target| deferred::visit_stream(&mut put, key, &[target]))
        })
    }

    /// Publish a file of `size` bytes that are elsewhere.
    pub(crate) fn create_deferred(
        &mut self,
        parent: u64,
        name: &[u8],
        record: InodeRecord,
        size: u64,
        file: &deferred::AssembledDescriptor<'_>,
    ) -> Result<u64, Errno> {
        // From now on, a new file can be one that has to be fetched.
        self.volume.first_made = u64::MAX;
        self.create_with(parent, name, record, size, |inode, mut put| {
            file.encode(false, |chunk| Key::Attribute { inode, kind: DEFERRED_FILE, chunk }, &mut put)
        })
    }

    /// Put all bytes of a deferred file into the volume. Nothing about the file
    /// changes that a program can see.
    pub(crate) fn own_contents(&mut self, inode: u64, contents: &[u8]) -> Result<(), Errno> {
        self.transaction(|transaction| {
            let mut record = transaction_inode(transaction, inode)?.ok_or(Errno::ENOENT)?;
            if record.data_blocks != 0 || record.size != contents.len() as u64 {
                return Err(Errno::EIO);
            }
            transaction.remove_attribute(inode, DEFERRED_FILE)?;
            const BATCH: usize = super::BLOCK_BATCH * BLOCK_BYTES;
            for (batch, bytes) in contents.chunks(BATCH).enumerate() {
                let first = (batch * super::BLOCK_BATCH) as u64;
                let (whole, rest) = bytes.split_at(bytes.len() / BLOCK_BYTES * BLOCK_BYTES);
                if !whole.is_empty() {
                    transaction.append_file_blocks(inode, first, whole, None, false)?;
                }
                if !rest.is_empty() {
                    let mut last = [0; BLOCK_BYTES];
                    last[..rest.len()].copy_from_slice(rest);
                    let block = first + (whole.len() / BLOCK_BYTES) as u64;
                    transaction.append_file_blocks(inode, block, &last, None, false)?;
                }
            }
            record.data_blocks = contents.len().div_ceil(BLOCK_BYTES) as u64;
            transaction.put_metadata(Key::Inode(inode), &record.encode()?)
        })
    }

    /// Say anew where the bytes of a deferred file are.
    pub(crate) fn describe_deferred(
        &mut self,
        inode: u64,
        file: &deferred::AssembledDescriptor<'_>,
    ) -> Result<(), Errno> {
        self.volume.first_made = u64::MAX;
        self.transaction(|transaction| {
            transaction.remove_attribute(inode, DEFERRED_FILE)?;
            let mut put = |key: Key<'_>, value: &[u8]| transaction.put_metadata(key, value);
            file.encode(false, |chunk| Key::Attribute { inode, kind: DEFERRED_FILE, chunk }, &mut put)
        })
    }

    fn create_with(
        &mut self,
        parent: u64,
        name: &[u8],
        mut record: InodeRecord,
        size: u64,
        describe: impl FnOnce(
            u64,
            &mut dyn FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
        ) -> Result<(), Errno>,
    ) -> Result<u64, Errno> {
        let kind = record.mode & S_IFMT;
        self.transaction(|transaction| {
            let mut directory = transaction_inode(transaction, parent)?.ok_or(Errno::ENOENT)?;
            if directory.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            let key = Key::Dirent { parent, name };
            if read_dirent(|bytes| transaction.lookup(key, bytes))?.is_some() {
                return Err(Errno::EEXIST);
            }
            let inode = transaction.allocate_inode()?;
            record.links = if kind == S_IFDIR { 2 } else { 1 };
            record.parent = if kind == S_IFDIR { parent } else { 0 };
            record.size = size;
            record.data_blocks = 0;
            if kind == S_IFDIR {
                directory.links = directory.links.checked_add(1).ok_or(Errno::EMLINK)?;
            }
            directory.size = directory.size.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            directory.modified = record.modified;
            directory.changed = record.changed;
            let parent_key = super::EncodedKey::new(Key::Inode(parent))?;
            let inode_key = super::EncodedKey::new(Key::Inode(inode))?;
            let dirent_key = super::EncodedKey::new(key)?;
            transaction.apply_edits(&[
                super::Edit::point(parent_key.bytes(), Some(&directory.encode()?)),
                super::Edit::new_point(inode_key.bytes(), &record.encode()?),
                super::Edit::new_point(dirent_key.bytes(), &inode.to_le_bytes()),
            ])?;
            describe(inode, &mut |key, value| transaction.put_metadata(key, value))?;
            Ok(inode)
        })
    }

    pub fn link(
        &mut self,
        inode: u64,
        parent: u64,
        name: &[u8],
        time: Timestamp,
    ) -> Result<(), Errno> {
        let changed = self.change_time(time);
        let links = self.transaction(|transaction| {
            let mut source = transaction_inode(transaction, inode)?.ok_or(Errno::ENOENT)?;
            if source.mode & S_IFMT == S_IFDIR {
                return Err(Errno::EPERM);
            }
            let mut directory = transaction_inode(transaction, parent)?.ok_or(Errno::ENOENT)?;
            if directory.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            let key = Key::Dirent { parent, name };
            if read_dirent(|bytes| transaction.lookup(key, bytes))?.is_some() {
                return Err(Errno::EEXIST);
            }
            source.links = source.links.checked_add(1).ok_or(Errno::EMLINK)?;
            source.changed = changed;
            directory.size = directory.size.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            directory.modified = time;
            directory.changed = changed;
            transaction.put_metadata(Key::Inode(inode), &source.encode()?)?;
            transaction.put_metadata(Key::Inode(parent), &directory.encode()?)?;
            transaction.put_metadata(key, &inode.to_le_bytes())?;
            Ok(source.links)
        })?;
        self.write_buffer.update_range_metadata(inode, Some(links), changed);
        Ok(())
    }

    /// Move a name without changing the source inode's identity. The VFS
    /// supplies the replacement policy and whether an overwritten inode is pinned.
    pub fn rename(
        &mut self,
        origin: (u64, &[u8]),
        target: (u64, &[u8]),
        replace: bool,
        target_pinned: bool,
        time: Timestamp,
    ) -> Result<(), Errno> {
        let image = self.image;
        let changed = self.change_time(time);
        let moved = self.transaction(|tx| {
            let (origin_parent, origin_name) = origin;
            let (target_parent, target_name) = target;
            let old_key = Key::Dirent {
                parent: origin_parent,
                name: origin_name,
            };
            let new_key = Key::Dirent {
                parent: target_parent,
                name: target_name,
            };
            let mut origin_directory = directory_inode(tx, origin_parent)?;
            let mut target_directory = if origin_parent == target_parent {
                origin_directory
            } else {
                directory_inode(tx, target_parent)?
            };
            let origin_inode =
                read_dirent(|bytes| tx.lookup(old_key, bytes))?.ok_or(Errno::ENOENT)?;
            let mut moving = transaction_inode(tx, origin_inode)?.ok_or(Errno::EIO)?;
            let is_directory = moving.mode & S_IFMT == S_IFDIR;
            let replaced = read_dirent(|bytes| tx.lookup(new_key, bytes))?;
            if let Some(replaced) = replaced {
                if !replace {
                    return Err(Errno::EEXIST);
                }
                if replaced == origin_inode {
                    return Ok(None);
                }
            }
            if is_directory {
                ensure_acyclic_move(tx, origin_inode, target_parent)?;
                moving.parent = target_parent;
                mark_moved(tx, image, origin_inode)?;
            }
            if let Some(replaced) = replaced {
                let mut victim = transaction_inode(tx, replaced)?.ok_or(Errno::EIO)?;
                let victim_is_dir = victim.mode & S_IFMT == S_IFDIR;
                match (is_directory, victim_is_dir) {
                    (true, false) => return Err(Errno::ENOTDIR),
                    (false, true) => return Err(Errno::EISDIR),
                    (true, true) if !tx.directory_is_empty(replaced)? => {
                        return Err(Errno::ENOTEMPTY);
                    }
                    _ => {}
                }
                victim.links = if victim_is_dir {
                    0
                } else {
                    victim.links.checked_sub(1).ok_or(Errno::EIO)?
                };
                victim.changed = changed;
                retire_link(tx, replaced, victim, target_pinned)?;
            }

            // Removing the old name and then inserting at the target gives
            // the same count deltas for both the same-parent and cross-parent cases.
            origin_directory.size = origin_directory.size.checked_sub(1).ok_or(Errno::EIO)?;
            if is_directory {
                origin_directory.links = origin_directory.links.checked_sub(1).ok_or(Errno::EIO)?;
            }
            if origin_parent == target_parent {
                target_directory = origin_directory;
            }
            if replaced.is_none() {
                target_directory.size = target_directory
                    .size
                    .checked_add(1)
                    .ok_or(Errno::EOVERFLOW)?;
                if is_directory {
                    target_directory.links =
                        target_directory.links.checked_add(1).ok_or(Errno::EMLINK)?;
                }
            }
            moving.changed = changed;
            origin_directory.changed = changed;
            origin_directory.modified = time;
            target_directory.changed = changed;
            target_directory.modified = time;
            tx.remove(old_key)?;
            tx.put_metadata(new_key, &origin_inode.to_le_bytes())?;
            tx.put_metadata(Key::Inode(origin_inode), &moving.encode()?)?;
            if origin_parent != target_parent {
                tx.put_metadata(Key::Inode(origin_parent), &origin_directory.encode()?)?;
            }
            tx.put_metadata(Key::Inode(target_parent), &target_directory.encode()?)?;
            Ok(Some(origin_inode))
        })?;
        // 2026-11-30: Names change independently of a regular inode's
        // pending payload. Carry ctime to the live range after the edit.
        if let Some(inode) = moved {
            self.write_buffer.update_range_metadata(inode, None, changed);
        }
        Ok(())
    }

    /// Remove a non-directory name. The VFS holds inode pins on behalf of
    /// open descriptions and shared mappings, and supplies their liveness.
    pub fn unlink_file(
        &mut self,
        parent: u64,
        name: &[u8],
        pinned: bool,
        time: Timestamp,
    ) -> Result<u64, Errno> {
        self.remove_name(parent, name, false, pinned, time)
    }

    pub(crate) fn remove_name(
        &mut self,
        parent: u64,
        name: &[u8],
        remove_directory: bool,
        pinned: bool,
        time: Timestamp,
    ) -> Result<u64, Errno> {
        self.remove_name_with_pin(parent, name, remove_directory, time, |_| pinned)
            .map(|(inode, _)| inode)
    }

    pub(crate) fn remove_name_with_pin(
        &mut self,
        parent: u64,
        name: &[u8],
        remove_directory: bool,
        time: Timestamp,
        is_pinned: impl FnOnce(u64) -> bool,
    ) -> Result<(u64, u32), Errno> {
        let changed = self.change_time(time);
        self.transaction(|transaction| {
            let mut directory = transaction_inode(transaction, parent)?.ok_or(Errno::ENOENT)?;
            if directory.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            let entry = Key::Dirent { parent, name };
            let inode =
                read_dirent(|bytes| transaction.lookup(entry, bytes))?.ok_or(Errno::ENOENT)?;
            let mut record = transaction_inode(transaction, inode)?.ok_or(Errno::EIO)?;
            if record.links == 0 {
                return Err(Errno::EIO);
            }
            if remove_directory {
                if record.mode & S_IFMT != S_IFDIR {
                    return Err(Errno::ENOTDIR);
                }
                if !transaction.directory_is_empty(inode)? {
                    return Err(Errno::ENOTEMPTY);
                }
                record.links = 0;
                directory.links = directory.links.checked_sub(1).ok_or(Errno::EIO)?;
            } else {
                if record.mode & S_IFMT == S_IFDIR {
                    return Err(Errno::EISDIR);
                }
                record.links = record.links.checked_sub(1).ok_or(Errno::EIO)?;
            }
            record.changed = changed;
            directory.size = directory.size.checked_sub(1).ok_or(Errno::EIO)?;
            directory.modified = time;
            directory.changed = changed;
            let parent_key = super::EncodedKey::new(Key::Inode(parent))?;
            let inode_key = super::EncodedKey::new(Key::Inode(inode))?;
            let dirent_key = super::EncodedKey::new(entry)?;
            let parent_bytes = directory.encode()?;
            let inode_bytes = record.encode()?;
            let pinned = is_pinned(inode);
            let final_link = record.links == 0 && !pinned;
            let mut changes = [
                super::Edit::point(parent_key.bytes(), Some(&parent_bytes)),
                super::Edit::point(inode_key.bytes(), (!final_link).then_some(&inode_bytes[..])),
                super::Edit::point(dirent_key.bytes(), None),
            ];
            changes.sort_unstable_by(|a, b| a.key.cmp(b.key));
            if final_link {
                transaction.retire_records(inode, &record, &changes)?;
            } else {
                transaction.apply_edits(&changes)?;
                if record.links == 0 { transaction.put_metadata(Key::Orphan(inode), &[1])?; }
            }
            Ok((inode, record.links))
        })
    }

    /// Retire a detached inode when the VFS releases its final pin.
    pub fn reclaim_unlinked(&mut self, inode: u64) -> Result<(), Errno> {
        let detached = self.write_buffer.detach_range(inode);
        let result = self.transaction(|tx| {
            let record = transaction_inode(tx, inode)?.ok_or(Errno::EIO)?;
            if record.links != 0 {
                return Err(Errno::EBUSY);
            }
            let mut marker = [0];
            if tx.lookup(Key::Orphan(inode), &mut marker)? != Some(1) || marker != [1] {
                return Err(Errno::EIO);
            }
            tx.reclaim_inode(inode, &record)?;
            tx.remove(Key::Orphan(inode))
        });
        if result.is_err() {
            self.write_buffer.restore_range(detached);
        }
        result
    }

    /// Called only on a fresh, exclusive writable mount. An interrupted
    /// cleanup leaves its marker and allocation in the same committed root.
    pub(crate) fn recover_orphans(&mut self) -> Result<(), Errno> {
        self.recover_orphans_matching(|_| true)
    }

    pub(crate) fn recover_orphans_matching(&mut self, mut matches: impl FnMut(u64) -> bool) -> Result<(), Errno> {
        while let Some(inode) = self.first_orphan_matching(&mut matches)? {
            self.reclaim_unlinked(inode).map_err(|error| {
                if error == Errno::EBUSY {
                    Errno::EIO
                } else {
                    error
                }
            })?;
        }
        Ok(())
    }

    pub(crate) fn first_orphan(&mut self) -> Result<Option<u64>, Errno> {
        self.first_orphan_matching(|_| true)
    }

    fn first_orphan_matching(&mut self, mut matches: impl FnMut(u64) -> bool) -> Result<Option<u64>, Errno> {
        let root = self.volume.live;
        let mut orphan = None;
        self.volume.tree().visit(
            root.root,
            root.level,
            None,
            super::Bounds {
                after: Some(&[ORPHAN_KIND]),
                end: Some(&[ORPHAN_KIND + 1]),
            },
            &mut |_, _, key, value| {
                match crate::filesystem_tree::decode_key(key)? {
                    Key::Orphan(inode) if value == [1] => {
                        if matches(inode) {
                            orphan = Some(inode);
                        }
                    }
                    _ => return Err(Errno::EIO),
                }
                Ok(orphan.is_none())
            },
        )?;
        Ok(orphan)
    }

    /// Descriptor teardown also runs on process exit and mapping release.
    /// Surface a failed asynchronous reclaim at sync and retry it on remount.
    pub(crate) fn release_orphan(&mut self, inode: u64) -> Result<(), Errno> {
        let result = self.reclaim_unlinked(inode);
        if let Err(error) = result {
            self.volume.publication_error.get_or_insert(error);
        }
        result
    }
}

/// New bytes for a part of a block that is in memory.
struct BlockChange {
    /// Where the block is.
    at: u64,
    /// Where the file ends in it. What follows, up to `within`, becomes zeros.
    end: usize,
    within: usize,
    input: core::ops::Range<usize>,
}

/// Prepare a file that ends inside a block to grow without writing to that
/// block. Everything written here has zeros after the end, but an image can
/// come from anyone, and nothing reads all its files when a computer starts.
/// Whatever its last block has there must not become part of the file.
fn clear_past_end<S: PositionedStorage>(
    transaction: &mut Transaction<'_, S>,
    inode: u64,
    size: u64,
) -> Result<(), Errno> {
    let (block, end) = (size / BLOCK_BYTES as u64, (size % BLOCK_BYTES as u64) as usize);
    let mut bytes = [0; BLOCK_BYTES];
    if end != 0
        && transaction.read_block(inode, block, &mut bytes)?
        && bytes[end..].iter().any(|byte| *byte != 0)
    {
        bytes[end..].fill(0);
        transaction.put_block(inode, block, &bytes)?;
    }
    Ok(())
}

fn retire_link(
    tx: &mut Transaction<'_, impl PositionedStorage>,
    inode: u64,
    record: InodeRecord,
    pinned: bool,
) -> Result<(), Errno> {
    if record.links == 0 {
        if !pinned {
            return tx.reclaim_inode(inode, &record);
        }
        tx.put_metadata(Key::Orphan(inode), &[1])?;
    }
    tx.put_metadata(Key::Inode(inode), &record.encode()?)
}

fn read_inode(
    lookup: impl FnOnce(&mut [u8]) -> Result<Option<usize>, Errno>,
) -> Result<Option<InodeRecord>, Errno> {
    let mut bytes = [0; INODE_BYTES];
    match lookup(&mut bytes) {
        Ok(None) => Ok(None),
        Ok(Some(INODE_BYTES)) => InodeRecord::decode(&bytes).map(Some),
        Ok(Some(_)) | Err(Errno::ERANGE) => Err(Errno::EIO),
        Err(error) => Err(error),
    }
}

fn reject_deferred(error: Errno, present: Result<Option<usize>, Errno>) -> Result<(), Errno> {
    match present {
        Ok(None) => Ok(()),
        Err(Errno::ERANGE) => Err(error),
        Ok(Some(_)) => Err(Errno::EIO),
        Err(error) => Err(error),
    }
}

fn transaction_inode(
    transaction: &mut Transaction<'_, impl PositionedStorage>,
    inode: u64,
) -> Result<Option<InodeRecord>, Errno> {
    if let Some(cache) = &mut transaction.tree.records
        && let Some(record) = cache.inode(inode)
    {
        return Ok(Some(*record));
    }
    read_inode(|bytes| transaction.lookup(Key::Inode(inode), bytes))
}

fn directory_inode(
    tx: &mut Transaction<'_, impl PositionedStorage>,
    inode: u64,
) -> Result<InodeRecord, Errno> {
    let record = transaction_inode(tx, inode)?.ok_or(Errno::ENOENT)?;
    if record.mode & S_IFMT != S_IFDIR {
        return Err(Errno::ENOTDIR);
    }
    Ok(record)
}

fn ensure_acyclic_move(
    tx: &mut Transaction<'_, impl PositionedStorage>,
    moving: u64,
    parent: u64,
) -> Result<(), Errno> {
    let (mut slow, mut fast) = (parent, parent);
    loop {
        if slow == moving {
            return Err(Errno::EINVAL);
        }
        if slow == ROOT_INODE {
            return Ok(());
        }
        slow = directory_inode(tx, slow)?.parent;
        if fast != ROOT_INODE {
            fast = directory_inode(tx, fast)?.parent;
        }
        if fast != ROOT_INODE {
            fast = directory_inode(tx, fast)?.parent;
        }
        if slow == fast && slow != ROOT_INODE {
            return Err(Errno::EIO);
        }
    }
}

fn read_dirent(
    lookup: impl FnOnce(&mut [u8]) -> Result<Option<usize>, Errno>,
) -> Result<Option<u64>, Errno> {
    let mut bytes = [0; 8];
    match lookup(&mut bytes) {
        Ok(None) => Ok(None),
        Ok(Some(8)) if bytes != [0; 8] => Ok(Some(u64::from_le_bytes(bytes))),
        Ok(Some(_)) | Err(Errno::ERANGE) => Err(Errno::EIO),
        Err(error) => Err(error),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod page_cost;

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(crate) fn stat_stamp(&self, route: u64, inode: u64) -> Option<crate::rootfs::StatStamp> {
        if self.volume.publication_error.is_some() || self.volume.handoff_pending { return None; }
        Some(self.volume.stat_generations.stamp(route, inode))
    }

    pub(crate) fn write_stat_lease_buckets(
        &self, inode: u64, expected: crate::rootfs::StatStamp, out: &mut [u8],
    ) -> Option<usize> {
        if self.stat_stamp(expected.route, inode) != Some(expected) { return None; }
        self.volume.stat_generations.write_buckets(inode, out)
    }
}

#[cfg(test)]
impl<S: PositionedStorage> KifsNamespace<S> {
}
