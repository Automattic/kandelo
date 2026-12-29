//! The names and inodes that a live mount looked up last.
//!
//! The cache has what the newest edit says, also when that edit is not in the
//! tree yet: every edit of a name or an inode replaces what is here. So a hit
//! needs no look at the pending edits. Only the kernel lock's holder gets here,
//! whichever Worker it runs in.
use alloc::boxed::Box;
use alloc::collections::TryReserveError;
use alloc::vec::Vec;
use crate::filesystem_tree::{compare, hash};
use super::namespace::InodeRecord;
use wasm_posix_shared::Errno;

const WAYS: usize = 4;
const FIRST_ENTRIES: usize = 256;
const PIECE_ENTRIES: usize = 128;
/// Names, and as many inodes. Together they take 6 MB. Walking 9,000 files with
/// a table for 4,096 took a fifth longer.
const MAX_ENTRIES: usize = 32 * 1024;
/// Longer names are looked up in the tree each time.
const NAME_BYTES: usize = 47;

type Piece<E> = Box<[Option<(E, bool)>]>;

trait Entry: Copy {
    fn hash(&self) -> u64;
}

/// Entries by hash, [`WAYS`] places for each. It grows while programs use more
/// entries than it has, up to its share of the kernel's memory.
struct Table<E> {
    /// In pieces that fit between other things in memory. Not charged to the
    /// I/O budget: a refusal there is `ENOMEM` for a program, and what is kept
    /// only for speed must not cause one.
    pieces: Vec<Piece<E>>,
    /// Entries that others pushed out since the table grew last.
    pushed_out: usize,
}

impl<E: Entry> Table<E> {
    const fn new() -> Self {
        Self { pieces: Vec::new(), pushed_out: 0 }
    }

    fn len(&self) -> usize {
        self.pieces.len() * PIECE_ENTRIES
    }

    #[inline(always)]
    fn set(&mut self, hash: u64) -> &mut [Option<(E, bool)>] {
        if self.pieces.is_empty() {
            return &mut [];
        }
        let sets = self.len() / WAYS;
        let first = (hash as usize & (sets - 1)) * WAYS;
        &mut self.pieces[first / PIECE_ENTRIES][first % PIECE_ENTRIES..][..WAYS]
    }

    #[inline(always)]
    fn find(&mut self, hash: u64, same: impl Fn(&E) -> bool) -> Option<&mut E> {
        let (entry, recent) = self.set(hash).iter_mut().flatten().find(|(entry, _)| same(entry))?;
        // Another thread can be on another core, which has to give up its copy
        // of what is written here.
        if !*recent {
            *recent = true;
        }
        Some(entry)
    }

    fn forget(&mut self, hash: u64, same: impl Fn(&E) -> bool) {
        if let Some(place) = self.set(hash).iter_mut().find(|place| place.as_ref().is_some_and(|(entry, _)| same(entry))) {
            *place = None;
        }
    }

    /// Add an entry that is not here.
    fn add(&mut self, entry: E, most_entries: usize) {
        if self.pieces.is_empty() || self.pushed_out > self.len() / 2 {
            self.grow(most_entries.min(most::<E>(super::record_cache_budget() / 2)));
        }
        self.pushed_out += usize::from(self.place(entry));
    }

    /// Whether it pushed another entry out.
    #[optimize(speed)]
    fn place(&mut self, entry: E) -> bool {
        let set = self.set(entry.hash());
        if let Some(place) = set.iter_mut().find(|place| place.is_none()) {
            *place = Some((entry, true));
            return false;
        }
        // The first one not used since the set was full last.
        let old = set.iter().position(|place| place.as_ref().is_some_and(|(_, recent)| !recent));
        if old.is_none() {
            for (_, recent) in set.iter_mut().flatten() {
                *recent = false;
            }
        }
        let start = (entry.hash() >> 32) as usize & (WAYS - 1);
        if let Some(place) = set.get_mut(old.unwrap_or(start)) {
            *place = Some((entry, true));
        }
        true
    }

