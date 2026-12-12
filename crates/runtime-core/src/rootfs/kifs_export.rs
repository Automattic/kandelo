//! Serialize the published positioned namespace into the ordinary VFSI boot format.
use super::*;
use crate::IoBuffer;
use crate::kandelo_image_write::{Content, KandeloImageConfig, KandeloImageWriter};
use crate::kifs_v3::{BLOCK_BYTES, InodeRecord, KifsNamespace, ROOT_INODE, Timestamp};
use crate::positioned_storage::PositionedStorage;

struct PendingEntry {
    inode: u64,
    parent: u32,
    name: OwnedMetadata,
}

pub(super) fn build(
    namespace: &mut KifsNamespace<impl PositionedStorage>,
    resolve: &ExportLazyUrlResolver,
) -> Result<ExportPlan, Errno> {
    let usage = namespace.usage();
    let inode_capacity = u32::try_from(namespace.export_inode_count()? + RESERVED_IMAGE_INODES + 1024)
        .map_err(|_| Errno::EFBIG)?;
    // Size the export for its contents and working space. The mounted
    // volume's logical quota does not determine an independent image's size.
    let mut max_blocks = u32::try_from(usage.allocated_blocks() + PORTABLE_IMAGE_HEADROOM_BLOCKS)
        .map_err(|_| Errno::EFBIG)?;
    let data_start = planned_data_start_with_inodes(max_blocks, inode_capacity);
    max_blocks = max_blocks.checked_add(data_start).ok_or(Errno::EFBIG)?;
    let capacity = u64::from(max_blocks) * BLOCK_BYTES as u64;
    let mut writer = KandeloImageWriter::mkfs_with_inode_capacity(KandeloImageConfig {
        size_bytes: 64 * BLOCK_BYTES as u64,
        max_size_bytes: Some(capacity),
        growable_to_bytes: capacity,
        now_ms: wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS,
    }, Some(inode_capacity))?;
    writer.declare_deferred_section()?;

    let mut entries = IoBuffer::new();
    let mut contents = IoBuffer::new();
    let mut emitted = crate::prepared_map::PreparedMap::default();
    let mut archives = crate::prepared_map::PreparedMap::default();
    let mut archive_cohorts = ExportArchiveCohorts::default();
    let mut directories = IoBuffer::new();
    let root = writer.root();
    insert_export_identity(&mut emitted, ROOT_INODE, root)?;
    push_children(namespace, ROOT_INODE, root, &mut entries)?;
    directories.try_push((root, ROOT_INODE))?;
    while let Some(PendingEntry { inode, parent, name }) = entries.pop() {
        if let Some(&target) = emitted.get(&inode) {
            writer.link(parent, &name, target)?;
            continue;
        }
        let record = namespace.inode(inode)?.filter(|record| record.links != 0).ok_or(Errno::EIO)?;
        let mode = record.mode;
        let target = match mode & S_IFMT {
            S_IFDIR => {
                let target = writer.mkdir(parent, &name, mode)?;
                push_children(namespace, inode, target, &mut entries)?;
                directories.try_push((target, inode))?;
                target
            }
            S_IFLNK => {
                let size = usize::try_from(record.size).map_err(|_| Errno::EFBIG)?;
                if size > wasm_posix_shared::platform_limits::PATH_MAX_BYTES as usize {
                    return Err(Errno::ENAMETOOLONG);
                }
                let mut target = IoBuffer::try_filled(size, 0)?;
                if namespace.read_link(inode, &mut target)? != size { return Err(Errno::EIO); }
                writer.symlink(parent, &name, &target)?
            }
            S_IFREG => {
                if let Some((file, payload)) = namespace.export_deferred_file(inode, true)? {
                    let archive_id = u32::try_from(file.reference).map_err(|_| Errno::EIO)?;
                    let url;
                    let (path, address): (&[u8], &[u8]) = if archive_id == 0 {
                        url = resolve(&file.address)?;
                        (b"", &url)
                    } else {
                        if !archives.contains_key(&archive_id) {
                            let (archive, payload) = namespace.export_archive(archive_id, true)?;
                            let url = resolve(&archive.address)?;
                            archive_cohorts.record(&payload)?;
                            writer.declare_lazy_archive(archive_id, archive.reference, &url, &archive.digest, &payload)?;
                            insert_export_identity(&mut archives, archive_id, 0)?;
                        }
                        (&file.address, b"")
                    };
                    writer.create_deferred_file(parent, &name, mode, record.size, archive_id,
                        path, address, &file.digest, &payload)?
                } else {
                    let id = contents.len() as u64;
                    contents.try_push(ImageContent::Positioned(inode))?;
                    if record.data_blocks == record.size.div_ceil(BLOCK_BYTES as u64) {
                        writer.create_file(parent, &name, mode, Content::Deferred { id, len: record.size })?
                    } else {
                        writer.create_sparse_file_from(parent, &name, mode, id, record.size, |visit| {
                            namespace.export_file_allocations(inode, |block| {
                                visit(u32::try_from(block).map_err(|_| Errno::EFBIG)?)
                            })
                        })?
                    }
                }
            }
            kind => writer.mknod_special(parent, &name, mode, kind)?,
        };
        insert_export_identity(&mut emitted, inode, target)?;
        if mode & S_IFMT != S_IFDIR { apply_metadata(&mut writer, target, record)?; }
    }
    for (target, inode) in directories.iter().copied() {
        apply_metadata(&mut writer, target, namespace.inode(inode)?.ok_or(Errno::EIO)?)?;
    }
    if !archive_cohorts.0.is_empty() {
        for id in namespace.export_archive_ids()?.iter().copied() {
            if archives.contains_key(&id) { continue; }
            let (archive, payload) = namespace.export_archive(id, true)?;
            if archive_cohorts.contains(&payload)? {
                let url = resolve(&archive.address)?;
                writer.declare_lazy_archive(id, archive.reference, &url, &archive.digest, &payload)?;
            }
        }
    }
    Ok(ExportPlan {
        image: writer.finish()?,
        contents,
        portable_metadata: None,
        image_read_cache: core::cell::RefCell::new(None),
    })
}

fn push_children(
    namespace: &mut KifsNamespace<impl PositionedStorage>,
    inode: u64,
    parent: u32,
    entries: &mut IoBuffer<PendingEntry>,
) -> Result<(), Errno> {
    let start = entries.len();
    namespace.export_directory(inode, |name, inode| {
        entries.try_push(PendingEntry { inode, parent, name: own_export_metadata(name)? })
    })?;
    entries[start..].reverse();
    Ok(())
}

fn apply_metadata(
    writer: &mut KandeloImageWriter, target: u32, record: InodeRecord,
) -> Result<(), Errno> {
    writer.set_owner(target, record.uid, record.gid)?;
    if record.mode & S_IFMT != S_IFLNK { writer.set_mode(target, record.mode)?; }
    let ms = |time: Timestamp| super::image_timestamp_ms((time.seconds, time.nanoseconds));
    writer.set_times(target, ms(record.accessed)?, ms(record.modified)?, ms(record.changed)?)
}
