//! Make a computer's disk of the loaded image. Both are KIFS v3 volumes, so
//! the disk is a copy of the image with an identity of its own, and no file is
//! rewritten.
use super::*;
use crate::IoBuffer;
use crate::image_reader::IMAGE_IDENTITY;
use crate::kandelo_image_fs::BlockSource;
use crate::kifs_v3::redo_journal::{RedoJournal, checkpoint_identity};
use crate::kifs_v3::{
    BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, InodeRecord, Key, KifsVolume, KifsVolumeRoot,
};
use crate::positioned_storage::PositionedStorage;

const SETID: u32 = 0o6000;

fn loaded_volume(image: ImageGeometry) -> Result<KifsVolumeRoot, Errno> {
    match image.body {
        ImageBody::Volume(root) => Ok(root),
        ImageBody::Container { .. } => Err(Errno::EOPNOTSUPP),
    }
}

pub(super) fn copy(
    mut target: impl PositionedStorage,
    image: ImageGeometry,
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    loaded_volume(image)?;
    if target.len()? != 0 {
        return Err(Errno::EEXIST);
    }
    let source = HostImageSource {
        byte_source: core::cell::RefCell::new(byte_source),
        len: image.image_len,
        pages: None,
        export_cache: None,
    };
    let mut buffer = IoBuffer::try_filled(16 * BLOCK_BYTES, 0)?;
    let mut offset = 0;
    while offset < image.image_len {
        let count = (image.image_len - offset).min(buffer.len() as u64) as usize;
        source.read_exact_at(offset, &mut buffer[..count])?;
        target.write_all_at(offset, &buffer[..count])?;
        offset += count as u64;
    }
    Ok(())
}

pub(super) fn install(
    mut volume: impl PositionedStorage,
    journal: impl PositionedStorage,
    image: ImageGeometry,
    identity: [u8; 32],
) -> Result<(), Errno> {
    let loaded = loaded_volume(image)?;
    if volume.len()? != image.image_len {
        return Err(Errno::EIO);
    }
    let mut volume = KifsVolume::open(volume, IMAGE_IDENTITY)?;
    if volume.root() != loaded {
        return Err(Errno::EIO);
    }
    let mut setid = IoBuffer::new();
    volume.visit_image(|key, value| {
        let Key::Inode(number) = key else {
            return Ok(());
        };
        let record = InodeRecord::decode(value.try_into().map_err(|_| Errno::EIO)?)?;
        if record.mode & SETID != 0 {
            setid.try_push((number, record))?;
        }
        Ok(())
    })?;
    // A load takes setuid from a file whose bytes the image cannot prove. The
    // disk's own mount trusts its records, so they have to say the same.
    ROOTFS.with(|state| {
        for inode in state.inodes.iter().flatten() {
            if let Ok(at) = setid.binary_search_by_key(&inode.ino, |(number, _)| *number) {
                setid[at].1.mode &= !SETID | inode.mode;
            }
        }
    });
    let capacity = volume.usage().capacity_blocks.max(DEFAULT_VOLUME_BLOCKS);
    volume.adopt(identity, capacity, |transaction| {
        for (number, record) in setid.iter() {
            transaction.put_metadata(Key::Inode(*number), &record.encode()?)?;
        }
        Ok(())
    })?;
    // Last, because a computer needs both files: until now no mount succeeds.
    RedoJournal::create(journal, checkpoint_identity(&volume))?;
    Ok(())
}