    fn grow(&mut self, max_entries: usize) {
        self.pushed_out = 0;
        let entries = (2 * self.len()).max(FIRST_ENTRIES);
        if entries > max_entries {
            return;
        }
        // The old table goes first, so that there are never two. What it had is
        // in the tree. Without memory for a new one, it starts small again.
        self.pieces = Vec::new();
        self.pieces = (|| {
            let mut pieces = Vec::new();
            pieces.try_reserve_exact(entries / PIECE_ENTRIES)?;
            for _ in 0..entries / PIECE_ENTRIES {
                let mut piece = Vec::new();
                piece.try_reserve_exact(PIECE_ENTRIES)?;
                piece.resize(PIECE_ENTRIES, None);
                pieces.push(piece.into_boxed_slice());
            }
            Ok::<_, TryReserveError>(pieces)
        })()
        .unwrap_or_default();
    }
}

#[derive(Clone, Copy)]
struct Name {
    parent: u64,
    /// 0 when there is no such name.
    inode: u64,
    length: u8,
    bytes: [u8; NAME_BYTES],
}

impl Name {
    #[inline(always)]
    fn hash_of(parent: u64, name: &[u8]) -> u64 {
        hash(name) ^ hash_number(parent).rotate_left(17)
    }

    #[inline(always)]
    fn is(&self, parent: u64, name: &[u8]) -> bool {
        self.parent == parent
            && usize::from(self.length) == name.len()
            && compare(&self.bytes[..name.len()], name).is_eq()
    }
}

impl Entry for Name {
    fn hash(&self) -> u64 {
        Self::hash_of(self.parent, &self.bytes[..usize::from(self.length)])
    }
}

#[inline(always)]
fn hash_number(number: u64) -> u64 {
    let hash = number.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash ^ hash >> 32
}

/// An inode, decoded and checked once.
#[derive(Clone, Copy)]
struct Record {
    inode: u64,
    record: InodeRecord,
}

impl Entry for Record {
    fn hash(&self) -> u64 {
        hash_number(self.inode)
    }
}

enum Key<'a> {
    Name(u64, &'a [u8]),
    Inode(u64),
}

/// `None` for a key that the cache does not keep.
fn decode(key: &[u8]) -> Option<Key<'_>> {
    let (kind, rest) = key.split_first()?;
    let (number, rest) = rest.split_first_chunk()?;
    let number = u64::from_be_bytes(*number);
    match kind {
        1 => Some(Key::Inode(number)),
        2 if rest.len() <= NAME_BYTES => Some(Key::Name(number, rest)),
        _ => None,
    }
}

pub(super) struct RecordCache {
    names: Table<Name>,
    inodes: Table<Record>,
    most_entries: usize,
    /// It has an edit that is not done.
    uncertain: bool,
}

impl RecordCache {
    pub(super) fn new() -> Self {
        Self::with_most_entries(MAX_ENTRIES)
    }

    /// To read each page about once: 700 KiB.
    pub(super) fn small() -> Self {
        Self::with_most_entries(4 * 1024)
    }

    /// For a computer that keeps its changes in memory. It has a place for each
    /// of the `files` in its image, so that whoever walks through all of them
    /// again finds them here. That is half of what a list of them would take.
    pub(super) fn for_image(files: u64) -> Self {
        let files = usize::try_from(files).unwrap_or(MAX_ENTRIES).clamp(4 * 1024, MAX_ENTRIES);
        Self::with_most_entries(files.next_power_of_two())
    }

    fn with_most_entries(most_entries: usize) -> Self {
        Self { names: Table::new(), inodes: Table::new(), most_entries, uncertain: false }
    }

    pub(super) fn clear(&mut self) {
        *self = Self::with_most_entries(self.most_entries);
    }

    #[cfg(test)]
    pub(super) fn names(&self) -> usize {
        self.names.len()
    }

    /// The inode at `name`, or 0 when there is no such name.
    #[optimize(speed)]
    pub(super) fn name(&mut self, parent: u64, name: &[u8]) -> Option<u64> {
        self.names.find(Name::hash_of(parent, name), |entry| entry.is(parent, name)).map(|entry| entry.inode)
    }

