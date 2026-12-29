//! Write a running computer's disk as an image. The files are copied as they
//! are. What belongs to this computer is not: its identity, what it remembers of
//! its own image, and files that are deleted but still open. An image that starts
//! anywhere also gets addresses that work anywhere, and a size of its own.
use super::namespace::deferred::{AssembledDescriptor, visit_stream};
use super::image_note::belongs_to_computer;
use super::{
    DEFERRED_FILE, EncodedKey, IMAGE_METADATA, InodeRecord, Key, KifsNamespace, KifsVolume, ROOT_INODE,
    Timestamp, Usage, record_bytes,
};
use crate::IoBuffer;
use crate::positioned_storage::PositionedStorage;
use crate::rootfs::{ExportLazyUrlResolver, UsedArchives};
use wasm_posix_shared::Errno;

/// How an image differs from the disk it is copied from.
#[derive(Default)]
pub(crate) struct Copy<'a> {
    /// The size it declares. Without one, that of the disk.
    pub capacity_blocks: Option<u64>,
    /// One instant for every inode, so equal builds give equal images.
    pub time: Option<Timestamp>,
    pub portable: Option<Portable<'a>>,
}

/// What an image needs to start on another deployment.
pub(crate) struct Portable<'a> {
    pub free_blocks: u64,
    pub resolve: &'a ExportLazyUrlResolver,
    /// Replaces the description of the image that this computer started from.
    pub metadata: &'a [u8],
}

/// How the records of an image differ from those of the disk it is copied from.
pub(super) struct ImageEdits<'a> {
    pub capacity_blocks: u64,
    pub orphans: &'a [u64],
    pub time: Option<Timestamp>,
    archives: UsedArchives,
    portable: Option<Portable<'a>>,
    metadata_written: bool,
    stream: Option<Stream>,
}

/// A descriptor whose records have not all been read.
struct Stream {
    /// The archive, or the inode of the file.
    owner: Result<u32, u64>,
    bytes: IoBuffer<u8>,
}

/// Whether a record describes a file that is deleted but still open.
pub(super) fn belongs_to_orphan(orphans: &[u64], key: Key<'_>) -> bool {
    match key {
        Key::Orphan(_) => true,
        Key::Inode(inode)
        | Key::Dirent { parent: inode, .. }
        | Key::Block { inode, .. }
        | Key::Attribute { inode, .. } => orphans.binary_search(&inode).is_ok(),
        Key::Archive { .. } => false,
    }
}

impl ImageEdits<'_> {
    /// Take an inode's record.
    pub fn inode(&self, record: &mut InodeRecord) {
        if let Some(time) = self.time {
            (record.accessed, record.modified, record.changed) = (time, time, time);
        }
    }

    /// Take the records that are neither inodes nor blocks, in key order.
    pub fn record<'k>(
        &mut self,
        key: Key<'k>,
        value: &[u8],
        push: &mut impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if belongs_to_computer(key) {
            return Ok(());
        }
        let owner = match key {
            Key::Attribute { inode: ROOT_INODE, kind: IMAGE_METADATA, .. }
                if self.portable.is_some() => return Ok(()),
            Key::Attribute { inode, kind: DEFERRED_FILE, .. } => Some(Err(inode)),
            Key::Archive { id, .. } => Some(Ok(id)),
            _ => None,
        };
        if self.stream.as_ref().map(|stream| stream.owner) != owner {
            self.flush(push)?;
        }
        if matches!(key, Key::Attribute { .. } | Key::Archive { .. }) {
            self.push_metadata(push)?;
        }
        let Some(owner) = owner else {
            return push(key, value);
        };
        let stream = self.stream.get_or_insert_with(|| Stream { owner, bytes: IoBuffer::new() });
        stream.bytes.try_reserve(value.len())?;
        stream.bytes.extend_from_slice(value);
        Ok(())
    }

    pub fn finish(
        &mut self,
        push: &mut impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        self.flush(push)?;
        self.push_metadata(push)
    }

    /// The image's own description sorts before every other attribute.
    fn push_metadata(
        &mut self,
        push: &mut impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        match &self.portable {
            Some(portable) if !self.metadata_written => {
                self.metadata_written = true;
                visit_stream(push, metadata_key, &[portable.metadata])
            }
            _ => Ok(()),
        }
    }

    fn flush(
        &mut self,
        push: &mut impl FnMut(Key<'_>, &[u8]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let Some(Stream { owner, bytes }) = self.stream.take() else {
            return Ok(());
        };
        let mut found = AssembledDescriptor::decode(&bytes, owner.is_ok())?;
        let resolved;
        if let Some(portable) = &self.portable
            && (owner.is_ok() || found.reference == 0)
        {
            resolved = (portable.resolve)(found.uri)?;
            found.uri = &resolved;
        }
        match owner {
            Ok(id) if !self.archives.contains(id, found.payload)? => Ok(()),
            Ok(id) => found.encode(true, |chunk| Key::Archive { id, chunk }, push),
            Err(inode) => {
                let key = |chunk| Key::Attribute { inode, kind: DEFERRED_FILE, chunk };
                found.encode(false, key, push)
            }
        }
    }
}

