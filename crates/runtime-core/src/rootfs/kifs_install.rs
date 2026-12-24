//! Make a computer's disk of the loaded image. When both are KIFS v3 volumes,
//! the disk is the image with an identity of its own, and no file is rewritten.
//! An older image is converted once.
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

/// `volume` is empty, or holds the bytes of a KIFS v3 image already.
pub(super) fn install<V: PositionedStorage>(
    mut volume: V,
    journal: impl PositionedStorage,
    image: ImageGeometry,
    identity: [u8; 32],
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    let empty = volume.len()? == 0;
    let volume = match image.body {
        ImageBody::Volume(root) => {
            if empty {
                copy(&mut volume, image, byte_source)?;
            }
            adopt(volume, image, root, identity)?
        }
        ImageBody::Container { .. } if !empty => return Err(Errno::EEXIST),
        ImageBody::Container { .. } => {
            let capacity = loaded_image_capacity_bytes().ok_or(Errno::EIO)?;
            let capacity = capacity.div_ceil(BLOCK_BYTES as u64).max(DEFAULT_VOLUME_BLOCKS);
            stage_kifs_v3(volume, capacity, identity, byte_source)?.into_volume()
        }
    };
    // Last, because a computer needs both files: until now no mount succeeds.
    RedoJournal::create(journal, checkpoint_identity(&volume))?;
    Ok(())
}

fn copy(
    target: &mut impl PositionedStorage,
    image: ImageGeometry,
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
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

fn adopt<V: PositionedStorage>(
    mut volume: V,
    image: ImageGeometry,
    loaded: KifsVolumeRoot,
    identity: [u8; 32],
) -> Result<KifsVolume<V>, Errno> {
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
    Ok(volume)
}