    #[optimize(speed)]
    pub(super) fn inode(&mut self, inode: u64) -> Option<&InodeRecord> {
        self.inodes.find(hash_number(inode), |entry| entry.inode == inode).map(|entry| &entry.record)
    }

    pub(super) fn lookup(&mut self, key: &[u8], output: &mut [u8]) -> Result<Option<Option<usize>>, Errno> {
        let (encoded, number);
        let value: &[u8] = match decode(key) {
            Some(Key::Inode(inode)) => {
                let Some(found) = self.inode(inode) else { return Ok(None) };
                encoded = found.encode()?;
                &encoded
            }
            Some(Key::Name(parent, name)) => {
                match self.name(parent, name) {
                    None => return Ok(None),
                    Some(0) => return Ok(Some(None)),
                    Some(inode) => {
                        number = inode.to_le_bytes();
                        &number
                    }
                }
            }
            None => return Ok(None),
        };
        output.get_mut(..value.len()).ok_or(Errno::ERANGE)?.copy_from_slice(value);
        Ok(Some(Some(value.len())))
    }

    pub(super) fn remember_inode(&mut self, inode: u64, record: InodeRecord) {
        self.inodes.add(Record { inode, record }, self.most_entries);
    }

    /// Keep that `name` is `inode`, or that there is no such name when it is 0.
    pub(super) fn remember_name(&mut self, parent: u64, name: &[u8], inode: u64) {
        if name.len() > NAME_BYTES {
            return;
        }
        let mut bytes = [0; NAME_BYTES];
        bytes[..name.len()].copy_from_slice(name);
        self.names.add(Name { parent, inode, length: name.len() as u8, bytes }, self.most_entries);
    }

    /// Keep what the tree or a pending edit says.
    pub(super) fn remember(&mut self, key: &[u8], value: Option<&[u8]>) {
        match (decode(key), value) {
            (Some(Key::Inode(inode)), Some(value)) => {
                // One that is damaged is an error each time it is read.
                let Ok(Ok(record)) = value.try_into().map(InodeRecord::decode) else { return };
                self.remember_inode(inode, record);
            }
            (Some(Key::Name(parent, name)), value) => {
                let inode = match value.map(|value| value.try_into().map(u64::from_le_bytes)) {
                    None => 0,
                    Some(Ok(inode)) if inode != 0 => inode,
                    Some(_) => return,
                };
                self.remember_name(parent, name, inode);
            }
            // An inode that is gone has no name that leads to it.
            (Some(Key::Inode(_)), None) | (None, _) => {}
        }
    }

    /// An edit changes `key`.
    pub(super) fn edit(&mut self, key: &[u8], value: Option<&[u8]>) {
        match decode(key) {
            Some(Key::Inode(inode)) => {
                let old = self.inodes.find(hash_number(inode), |entry| entry.inode == inode);
                let new = value.and_then(|value| InodeRecord::decode(value.try_into().ok()?).ok());
                if let (Some(old), Some(record)) = (old, new) {
                    old.record = record;
                    self.uncertain = true;
                    return;
                }
                self.inodes.forget(hash_number(inode), |entry| entry.inode == inode);
            }
            Some(Key::Name(parent, name)) => {
                self.names.forget(Name::hash_of(parent, name), |entry| entry.is(parent, name));
            }
            None => return,
        }
        self.uncertain = true;
        self.remember(key, value);
    }

    /// The edits since the last one are done, or did not happen.
    pub(super) fn settle(&mut self, done: bool) {
        if core::mem::take(&mut self.uncertain) && !done {
            self.clear();
        }
    }
}

fn most<E>(budget: usize) -> usize {
    let entries = MAX_ENTRIES.min(budget / core::mem::size_of::<Option<(E, bool)>>());
    if entries == 0 { 0 } else { 1 << entries.ilog2() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_computer_can_remember_every_file_of_its_image() {
        let most = |files| RecordCache::for_image(files).most_entries;
        assert_eq!([0, 4096, 4097, 29_407].map(most), [4096, 4096, 8192, 32_768]);
        assert_eq!([32_769, u64::MAX].map(most), [MAX_ENTRIES; 2]);
    }
}
