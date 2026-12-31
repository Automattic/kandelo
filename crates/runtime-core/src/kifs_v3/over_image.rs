//! A disk that begins as an image and leaves the image as it is.
//!
//! A volume only ever adds to its end, and the superblocks at its start say
//! where its tree is. So the image can stay where it is, unchanged and not
//! copied: a second file has the superblocks and what the volume adds.
use super::{Errno, PositionedStorage, STORAGE_START};
use crate::positioned_storage::LookAtPage;
use alloc::boxed::Box;

pub(crate) struct OverImage {
    image: Box<dyn PositionedStorage + Send>,
    image_len: u64,
    /// The superblocks, and then what follows the image.
    added: Box<dyn PositionedStorage + Send>,
}

enum Place {
    Image(u64),
    Added(u64),
}

impl OverImage {
    /// `added` is empty.
    pub(crate) fn new(
        mut image: Box<dyn PositionedStorage + Send>,
        mut added: Box<dyn PositionedStorage + Send>,
    ) -> Result<Self, Errno> {
        let image_len = image.len()?;
        if added.len()? != 0 {
            return Err(Errno::EEXIST);
        }
        let mut superblocks = [0; STORAGE_START as usize];
        image.read_exact_at(0, &mut superblocks)?;
        added.write_all_at(0, &superblocks)?;
        Ok(Self { image, image_len, added })
    }

    /// Where the byte at `offset` is, and how many follow it there.
    fn place(&self, offset: u64) -> (Place, u64) {
        if offset < STORAGE_START {
            (Place::Added(offset), STORAGE_START - offset)
        } else if offset < self.image_len {
            (Place::Image(offset), self.image_len - offset)
        } else {
            (Place::Added(offset - self.image_len + STORAGE_START), u64::MAX)
        }
    }
}

impl PositionedStorage for OverImage {
    fn len(&mut self) -> Result<u64, Errno> {
        let added = self.added.len()?.checked_sub(STORAGE_START).ok_or(Errno::EIO)?;
        self.image_len.checked_add(added).ok_or(Errno::EOVERFLOW)
    }

    fn read_exact_at(&mut self, mut offset: u64, mut bytes: &mut [u8]) -> Result<(), Errno> {
        while !bytes.is_empty() {
            let (place, room) = self.place(offset);
            let count = room.min(bytes.len() as u64) as usize;
            let (part, rest) = bytes.split_at_mut(count);
            match place {
                Place::Image(at) => self.image.read_exact_at(at, part)?,
                Place::Added(at) => self.added.read_exact_at(at, part)?,
            }
            offset = offset.checked_add(count as u64).ok_or(Errno::EOVERFLOW)?;
            bytes = rest;
        }
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        match self.place(offset) {
            (Place::Added(at), room) if bytes.len() as u64 <= room => {
                self.added.write_all_at(at, bytes)
            }
            // A volume never changes what it wrote.
            _ => Err(Errno::EIO),
        }
    }

    fn look_at_page(&mut self, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        match self.place(offset).0 {
            Place::Image(at) => self.image.look_at_page(at, check, look),
            Place::Added(at) => self.added.look_at_page(at, check, look),
        }
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.added.flush()
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        let added = length.checked_sub(self.image_len).ok_or(Errno::EIO)?;
        self.added.truncate(added + STORAGE_START)
    }
}
