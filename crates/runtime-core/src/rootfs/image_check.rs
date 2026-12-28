//! Check a `/` image, which is a KIFS v3 volume, without loading it.
//!
//! An image can come from anyone, and its checksums only show that it was not
//! damaged on the way. So nothing here trusts one record to agree with another.
//! File contents are left alone: each read checks its own blocks.
//!
//! Records arrive in key order: inodes, directory entries, file blocks,
//! attributes, archives. The blocks and attributes of a file come together, so
//! they are compared with its record as they pass. Names do not: a file can
//! have several, anywhere. They are counted for a limited number of files at a
//! time, and a larger image has its names read again for the next files. What
//! stays in memory for each directory is what shows that it hangs off `/`.
use super::{S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK};
use crate::IoBuffer;
use crate::block_source::BlockSource;
use crate::image_reader::{ImageStorage, open_volume};
use crate::kifs_v3::{
    BLOCK_BYTES, DEFERRED_FILE, IMAGE_METADATA, INODE_BYTES, InodeRecord, Key, KifsVolume, KifsVolumeRoot,
    ROOT_INODE, SYMLINK_TARGET, deferred::AssembledDescriptor,
};
use wasm_posix_shared::Errno;

pub(super) const SETID: u32 = 0o6000;

/// Files whose names are counted at once. Each takes 12 bytes.
const FILES_AT_ONCE: usize = 256 * 1024;

