//! Make a computer's disk of the checked image. The disk is the image with an
//! identity of its own, and no file is rewritten.
use super::image_check::SETID;
use super::*;
use crate::IoBuffer;
use crate::image_reader::IMAGE_IDENTITY;
use crate::block_source::BlockSource;
use crate::kifs_v3::redo_journal::{RedoJournal, checkpoint_identity};
use crate::kifs_v3::{
    BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, INODE_BYTES, ImageNote, InodeRecord, Key, KifsVolume,
};
use crate::positioned_storage::PositionedStorage;

/// `volume` is empty, or holds the bytes of a KIFS v3 image already.
pub(super) fn install<V: PositionedStorage>(
    mut volume: V,
    journal: impl PositionedStorage,
    image: ImageGeometry,
    unproven_setid: &[u64],
    identity: [u8; 32],
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    if volume.len()? == 0 {
        copy(&mut volume, image, byte_source)?;
    }
    let volume = adopt(volume, image, unproven_setid, identity)?;
    // Last, because a computer needs both files: until now no mount succeeds.
    RedoJournal::create(journal, checkpoint_identity(&volume))?;
    Ok(())
}

fn copy(
    target: &mut impl PositionedStorage,
    image: ImageGeometry,
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    let source = HostImageSource::new(image.image_len, byte_source);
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
    unproven_setid: &[u64],
    identity: [u8; 32],
) -> Result<KifsVolume<V>, Errno> {
    if volume.len()? != image.image_len {
        return Err(Errno::EIO);
    }
    let mut volume = KifsVolume::open(volume, IMAGE_IDENTITY)?;
    // Every page has the checksum its parent gives, up to the root. Only the
    // checked image has this root, and a page that storage damaged fails the
    // read that needs it.
    if volume.root() != image.root {
        return Err(Errno::EIO);
    }
    let capacity = volume.usage().capacity_blocks.max(DEFAULT_VOLUME_BLOCKS);
    adopt_as(&mut volume, identity, capacity, unproven_setid, Some(image.note))?;
    Ok(volume)
}

/// Make the disk `identity` of a checked image. A computer's disk also gets a
/// `note` about the image.
pub(super) fn adopt_as<V: PositionedStorage>(
    volume: &mut KifsVolume<V>,
    identity: [u8; 32],
    capacity_blocks: u64,
    unproven_setid: &[u64],
    note: Option<ImageNote>,
) -> Result<(), Errno> {
    volume.adopt(identity, capacity_blocks, |transaction| {
        let mut bytes = [0; INODE_BYTES];
        for &number in unproven_setid {
            if transaction.lookup(Key::Inode(number), &mut bytes)? != Some(bytes.len()) {
                return Err(Errno::EIO);
            }
            let mut record = InodeRecord::decode(&bytes)?;
            record.mode &= !SETID;
            transaction.put_metadata(Key::Inode(number), &record.encode()?)?;
        }
        match note {
            Some(note) => note.put(transaction),
            None => Ok(()),
        }
    })
}