pub(crate) fn metadata_key(chunk: u32) -> Key<'static> {
    Key::Attribute { inode: ROOT_INODE, kind: IMAGE_METADATA, chunk }
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(crate) fn copy_as_image<T: PositionedStorage>(
        &mut self,
        target: T,
        identity: [u8; 32],
        copy: Copy<'_>,
    ) -> Result<KifsVolume<T>, Errno> {
        if self.volume.journal_tail_start.is_none() {
            self.volume.publish_pending()?;
        }
        let mut orphans = IoBuffer::new();
        self.volume.visit_range(&[6], &[7], |key, _| match key {
            Key::Orphan(inode) => orphans.try_push(inode).map(|()| true),
            _ => Err(Errno::EIO),
        })?;
        let archives = self.used_archives(&orphans)?;
        let usage = self.usage();
        let Copy { capacity_blocks, time, portable } = copy;
        let mut edits = ImageEdits {
            capacity_blocks: match &portable {
                Some(portable) => usage.allocated_blocks() + portable.free_blocks,
                None => capacity_blocks.unwrap_or(usage.capacity_blocks),
            },
            orphans: &orphans,
            time,
            archives,
            portable,
            metadata_written: false,
            stream: None,
        };
        self.volume.build_checkpoint(target, identity, Some(&self.write_buffer), Some(&mut edits))
    }

    fn used_archives(&mut self, orphans: &[u64]) -> Result<UsedArchives, Errno> {
        let mut archives = UsedArchives::default();
        self.volume.visit_range(&[4], &[5], |key, value| {
            if let Key::Attribute { inode, kind: DEFERRED_FILE, chunk: 0 } = key
                && orphans.binary_search(&inode).is_err()
            {
                let archive = value.first_chunk().ok_or(Errno::EIO)?;
                archives.name(u32::from_le_bytes(*archive))?;
            }
            Ok(true)
        })?;
        archives.record_cohorts(|id| self.archive_payload(id))?;
        Ok(archives)
    }

    /// The space that [`Self::copy_as_image`] takes, when no file is deleted
    /// but still open. The copy leaves out archives that no file is in.
    pub(crate) fn image_usage(&mut self) -> Result<Usage, Errno> {
        let used = self.used_archives(&[])?;
        let mut unused = IoBuffer::new();
        self.volume.visit_range(&[5], &[6], |key, _| match key {
            Key::Archive { id, chunk: 0 } => unused.try_push(id).map(|()| true),
            _ => Ok(true),
        })?;
        let mut kept = IoBuffer::new();
        for &id in unused.iter() {
            if used.contains(id, &self.archive_payload(id)?)? {
                kept.try_push(id)?;
            }
        }
        let mut usage = self.usage();
        self.volume.visit_range(&[5], &[6], |key, value| {
            if let Key::Archive { id, .. } = key && kept.binary_search(&id).is_err() {
                let size = record_bytes(EncodedKey::new(key)?.bytes(), value.len());
                usage.metadata_bytes = usage.metadata_bytes.checked_sub(size).ok_or(Errno::EIO)?;
            }
            Ok(true)
        })?;
        Ok(usage)
    }

    /// Say what the image is and which archives its files are in, in place of
    /// what the disk says.
    pub(crate) fn describe_image<'a>(
        &mut self,
        metadata: Option<&[u8]>,
        archives: impl Iterator<Item = (u32, AssembledDescriptor<'a>)>,
    ) -> Result<(), Errno> {
        self.volume.transaction(|transaction| {
            transaction.remove_attribute(ROOT_INODE, IMAGE_METADATA)?;
            transaction.remove_archives()?;
            if let Some(metadata) = metadata {
                let mut put = |key: Key<'_>, value: &[u8]| transaction.put_metadata(key, value);
                visit_stream(&mut put, metadata_key, &[metadata])?;
            }
            for (id, archive) in archives {
                let mut put = |key: Key<'_>, value: &[u8]| transaction.put_metadata(key, value);
                archive.encode(true, |chunk| Key::Archive { id, chunk }, &mut put)?;
            }
            Ok(())
        })
    }
}