/// What an image holds, in the order of the check. A record is handed over
/// before the checks that need the whole image, so whoever builds something of
/// it must discard that when the check fails.
pub(super) enum Found<'a> {
    Inode(u64, &'a InodeRecord),
    Entry { parent: u64, name: &'a [u8], child: u64 },
    Symlink(u64, &'a [u8]),
    Deferred(u64, AssembledDescriptor<'a>),
    Archive(u32, AssembledDescriptor<'a>),
    Metadata(&'a [u8]),
}

pub(super) struct CheckedImage {
    pub root: KifsVolumeRoot,
    pub next_inode: u64,
    pub capacity_bytes: u64,
    /// Names, with that of `/`.
    pub entries: usize,
    /// Set-user-ID and set-group-ID files that must lose both: see
    /// [`unproven_setid`](Check::unproven_setid).
    pub unproven_setid: IoBuffer<u64>,
}

pub(super) fn check(
    source: &impl BlockSource,
    found: impl FnMut(Found<'_>) -> Result<(), Errno>,
) -> Result<CheckedImage, Errno> {
    check_in_parts(source, FILES_AT_ONCE, found)
}

pub(super) fn check_in_parts(
    source: &impl BlockSource,
    files_at_once: usize,
    mut found: impl FnMut(Found<'_>) -> Result<(), Errno>,
) -> Result<CheckedImage, Errno> {
    let mut volume = open_volume(source)?;
    let capacity_bytes = volume
        .usage()
        .capacity_blocks
        .checked_mul(BLOCK_BYTES as u64)
        .ok_or(Errno::EIO)?;
    // New files are numbered from here. No real image comes near the end of
    // the range, and past it the numbers would wrap onto the image's own files.
    if volume.next_inode() > i64::MAX as u64 {
        return Err(Errno::EIO);
    }
    let mut check = Check {
        inodes: KifsVolume::at_root(ImageStorage(source), volume.root()),
        directories: Directories::default(),
        files: Files::new(files_at_once),
        entries: 0,
        current: 0,
        blocks_of: None,
        blocks_left: 0,
        blocks_expected: 0,
        targets_expected: 0,
        stream: None,
        archives: IoBuffer::new(),
        members: IoBuffer::new(),
        setid: IoBuffer::new(),
    };
    volume.visit_tree(|key, value| check.record(key, value, &mut found))?;
    check.finish_stream(&mut found)?;
    check.finish_contents()?;
    check.files.finish()?;
    while let Some(after) = check.files.next_part() {
        volume.visit_inodes(after, |number, value| {
            let record = InodeRecord::decode(value.try_into().map_err(|_| Errno::EIO)?)?;
            if record.mode & S_IFMT == S_IFDIR {
                return Ok(true);
            }
            check.files.add(number, record.links)
        })?;
        volume.visit_names(|child| check.count_name(child))?;
        check.files.finish()?;
    }
    check.directories.finish()?;
    let unproven_setid = check.unproven_setid()?;
    crate::seal::verify_cohorts(&check.archives)?;
    Ok(CheckedImage {
        root: volume.root(),
        next_inode: volume.next_inode(),
        capacity_bytes,
        entries: check.entries + 1,
        unproven_setid,
    })
}

struct Check<'a, S> {
    /// To look up the record of the file that blocks or attributes belong to.
    inodes: KifsVolume<ImageStorage<'a, S>>,
    directories: Directories,
    files: Files,
    entries: usize,
    /// The directory the previous entry was in: entries come grouped.
    current: usize,
    /// The file the previous block was in, and its blocks still to come.
    blocks_of: Option<(u64, InodeRecord)>,
    blocks_left: u64,
    /// Blocks of files of which none has come yet.
    blocks_expected: u64,
    /// Symlinks whose target has not come yet.
    targets_expected: u64,
    stream: Option<Stream>,
    /// Every archive and what it says about itself, in order.
    archives: IoBuffer<(u32, Archive)>,
    /// Archives that files are in, sorted.
    members: IoBuffer<u32>,
    /// Deferred set-id files without a digest, and the archive of each.
    setid: IoBuffer<(u64, u32)>,
}

struct Archive {
    has_digest: bool,
    payload: IoBuffer<u8>,
}

impl AsRef<[u8]> for Archive {
    fn as_ref(&self) -> &[u8] {
        &self.payload
    }
}

/// One attribute or archive being put back together from its chunks.
struct Stream {
    owner: StreamOwner,
    chunks: u32,
    bytes: IoBuffer<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum StreamOwner {
    Attribute { inode: u64, kind: u32 },
    Archive(u32),
}

impl<S: BlockSource> Check<'_, S> {
    fn record(
        &mut self,
        key: Key<'_>,
        value: &[u8],
        found: &mut impl FnMut(Found<'_>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        match key {
            Key::Inode(number) => {
                let record = InodeRecord::decode(value.try_into().map_err(|_| Errno::EIO)?)?;
                self.inode(number, &record)?;
                found(Found::Inode(number, &record))
            }
            Key::Dirent { parent, name } => {
                let child = u64::from_le_bytes(value.try_into().map_err(|_| Errno::EIO)?);
                self.entry(parent, child)?;
                found(Found::Entry { parent, name, child })
            }
            Key::Block { inode, block } => self.block(inode, block),
            Key::Attribute { inode, kind, chunk } => {
                self.chunk(StreamOwner::Attribute { inode, kind }, chunk, value, found)
            }
            Key::Archive { id, chunk } => self.chunk(StreamOwner::Archive(id), chunk, value, found),
            // An open file that lost its last name. Only a mounted computer
            // has one, and a compacted image has none.
            Key::Orphan(_) => Err(Errno::EIO),
        }
    }

    fn inode(&mut self, number: u64, record: &InodeRecord) -> Result<(), Errno> {
        let kind = record.mode & S_IFMT;
        // `/` is the one inode without a name, and the first record.
        if (number == ROOT_INODE) != self.directories.is_empty()
            || (number == ROOT_INODE && (kind != S_IFDIR || record.parent != ROOT_INODE))
            || record.links == 0
            || i64::try_from(record.size).is_err()
        {
            return Err(Errno::EIO);
        }
        match kind {
            S_IFDIR => return self.directories.add(number, record),
            S_IFREG => {
                self.blocks_expected =
                    self.blocks_expected.checked_add(record.data_blocks).ok_or(Errno::EIO)?;
            }
            S_IFLNK if record.size != 0 => self.targets_expected += 1,
            S_IFIFO | S_IFSOCK if record.size == 0 => {}
            _ => return Err(Errno::EIO),
        }
        self.files.add(number, record.links).map(|_| ())
    }

    fn entry(&mut self, parent: u64, child: u64) -> Result<(), Errno> {
        if self.directories.is_empty() || self.directories.get(self.current).number != parent {
            self.current = self.directories.position(parent).ok_or(Errno::EIO)?;
        }
        let directory = self.directories.get_mut(self.current);
        directory.entries_left = directory.entries_left.checked_sub(1).ok_or(Errno::EIO)?;
        self.entries += 1;
        if self.files.count(child)? {
            return Ok(());
        }
        match self.directories.position(child) {
            Some(position) => self.directories.name(position, self.current),
            // A file whose names are counted later, or nothing.
            None => self.files.is_later(child).then_some(()).ok_or(Errno::EIO),
        }
    }

    /// A name of a file that comes in a later part.
    fn count_name(&mut self, child: u64) -> Result<(), Errno> {
        if self.files.count(child)?
            || !self.files.is_now(child)
            || self.directories.position(child).is_some()
        {
            return Ok(());
        }
        Err(Errno::EIO)
    }

    fn block(&mut self, inode: u64, block: u64) -> Result<(), Errno> {
        if self.blocks_of.is_none_or(|(current, _)| current != inode) {
            self.finish_blocks()?;
            let record = self.lookup(inode)?;
            if record.mode & S_IFMT != S_IFREG {
                return Err(Errno::EIO);
            }
            self.blocks_expected =
                self.blocks_expected.checked_sub(record.data_blocks).ok_or(Errno::EIO)?;
            self.blocks_left = record.data_blocks;
            self.blocks_of = Some((inode, record));
        }
        let (_, record) = self.blocks_of.as_ref().ok_or(Errno::EIO)?;
        if block >= record.size.div_ceil(BLOCK_BYTES as u64) {
            return Err(Errno::EIO);
        }
        self.blocks_left = self.blocks_left.checked_sub(1).ok_or(Errno::EIO)?;
        Ok(())
    }

    fn finish_blocks(&self) -> Result<(), Errno> {
        (self.blocks_left == 0).then_some(()).ok_or(Errno::EIO)
    }

    /// Everything the records promise besides names has come.
    fn finish_contents(&self) -> Result<(), Errno> {
        self.finish_blocks()?;
        let declared = |id: &u32| self.archives.binary_search_by_key(id, |(id, _)| *id).is_ok();
        if self.blocks_expected != 0
            || self.targets_expected != 0
            || self.directories.is_empty()
            || !self.members.iter().all(declared)
        {
            return Err(Errno::EIO);
        }
        Ok(())
    }

    fn lookup(&mut self, inode: u64) -> Result<InodeRecord, Errno> {
        let mut bytes = [0; INODE_BYTES];
        if self.inodes.lookup(Key::Inode(inode), &mut bytes)? != Some(bytes.len()) {
            return Err(Errno::EIO);
        }
        InodeRecord::decode(&bytes)
    }

    fn chunk(
        &mut self,
        owner: StreamOwner,
        chunk: u32,
        value: &[u8],
        found: &mut impl FnMut(Found<'_>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if self.stream.as_ref().is_none_or(|stream| stream.owner != owner) {
            self.finish_stream(found)?;
            self.stream = Some(Stream { owner, chunks: 0, bytes: IoBuffer::new() });
        }
        let stream = self.stream.as_mut().ok_or(Errno::EIO)?;
        // Every chunk but the last is full.
        if chunk != stream.chunks
            || stream.bytes.len() != chunk as usize * crate::filesystem_tree::MAX_VALUE_BYTES
        {
            return Err(Errno::EIO);
        }
        stream.chunks = chunk.checked_add(1).ok_or(Errno::EIO)?;
        stream.bytes.try_reserve(value.len())?;
        stream.bytes.extend_from_slice(value);
        Ok(())
    }

    fn finish_stream(
        &mut self,
        found: &mut impl FnMut(Found<'_>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let Some(Stream { owner, bytes, .. }) = self.stream.take() else {
            return Ok(());
        };
        match owner {
            StreamOwner::Attribute { inode: ROOT_INODE, kind: IMAGE_METADATA } => {
                // `EPROTO`, not `EIO`: the image is whole, and was built for
                // another kernel. An image lives longer than a kernel, so
                // this is what not rebuilding one looks like.
                crate::image_policy::check_declared_abi(
                    Some(&bytes),
                    wasm_posix_shared::ABI_VERSION,
                )
                .map_err(|_| Errno::EPROTO)?;
                found(Found::Metadata(&bytes))
            }
            StreamOwner::Attribute { inode, kind: SYMLINK_TARGET } => {
                let record = self.lookup(inode)?;
                if record.mode & S_IFMT != S_IFLNK || record.size != bytes.len() as u64 {
                    return Err(Errno::EIO);
                }
                self.targets_expected = self.targets_expected.checked_sub(1).ok_or(Errno::EIO)?;
                found(Found::Symlink(inode, &bytes))
            }
            StreamOwner::Attribute { inode, kind: DEFERRED_FILE } => {
                let file = self.deferred(inode, &bytes)?;
                found(Found::Deferred(inode, file))
            }
            StreamOwner::Attribute { .. } => Err(Errno::EIO),
            StreamOwner::Archive(id) => {
                let archive = AssembledDescriptor::decode(&bytes, true)?;
                self.archives.try_push((id, Archive {
                    has_digest: archive.digest != crate::sdef::DIGEST_NONE,
                    payload: IoBuffer::copy_from(archive.payload)?,
                }))?;
                found(Found::Archive(id, archive))
            }
        }
    }

    /// The bytes of this file are elsewhere: at an address of its own, or
    /// inside an archive.
    fn deferred<'b>(
        &mut self,
        inode: u64,
        bytes: &'b [u8],
    ) -> Result<AssembledDescriptor<'b>, Errno> {
        let record = self.lookup(inode)?;
        // Not a regular file, or one that also has blocks of its own.
        if record.mode & S_IFMT != S_IFREG || record.data_blocks != 0 {
            return Err(Errno::EIO);
        }
        let file = AssembledDescriptor::decode(bytes, false)?;
        let archive = u32::try_from(file.reference).map_err(|_| Errno::EIO)?;
        if archive != 0 && let Err(slot) = self.members.binary_search(&archive) {
            self.members.try_reserve(1)?;
            self.members.insert(slot, archive);
        }
        if record.mode & SETID != 0 && file.digest == crate::sdef::DIGEST_NONE {
            self.setid.try_push((inode, archive))?;
        }
        Ok(file)
    }

    /// The deferred files that are set-user-ID or set-group-ID and whose bytes
    /// neither they nor their archive has a digest for.
    ///
    /// A deferred setuid-root binary fetched by URL with its LENGTH as the only
    /// check is bytes of the right size from wherever the host got them — a
    /// substituting host, a poisoned cache, a network position — executing as
    /// root inside the guest. Nothing in the image can say they are the right
    /// bytes, so they do not get to be root.
    ///
    /// Demoted rather than refused, which is what "not honoured" means: the
    /// file still runs, as the calling user. Refusing would make every image
    /// that predates digests unbootable, and the truthful statement is not
    /// "these bytes are wrong" — it is that nothing here can tell you they are
    /// right.
    ///
    /// A lazy-archive member is verifiable by its archive's digest as well as
    /// by its own. Every read of a member checks the archive it decodes and
    /// refuses (EIO) one that fails that digest, so a member extracted from it
    /// is the bytes the image named. Counting only the member's own digest
    /// stripped setgid from `/usr/bin/nethack`, whose archive the kernel
    /// checks on every fetch.
    fn unproven_setid(&self) -> Result<IoBuffer<u64>, Errno> {
        let mut unproven = IoBuffer::new();
        for (inode, archive) in self.setid.iter() {
            let proven = self
                .archives
                .binary_search_by_key(archive, |(id, _)| *id)
                .is_ok_and(|at| self.archives[at].1.has_digest);
            if !proven {
                unproven.try_push(*inode)?;
            }
        }
        Ok(unproven)
    }
}

/// The files whose names are being counted.
struct Files {
    limit: usize,
    /// Sorted, and the names of each still to come.
    numbers: IoBuffer<u64>,
    names_left: IoBuffer<u32>,
    /// Files up to here were counted before.
    counted: u64,
    /// There are more files than fit.
    more: bool,
    /// Where the previous name was found: new files mostly follow each other.
    last: usize,
}

impl Files {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            numbers: IoBuffer::new(),
            names_left: IoBuffer::new(),
            counted: 0,
            more: false,
            last: 0,
        }
    }

    /// Returns false when this part is full.
    fn add(&mut self, number: u64, names: u32) -> Result<bool, Errno> {
        if self.numbers.len() == self.limit {
            self.more = true;
            return Ok(false);
        }
        self.numbers.try_push(number)?;
        self.names_left.try_push(names)?;
        Ok(true)
    }

    /// Count a name. Returns false when it is not one of these files'.
    fn count(&mut self, number: u64) -> Result<bool, Errno> {
        let next = self.last + 1;
        let position = if self.numbers.get(next) == Some(&number) {
            next
        } else {
            let Ok(position) = self.numbers.binary_search(&number) else { return Ok(false) };
            position
        };
        self.last = position;
        let left = &mut self.names_left[position];
        *left = left.checked_sub(1).ok_or(Errno::EIO)?;
        Ok(true)
    }

    /// Whether a file of this number would be in this part.
    fn is_now(&self, number: u64) -> bool {
        number > self.counted && !self.is_later(number)
    }

    fn is_later(&self, number: u64) -> bool {
        self.more && self.numbers.last().is_some_and(|last| number > *last)
    }

    fn finish(&self) -> Result<(), Errno> {
        self.names_left.iter().all(|left| *left == 0).then_some(()).ok_or(Errno::EIO)
    }

    /// Make room for the files after the number this returns, if there are any.
    fn next_part(&mut self) -> Option<u64> {
        if !self.more {
            return None;
        }
        self.counted = *self.numbers.last()?;
        self.numbers.clear();
        self.names_left.clear();
        self.more = false;
        Some(self.counted)
    }
}

struct Directory {
    number: u64,
    /// The parent its record names.
    parent: u64,
    /// Entries still to come; then the climb that passed through.
    entries_left: u32,
    /// Directories in it still to come, and [`NAMED`].
    links_left: u32,
}

/// The directory's one name has come.
const NAMED: u32 = 1 << 31;

/// All directories, sorted by number. They grow by pieces, so that they never
/// need room for a copy of themselves.
#[derive(Default)]
struct Directories {
    pieces: IoBuffer<IoBuffer<Directory>>,
    count: usize,
}

const PIECE: usize = 1024;

impl Directories {
    fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn get(&self, position: usize) -> &Directory {
        &self.pieces[position / PIECE][position % PIECE]
    }

    fn get_mut(&mut self, position: usize) -> &mut Directory {
        &mut self.pieces[position / PIECE][position % PIECE]
    }

    fn add(&mut self, number: u64, record: &InodeRecord) -> Result<(), Errno> {
        let links = record.links.checked_sub(2).filter(|links| links & NAMED == 0);
        let directory = Directory {
            number,
            parent: record.parent,
            entries_left: record.size.try_into().map_err(|_| Errno::EIO)?,
            links_left: links.ok_or(Errno::EIO)? | if number == ROOT_INODE { NAMED } else { 0 },
        };
        if self.count == self.pieces.len() * PIECE {
            self.pieces.try_push(IoBuffer::new())?;
        }
        let piece = self.pieces.last_mut().ok_or(Errno::EIO)?;
        piece.try_push(directory)?;
        self.count += 1;
        Ok(())
    }

    fn position(&self, number: u64) -> Option<usize> {
        let piece = self.pieces.partition_point(|piece| piece[0].number <= number).checked_sub(1)?;
        let slot = self.pieces[piece].binary_search_by_key(&number, |directory| directory.number);
        Some(piece * PIECE + slot.ok()?)
    }

    /// The directory at `position` has a name in the one at `parent`.
    fn name(&mut self, position: usize, parent: usize) -> Result<(), Errno> {
        let number = self.get(parent).number;
        let directory = self.get_mut(position);
        if directory.links_left & NAMED != 0 || directory.parent != number {
            return Err(Errno::EIO);
        }
        directory.links_left |= NAMED;
        let parent = self.get_mut(parent);
        if parent.links_left & !NAMED == 0 {
            return Err(Errno::EIO);
        }
        parent.links_left -= 1;
        Ok(())
    }

    /// Everything promised has come, and every directory hangs off `/`.
    ///
    /// Each directory has one name, in the parent its record gives. A loop of
    /// directories satisfies that too, and no path would ever enter it. Climb
    /// from each one to a directory already known to reach `/`.
    fn finish(&mut self) -> Result<(), Errno> {
        let mut all = self.pieces.iter().flat_map(|piece| piece.iter());
        if !all.all(|directory| directory.links_left == NAMED && directory.entries_left == 0) {
            return Err(Errno::EIO);
        }
        // `entries_left` is zero everywhere now; reuse it as the mark.
        self.get_mut(0).entries_left = u32::MAX;
        for start in 0..self.count {
            let climb = u32::try_from(start + 1).map_err(|_| Errno::EFBIG)?;
            let mut position = start;
            while self.get(position).entries_left == 0 {
                self.get_mut(position).entries_left = climb;
                position = self.position(self.get(position).parent).ok_or(Errno::EIO)?;
                if self.get(position).entries_left == climb {
                    return Err(Errno::EIO);
                }
            }
        }
        Ok(())
    }
}
