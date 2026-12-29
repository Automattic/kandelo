//! Which files a computer has changed since it was made of its image.
//!
//! The change time of a file tells, because nothing but a change sets it. A
//! new disk notes the latest change time in its image, and gives no earlier one
//! afterwards ([`KifsNamespace::change_time`]). So a file that changed no later
//! than the note is as the image had it.
//!
//! A directory that moves takes along files that do not change. It gets a
//! mark, and everything in it counts as changed: the image had nothing there.
use super::namespace::{InodeRecord, KifsNamespace, ROOT_INODE, Timestamp};
use super::{Key, Transaction};
use crate::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{S_IFDIR, S_IFMT};

/// Attributes of a computer's disk. An image has neither.
const MOVED_DIRECTORY: u32 = 4;
const IMAGE_NOTE: u32 = 5;

/// No image from before the note has a later change time, except one that a
/// person exported. Disks without a note depend on it, so it never changes.
const LAST_CHANGE_WITHOUT_NOTE: Timestamp = Timestamp { seconds: 1_772_944_691, nanoseconds: 0 };

/// What a computer remembers of the image that it was made of.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ImageNote {
    /// The latest change time in it.
    pub last_change: Timestamp,
    /// The computer's own files have this number or a higher one.
    pub first_own_inode: u64,
}

impl ImageNote {
    /// Every file is the computer's own.
    pub const NO_IMAGE: Self = Self {
        last_change: Timestamp { seconds: i64::MIN, nanoseconds: 0 },
        first_own_inode: 0,
    };
    const BYTES: usize = 20;

    fn encode(self) -> [u8; Self::BYTES] {
        let mut bytes = [0; Self::BYTES];
        bytes[..8].copy_from_slice(&self.last_change.seconds.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.last_change.nanoseconds.to_le_bytes());
        bytes[12..].copy_from_slice(&self.first_own_inode.to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8; Self::BYTES]) -> Result<Self, Errno> {
        let last_change = Timestamp {
            seconds: i64::from_le_bytes(bytes[..8].try_into().unwrap()),
            nanoseconds: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        };
        if last_change.nanoseconds >= 1_000_000_000 {
            return Err(Errno::EIO);
        }
        Ok(Self { last_change, first_own_inode: u64::from_le_bytes(bytes[12..].try_into().unwrap()) })
    }

    /// Write it on a new disk.
    pub fn put(self, transaction: &mut Transaction<'_, impl PositionedStorage>) -> Result<(), Errno> {
        transaction.put_metadata(NOTE, &self.encode())
    }
}

const NOTE: Key<'static> = Key::Attribute { inode: ROOT_INODE, kind: IMAGE_NOTE, chunk: 0 };

fn mark(inode: u64) -> Key<'static> {
    Key::Attribute { inode, kind: MOVED_DIRECTORY, chunk: 0 }
}

/// Whether a record is about this computer and its image, so that a copy that
/// is an image itself must not have it.
pub(super) fn belongs_to_computer(key: Key<'_>) -> bool {
    matches!(key, Key::Attribute { kind: MOVED_DIRECTORY | IMAGE_NOTE, .. })
}

/// Remember that `directory` moves.
pub(super) fn mark_moved(
    transaction: &mut Transaction<'_, impl PositionedStorage>,
    note: Option<ImageNote>,
    directory: u64,
) -> Result<(), Errno> {
    if note.is_none_or(|note| directory < note.first_own_inode) {
        transaction.put_metadata(mark(directory), &[1])?;
    }
    Ok(())
}

impl<S: PositionedStorage> KifsNamespace<S> {
    pub(super) fn read_image_note(&mut self) -> Result<(), Errno> {
        let mut bytes = [0; ImageNote::BYTES];
        self.image = match self.volume.lookup(NOTE, &mut bytes)? {
            None => None,
            Some(ImageNote::BYTES) => Some(ImageNote::decode(&bytes)?),
            Some(_) => return Err(Errno::EIO),
        };
        Ok(())
    }

    /// For a disk that no program writes to, which has no note of its own.
    pub(crate) fn set_image_note(&mut self, note: ImageNote) {
        self.image = Some(note);
    }

    /// The change time of a change at `time`. The host's clock can be wrong, and
    /// a change must not look as if the image had it.
    pub(crate) fn change_time(&self, time: Timestamp) -> Timestamp {
        let image = self.last_change_of_image();
        if time > image {
            time
        } else if image.nanoseconds == 999_999_999 {
            Timestamp { seconds: image.seconds.saturating_add(1), nanoseconds: 0 }
        } else {
            Timestamp { nanoseconds: image.nanoseconds + 1, ..image }
        }
    }

    /// The latest change time that a file of the image can have.
    fn last_change_of_image(&self) -> Timestamp {
        self.image.map_or(LAST_CHANGE_WITHOUT_NOTE, |note| note.last_change)
    }

    /// Up to which change time an entry of `directory` is as the image had it.
    /// `None` when the image had nothing there. `created` is when the computer
    /// was made, for one whose disk has no note and whose image is not ours.
    pub(crate) fn unchanged_until(
        &mut self,
        directory: u64,
        created: Option<Timestamp>,
    ) -> Result<Option<Timestamp>, Errno> {
        let until = match (self.image, created) {
            (None, Some(created)) => created,
            _ => self.last_change_of_image(),
        };
        let mut number = directory;
        while number != ROOT_INODE {
            let record = self.inode(number)?.ok_or(Errno::ENOENT)?;
            if record.mode & S_IFMT != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            if self.has_moved(number, &record, until)? {
                return Ok(None);
            }
            number = record.parent;
        }
        Ok(Some(until))
    }

    fn has_moved(&mut self, directory: u64, record: &InodeRecord, until: Timestamp) -> Result<bool, Errno> {
        match self.image {
            Some(note) if directory >= note.first_own_inode => return Ok(false),
            Some(_) => {}
            // It may have moved before there were marks. Then it changed and
            // its entries did not, as with a new owner or mode.
            None if record.changed > until && record.modified <= until => return Ok(true),
            None => {}
        }
        Ok(self.volume.lookup(mark(directory), &mut [0])?.is_some())
    }
}
