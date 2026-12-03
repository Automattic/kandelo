//! Ordered redo for a disposable KIFS checkpoint and its separately owned log.
//! The generation owner supplies the checkpoint identity and storage handle.
use super::{
    BLOCK_BYTES, CHECKSUM_START, InodeRecord, KifsNamespace, KifsVolume, NEW_VOLUME_CHECKSUM,
    Timestamp, checksum::Checksum, namespace::INODE_BYTES,
};
use crate::IoBuffer;
use crate::path::validate_dirent_name;
use crate::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFMT};

mod live;
pub(crate) use live::{open_frozen_checkpoint, rebind_frozen_checkpoint};

const SHA_MAGIC: &[u8; 8] = b"KIFSWAL\x01";
const CRC_MAGIC: &[u8; 8] = b"KIFSWAL\x02";
const DESCRIPTOR_BYTES: usize = 120;
const DESCRIPTOR_CHECKSUM_AT: usize = 88;
const DATA_START: u64 = 2 * BLOCK_BYTES as u64;
const JOURNAL_LIMIT: u64 = 4 * 1024 * 1024;
const FRAME_LIMIT: usize = 256 * 1024;
const SCAN_READ_AHEAD: usize = 64 * 1024;
const BATCH_LIMIT: usize = 3 * 1024 * 1024;
const FRAME_HEADER: usize = 16;
const DIGEST_BYTES: usize = 32;
const RECORD_HEADER: usize = 20;
const WRITE_PREFIX: usize = RECORD_HEADER + 16;
const FRAME_BODY_LIMIT: usize = FRAME_LIMIT - FRAME_HEADER - DIGEST_BYTES;
const FRAME_WRITE_LIMIT: usize = FRAME_BODY_LIMIT - WRITE_PREFIX;
const ALIGNED_WRITE_RANGE: usize = FRAME_WRITE_LIMIT / BLOCK_BYTES * BLOCK_BYTES;
pub(crate) const MAX_BATCH_WRITE_BYTES: usize =
    (BATCH_LIMIT / FRAME_LIMIT) * ALIGNED_WRITE_RANGE - (BLOCK_BYTES - 1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mutation<'a> {
    Write {
        inode: u64,
        offset: u64,
        bytes: &'a [u8],
        time: Timestamp,
    },
    Rename {
        from: (u64, &'a [u8]),
        to: (u64, &'a [u8]),
        time: Timestamp,
    },
    Truncate {
        inode: u64,
        size: u64,
        time: Timestamp,
    },
    Unlink {
        parent: u64,
        name: &'a [u8],
        time: Timestamp,
    },
    Create {
        parent: u64,
        name: &'a [u8],
        record: InodeRecord,
        symlink: Option<&'a [u8]>,
    },
    Link {
        inode: u64,
        parent: u64,
        name: &'a [u8],
        time: Timestamp,
    },
    SetInode {
        inode: u64,
        record: InodeRecord,
    },
    ReplaceName {
        from: (u64, &'a [u8]),
        to: (u64, &'a [u8]),
        target_pinned: bool,
        time: Timestamp,
    },
    RemoveName {
        parent: u64,
        name: &'a [u8],
        directory: bool,
        pinned: bool,
        time: Timestamp,
    },
    Reclaim {
        inode: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Commit {
    sequence: u64,
    end: u64,
    digest: [u8; DIGEST_BYTES],
}

impl Commit {
    const EMPTY: Self = Self {
        sequence: 0,
        end: DATA_START,
        digest: [0; DIGEST_BYTES],
    };

    fn encode(self, identity: &[u8; 32], checksum: Checksum) -> [u8; DESCRIPTOR_BYTES] {
        let mut bytes = [0; DESCRIPTOR_BYTES];
        bytes[..8].copy_from_slice(match checksum {
            Checksum::Sha256 => SHA_MAGIC,
            Checksum::Crc32c => CRC_MAGIC,
        });
        bytes[8..40].copy_from_slice(identity);
        bytes[40..48].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[48..56].copy_from_slice(&self.end.to_le_bytes());
        bytes[56..DESCRIPTOR_CHECKSUM_AT].copy_from_slice(&self.digest);
        let checksum = checksum.digest(&bytes[..DESCRIPTOR_CHECKSUM_AT]);
        bytes[DESCRIPTOR_CHECKSUM_AT..].copy_from_slice(&checksum);
        bytes
    }

    fn read(
        storage: &mut impl PositionedStorage,
        slot: u64,
        identity: &[u8; 32],
        expected: Option<Checksum>,
    ) -> Result<Option<(Self, Checksum)>, Errno> {
        let mut bytes = [0; DESCRIPTOR_BYTES];
        storage.read_exact_at(slot * BLOCK_BYTES as u64, &mut bytes)?;
        let checksum = match &bytes[..8] {
            magic if magic == SHA_MAGIC => Some(Checksum::Sha256),
            magic if magic == CRC_MAGIC => Some(Checksum::Crc32c),
            _ => None,
        };
        let Some(verifier) = checksum.or(expected) else { return Ok(None) };
        if verifier.digest(&bytes[..DESCRIPTOR_CHECKSUM_AT])[..]
            != bytes[DESCRIPTOR_CHECKSUM_AT..]
        {
            return Ok(None);
        }
        if checksum.is_none() || expected.is_some_and(|expected| expected != verifier)
            || &bytes[8..40] != identity
        {
            return Err(Errno::EIO);
        }
        Ok(Some((Self {
            sequence: read_u64(&bytes[40..]),
            end: read_u64(&bytes[48..]),
            digest: bytes[56..DESCRIPTOR_CHECKSUM_AT].try_into().unwrap(),
        }, verifier)))
    }
}

pub struct RedoJournal<S> {
    storage: S,
    identity: [u8; 32],
    checksum: Checksum,
    committed: Commit,
    next_slot: u64,
    pending: IoBuffer<u8>,
    frame_start: usize,
    last_write: Option<usize>,
}

/// Bind the journal to the immutable checkpoint's identity and root sequence.
/// The owner keeps this checkpoint frozen until handoff.
pub fn checkpoint_identity<S: PositionedStorage>(checkpoint: &KifsVolume<S>) -> [u8; 32] {
    let encoded = checkpoint.live.encode();
    if checkpoint.live.checksum == Checksum::Sha256 {
        return Checksum::Sha256.digest(&encoded);
    }
    // 2026-12-01: Keep the volume identity's entropy and bind the exact
    // root header with its existing CRC. CRC of a header plus its own
    // checksum would have a fixed residue.
    let mut binding = checkpoint.live.identity;
    binding[28..].copy_from_slice(&encoded[CHECKSUM_START..CHECKSUM_START + 4]);
    binding
}

impl<S: PositionedStorage> RedoJournal<S> {
    pub fn create(storage: S, identity: [u8; 32]) -> Result<Self, Errno> {
        Self::create_with_checksum(storage, identity, NEW_VOLUME_CHECKSUM)
    }

    pub(crate) fn create_with_checksum(
        mut storage: S, identity: [u8; 32], checksum: Checksum,
    ) -> Result<Self, Errno> {
        if storage.len()? != 0 {
            return Err(Errno::EEXIST);
        }
        storage.truncate(DATA_START)?;
        let descriptor = Commit::EMPTY.encode(&identity, checksum);
        storage.write_all_at(0, &descriptor)?;
        storage.write_all_at(BLOCK_BYTES as u64, &descriptor)?;
        storage.flush()?;
        Ok(Self::new(storage, identity, checksum, Commit::EMPTY, 0))
    }

    pub fn open(storage: S, identity: [u8; 32]) -> Result<Self, Errno> {
        // 2026-12-01: A standalone log can outlive the creation default.
        // Its verified descriptors identify the format used by its frames.
        Self::open_descriptors(storage, identity, None)
    }

    pub(crate) fn open_with_checksum(
        storage: S, identity: [u8; 32], checksum: Checksum,
    ) -> Result<Self, Errno> {
        Self::open_descriptors(storage, identity, Some(checksum))
    }

    fn open_descriptors(
        mut storage: S, identity: [u8; 32], expected: Option<Checksum>,
    ) -> Result<Self, Errno> {
        let len = storage.len()?;
        if !(DATA_START..=JOURNAL_LIMIT).contains(&len) {
            return Err(Errno::EIO);
        }
        let mut candidates = [
            (0, Commit::read(&mut storage, 0, &identity, expected)?),
            (1, Commit::read(&mut storage, 1, &identity, expected)?),
        ];
        candidates.sort_unstable_by_key(|(_, candidate)| candidate.map(|(commit, _)| commit.sequence));
        if let [(_, Some((older, older_checksum))), (_, Some((newer, newer_checksum)))] = candidates {
            if older_checksum != newer_checksum
                || (newer.sequence > older.sequence && newer.end <= older.end)
                || (newer.sequence == older.sequence && newer != older)
            {
                return Err(Errno::EIO);
            }
        }
        let earlier = candidates[0].1.map(|(commit, _)| commit);
        let mut earlier_verified = false;
        for (slot, candidate) in candidates.into_iter().rev() {
            if let Some((commit, checksum)) = candidate.filter(|(commit, _)| commit.end <= len) {
                // 2026-12-02: A torn successor can leave an intact
                // committed prefix. Reuse its validation only if a fully
                // checked frame boundary matched the whole older descriptor.
                let valid = earlier_verified
                    || scan(
                        &mut storage,
                        commit,
                        checksum,
                        |_| Ok(()),
                        |seen| earlier_verified |= Some(seen) == earlier,
                    )?;
                if valid {
                    return Ok(Self::new(storage, identity, checksum, commit, 1 - slot));
                }
            }
        }
        Err(Errno::EIO)
    }

    fn new(storage: S, identity: [u8; 32], checksum: Checksum, committed: Commit, next_slot: u64) -> Self {
        Self {
            storage,
            identity,
            checksum,
            committed,
            next_slot,
            pending: IoBuffer::new(),
            frame_start: 0,
            last_write: None,
        }
    }

    pub(crate) fn checksum(&self) -> Checksum {
        self.checksum
    }

    pub(crate) fn needs_checkpoint(&self) -> bool {
        // 2026-11-30: Signal the owner before the 4 MiB log fills, so it
        // can rotate during maintenance while a small write can still fit.
        self.committed.end + self.pending.len() as u64 >= BATCH_LIMIT as u64
    }

    /// The generation owner has moved the same log to its active handle.
    pub(crate) fn replace_storage(&mut self, active: S) {
        self.storage = active;
    }

    /// EAGAIN asks the owner to commit a full batch or checkpoint a full log.
    /// A mutation too large for a fresh batch returns E2BIG.
    pub fn stage(&mut self, mutation: Mutation<'_>) -> Result<(), Errno> {
        self.stage_after(mutation, || Ok(()))
    }

    pub(crate) fn stage_buffered<R>(
        &mut self,
        mutation: Mutation<'_>,
        apply: impl FnOnce() -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let mut apply = Some(apply);
        let result = self.stage_after(mutation, || apply.take().unwrap()());
        // 2026-11-30: Drain an admitted batch before considering the next
        // edit. If the drain fails, the refused edit has yet to touch the
        // live namespace and every earlier accepted byte is still retryable.
        if matches!(result, Err(Errno::EAGAIN)) && !self.pending.is_empty() {
            if let Some(apply) = apply {
                self.sync()?;
                return self.stage_after(mutation, apply);
            }
        }
        result
    }

    pub(crate) fn stage_live_write(
        &mut self,
        namespace: &mut KifsNamespace<impl PositionedStorage>,
        inode: u64,
        offset: u64,
        bytes: &[u8],
        time: Timestamp,
    ) -> Result<(), Errno> {
        if !bytes.is_empty() && bytes.len() <= super::namespace::RANGE_BYTES
            && self.coalesce_range(inode, offset).is_none()
        {
            if let Some((start, gap)) = namespace.journal_gap(inode, offset, bytes.len()) {
                let mut record = [0; super::namespace::RANGE_BYTES];
                let record = &mut record[..gap.len() + bytes.len()];
                if start == offset {
                    record[..bytes.len()].copy_from_slice(bytes);
                    record[bytes.len()..].copy_from_slice(gap);
                } else {
                    record[..gap.len()].copy_from_slice(gap);
                    record[gap.len()..].copy_from_slice(bytes);
                }
                return self.stage_buffered(Mutation::Write { inode, offset: start, bytes: record, time }, || {
                    namespace.write_journaled(inode, offset, bytes, time)
                });
            }
        }
        self.stage_buffered(Mutation::Write { inode, offset, bytes, time }, || {
            namespace.write_journaled(inode, offset, bytes, time)
        })
    }

    // 2026-11-30: Reserve the journal space before applying the mutation.
    // Installing the record then needs no allocation. A refused mutation
    // leaves the previous journal bytes, including coalesced ranges, intact.
    pub(crate) fn stage_after<R>(
        &mut self,
        mutation: Mutation<'_>,
        apply: impl FnOnce() -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        match mutation {
            Mutation::Write {
                inode,
                offset,
                bytes,
                time,
            } => {
                check_write(inode, offset, bytes, time)?;
                if bytes.len() > FRAME_WRITE_LIMIT {
                    return self.stage_large_write(inode, offset, bytes, time, apply);
                }
                if let Some((at, relative)) = self.coalesce_range(inode, offset) {
                    let data = at + WRITE_PREFIX;
                    let size = self.pending.len() - data;
                    let new_size = size.max(relative + bytes.len());
                    if data + new_size + DIGEST_BYTES - self.frame_start <= FRAME_LIMIT {
                        self.reserve_batch(data + new_size + DIGEST_BYTES)?;
                        let result = apply()?;
                        self.pending.resize(data + new_size, 0);
                        self.pending[at..at + RECORD_HEADER].copy_from_slice(&record_header(
                            1,
                            16 + new_size,
                            time,
                        ));
                        self.pending[data + relative..data + relative + bytes.len()]
                            .copy_from_slice(bytes);
                        return Ok(result);
                    }
                }
                let result = self.stage_record(
                    1,
                    time,
                    &[&inode.to_le_bytes(), &offset.to_le_bytes(), bytes],
                    apply,
                )?;
                self.last_write = Some(self.pending.len() - WRITE_PREFIX - bytes.len());
                Ok(result)
            }
            Mutation::Rename { from, to, time } | Mutation::ReplaceName { from, to, time, .. } => {
                check_rename(from, to, time)?;
                let flag = match mutation {
                    Mutation::ReplaceName { target_pinned, .. } => Some([u8::from(target_pinned)]),
                    _ => None,
                };
                self.stage_record(
                    if flag.is_some() { 8 } else { 2 },
                    time,
                    &[
                        &from.0.to_le_bytes(),
                        &to.0.to_le_bytes(),
                        &(from.1.len() as u16).to_le_bytes(),
                        flag.as_ref().map_or(&[][..], |bytes| bytes),
                        from.1,
                        to.1,
                    ],
                    apply,
                )
            }
            Mutation::Truncate { inode, size, time } => {
                check_truncate(inode, size, time)?;
                self.stage_record(3, time, &[&inode.to_le_bytes(), &size.to_le_bytes()], apply)
            }
            Mutation::Unlink { parent, name, time } => {
                check_unlink(parent, name, time)?;
                self.stage_record(4, time, &[&parent.to_le_bytes(), name], apply)
            }
            Mutation::Create {
                parent,
                name,
                record,
                symlink,
            } => {
                let (record, target) = create_record(parent, name, record, symlink)?;
                let name_len = (name.len() as u16).to_le_bytes();
                self.stage_record(
                    5,
                    record.changed,
                    &[
                        &parent.to_le_bytes(),
                        &name_len,
                        &record.encode()?,
                        name,
                        target,
                    ],
                    apply,
                )
            }
            Mutation::Link {
                inode,
                parent,
                name,
                time,
            } => {
                check_unlink(parent, name, time)?;
                if inode == 0 {
                    return Err(Errno::EINVAL);
                }
                self.stage_record(
                    6,
                    time,
                    &[&inode.to_le_bytes(), &parent.to_le_bytes(), name],
                    apply,
                )
            }
            Mutation::SetInode { inode, record } => {
                if inode == 0 {
                    return Err(Errno::EINVAL);
                }
                self.stage_record(
                    7,
                    record.changed,
                    &[&inode.to_le_bytes(), &record.encode()?],
                    apply,
                )
            }
            Mutation::RemoveName {
                parent,
                name,
                directory,
                pinned,
                time,
            } => {
                check_unlink(parent, name, time)?;
                let flags = [u8::from(directory) | (u8::from(pinned) << 1)];
                self.stage_record(9, time, &[&parent.to_le_bytes(), &flags, name], apply)
            }
            Mutation::Reclaim { inode } => {
                if inode == 0 {
                    return Err(Errno::EINVAL);
                }
                self.stage_record(
                    10,
                    Timestamp {
                        seconds: 0,
                        nanoseconds: 0,
                    },
                    &[&inode.to_le_bytes()],
                    apply,
                )
            }
        }
    }

    fn stage_large_write<R>(
        &mut self,
        inode: u64,
        offset: u64,
        bytes: &[u8],
        time: Timestamp,
        apply: impl FnOnce() -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        if bytes.len() > MAX_BATCH_WRITE_BYTES {
            return Err(Errno::E2BIG);
        }
        let first_len = ALIGNED_WRITE_RANGE - (offset % BLOCK_BYTES as u64) as usize;
        let (first, rest) = bytes.split_at(first_len);
        let frames = 1 + rest.len().div_ceil(ALIGNED_WRITE_RANGE);
        let pending_footer = if self.pending.is_empty() {
            0
        } else {
            DIGEST_BYTES
        };
        // 2026-11-30: Reserve every frame before applying a large write. The
        // descriptor publishes the whole range, and aligned splits avoid
        // rewriting the same data block at a frame boundary during replay.
        self.reserve_batch(
            self.pending.len()
                + pending_footer
                + bytes.len()
                + frames * (FRAME_HEADER + WRITE_PREFIX + DIGEST_BYTES),
        )?;
        let result = apply()?;
        let mut position = offset;
        for chunk in core::iter::once(first).chain(rest.chunks(ALIGNED_WRITE_RANGE)) {
            self.append_record(
                1,
                time,
                &[&inode.to_le_bytes(), &position.to_le_bytes(), chunk],
                16 + chunk.len(),
                !self.pending.is_empty(),
            );
            position += chunk.len() as u64;
        }
        self.last_write = Some(self.frame_start + FRAME_HEADER);
        Ok(result)
    }

    fn stage_record<R>(
        &mut self,
        kind: u8,
        time: Timestamp,
        fields: &[&[u8]],
        apply: impl FnOnce() -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let len = fields.iter().map(|field| field.len()).sum::<usize>();
        let record = RECORD_HEADER + len;
        if record > FRAME_BODY_LIMIT {
            return Err(Errno::E2BIG);
        }
        let end = self.pending.len();
        let first = end == 0;
        let rollover = !first && end - self.frame_start + record + DIGEST_BYTES > FRAME_LIMIT;
        let prefix = if first {
            FRAME_HEADER
        } else if rollover {
            DIGEST_BYTES + FRAME_HEADER
        } else {
            0
        };
        self.reserve_batch(end + prefix + record + DIGEST_BYTES)?;
        let result = apply()?;
        self.append_record(kind, time, fields, len, rollover);
        Ok(result)
    }

    fn append_record(
        &mut self,
        kind: u8,
        time: Timestamp,
        fields: &[&[u8]],
        len: usize,
        rollover: bool,
    ) {
        let end = self.pending.len();
        // 2026-11-30: Reserve a footer and a new header when a frame fills.
        // No backing I/O is needed until the batch fills or a caller syncs.
        if rollover {
            self.finish_frame_length();
            self.frame_start = end + DIGEST_BYTES;
            self.pending.resize(self.frame_start + FRAME_HEADER, 0);
        } else if end == 0 {
            self.pending.resize(FRAME_HEADER, 0);
        }
        self.pending
            .extend_from_slice(&record_header(kind, len, time));
        for field in fields {
            self.pending.extend_from_slice(field);
        }
        self.last_write = None;
    }

    fn reserve_batch(&mut self, bytes: usize) -> Result<(), Errno> {
        if bytes > BATCH_LIMIT || self.committed.end + bytes as u64 > JOURNAL_LIMIT {
            return Err(Errno::EAGAIN);
        }
        if bytes > self.pending.capacity() {
            let capacity = bytes.max((2 * self.pending.capacity()).min(BATCH_LIMIT));
            if self
                .pending
                .try_reserve_exact(capacity - self.pending.len())
                .is_err()
            {
                self.pending.try_reserve_exact(bytes - self.pending.len())?;
            }
        }
        Ok(())
    }

    fn finish_frame_length(&mut self) {
        let length = (self.pending.len() - self.frame_start - FRAME_HEADER) as u32;
        self.pending[self.frame_start + 8..self.frame_start + 12]
            .copy_from_slice(&length.to_le_bytes());
    }

    fn coalesce_range(&self, inode: u64, offset: u64) -> Option<(usize, usize)> {
        let at = self.last_write?;
        if inode != read_u64(&self.pending[at + RECORD_HEADER..]) {
            return None;
        }
        let previous_offset = read_u64(&self.pending[at + RECORD_HEADER + 8..]);
        let size = self.pending.len() - (at + WRITE_PREFIX);
        // 2026-11-30: Fold only adjacent or overlapping edits to the last
        // inode. An intervening metadata operation retains its position.
        let relative = offset
            .checked_sub(previous_offset)
            .filter(|&n| n <= size as u64)?;
        Some((at, relative as usize))
    }

    pub fn sync(&mut self) -> Result<u64, Errno> {
        if self.pending.is_empty() {
            return Ok(self.committed.sequence);
        }
        let len = self.pending.len();
        self.finish_frame_length();
        let mut next = self.committed;
        let mut start = 0;
        while start < len {
            let body = start + FRAME_HEADER;
            let end = body + read_u32(&self.pending[start + 8..]) as usize;
            next.sequence = next.sequence.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            self.pending[start..start + 8].copy_from_slice(&next.sequence.to_le_bytes());
            next.digest = self.checksum.digest_parts(&[
                &next.digest,
                &self.pending[start..body],
                &self.pending[body..end],
            ]);
            if end == len {
                self.pending.extend_from_slice(&next.digest);
            } else {
                self.pending[end..end + DIGEST_BYTES].copy_from_slice(&next.digest);
            }
            start = end + DIGEST_BYTES;
        }
        next.end += self.pending.len() as u64;
        // 2026-11-30: Submit all frames and their final descriptor with one
        // flush. Recovery validates the entire chain before it uses any of
        // this batch. The previous descriptor and its prefix stay intact.
        let submitted = self
            .storage
            .write_all_at(self.committed.end, &self.pending)
            .and_then(|()| {
                self.storage.write_all_at(
                    self.next_slot * BLOCK_BYTES as u64,
                    &next.encode(&self.identity, self.checksum),
                )
            })
            .and_then(|()| self.storage.flush());
        self.pending.truncate(len);
        submitted?;
        self.committed = next;
        self.next_slot = 1 - self.next_slot;
        if self.pending.capacity() > FRAME_LIMIT {
            self.pending = IoBuffer::new();
        } else {
            self.pending.clear();
        }
        self.frame_start = 0;
        self.last_write = None;
        Ok(next.sequence)
    }

    /// Replay into a fresh checkpoint target. Retaining the log here lets
    /// the generation owner retry without altering its active checkpoint.
    pub fn replay(
        &mut self,
        apply: impl FnMut(Mutation<'_>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if scan(&mut self.storage, self.committed, self.checksum, apply, |_| {})? {
            Ok(())
        } else {
            Err(Errno::EIO)
        }
    }
}

pub(crate) fn apply_live_mutation(
    namespace: &mut KifsNamespace<impl PositionedStorage>,
    mutation: Mutation<'_>,
) -> Result<(), Errno> {
    namespace.prepare_journal_metadata(mutation)?;
    match mutation {
        Mutation::Write {
            inode,
            offset,
            bytes,
            time,
        } => namespace.write_journaled(inode, offset, bytes, time),
        Mutation::Rename { from, to, time } => namespace.rename(from, to, false, false, time),
        Mutation::Truncate { inode, size, time } => namespace.truncate_file(inode, size, time),
        Mutation::Unlink { parent, name, time } => {
            namespace.remove_journaled_name(parent, name, false, false, time).map(|_| ())
        }
        Mutation::Create {
            parent,
            name,
            record,
            symlink,
        } => namespace.create(parent, name, record, symlink).map(|_| ()),
        Mutation::Link {
            inode,
            parent,
            name,
            time,
        } => namespace.link(inode, parent, name, time),
        Mutation::SetInode { inode, record } => namespace.update_inode(inode, |current| {
            if current.mode & S_IFMT != record.mode & S_IFMT
                || current.size != record.size
                || current.data_blocks != record.data_blocks
                || current.parent != record.parent
                || current.links != record.links
                || current.device != record.device
            {
                return Err(Errno::EIO);
            }
            *current = record;
            Ok(())
        }),
        Mutation::ReplaceName {
            from,
            to,
            target_pinned,
            time,
        } => namespace.rename(from, to, true, target_pinned, time),
        Mutation::RemoveName {
            parent,
            name,
            directory,
            pinned,
            time,
        } => namespace
            .remove_journaled_name(parent, name, directory, pinned, time)
            .map(|_| ()),
        Mutation::Reclaim { inode } => namespace.reclaim_unlinked(inode),
    }
}

fn scan(
    storage: &mut impl PositionedStorage,
    committed: Commit,
    checksum: Checksum,
    mut apply: impl FnMut(Mutation<'_>) -> Result<(), Errno>,
    mut verified: impl FnMut(Commit),
) -> Result<bool, Errno> {
    if !(DATA_START..=JOURNAL_LIMIT).contains(&committed.end) {
        return Ok(false);
    }
    let mut seen = Commit::EMPTY;
    verified(seen);
    let mut undecodable = false;
    let mut window = ScanWindow::default();
    while seen.end < committed.end {
        let remaining = committed.end - seen.end;
        if remaining < (FRAME_HEADER + DIGEST_BYTES) as u64 {
            return Ok(false);
        }
        let header = window.prefix(storage, seen.end, remaining, FRAME_HEADER)?;
        let sequence = read_u64(header);
        let len = read_u32(&header[8..]) as usize;
        if sequence != seen.sequence + 1
            || sequence > committed.sequence
            || header[12..] != [0; 4]
            || len == 0
            || len > FRAME_BODY_LIMIT
        {
            return Ok(false);
        }
        let frame = FRAME_HEADER + DIGEST_BYTES + len;
        if frame as u64 > remaining {
            return Ok(false);
        }
        let bytes = window.prefix(storage, seen.end, remaining, frame)?;
        let (header, body) = bytes.split_at(FRAME_HEADER);
        let digest = checksum.digest_parts(&[&seen.digest, header, &body[..len]]);
        if digest[..] != body[len..] {
            return Ok(false);
        }
        let mut bytes = &body[..len];
        while !undecodable && !bytes.is_empty() {
            let Some((mutation, rest)) = decode_record(bytes) else {
                undecodable = true;
                break;
            };
            apply(mutation)?;
            bytes = rest;
        }
        window.consumed += frame;
        seen = Commit {
            sequence,
            end: seen.end + frame as u64,
            digest,
        };
        if !undecodable {
            verified(seen);
        }
    }
    // 2026-12-02: A complete chain matching its descriptor may contain a
    // record this reader cannot apply. Refuse to mount rather than fall
    // back to an older commit and allow writes over the intact one.
    if seen == committed && undecodable {
        return Err(Errno::EIO);
    }
    Ok(seen == committed)
}

#[derive(Default)]
struct ScanWindow {
    bytes: IoBuffer<u8>,
    consumed: usize,
}

impl ScanWindow {
    fn prefix(
        &mut self,
        storage: &mut impl PositionedStorage,
        start: u64,
        remaining: u64,
        needed: usize,
    ) -> Result<&[u8], Errno> {
        let available = self.bytes.len() - self.consumed;
        if available < needed {
            self.bytes.copy_within(self.consumed.., 0);
            self.bytes.truncate(available);
            self.consumed = 0;

            // 2026-12-01: Small syncs can leave many short frames. Read
            // them together using the host's ordinary 64 KiB staging
            // window. Keep an incomplete frame prefix and read only the
            // missing suffix. Never extend a read past this commit.
            let mut size = needed.max(SCAN_READ_AHEAD).min(remaining as usize);
            if self.bytes.try_reserve_exact(size - available).is_err() {
                size = needed;
                self.bytes.try_reserve_exact(needed - available)?;
            }
            self.bytes.resize(size, 0);
            storage.read_exact_at(start + available as u64, &mut self.bytes[available..])?;
        }
        Ok(&self.bytes[self.consumed..self.consumed + needed])
    }
}

fn record_header(kind: u8, len: usize, time: Timestamp) -> [u8; RECORD_HEADER] {
    let mut header = [0; RECORD_HEADER];
    header[0] = kind;
    header[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    header[8..16].copy_from_slice(&time.seconds.to_le_bytes());
    header[16..].copy_from_slice(&time.nanoseconds.to_le_bytes());
    header
}

fn decode_record(bytes: &[u8]) -> Option<(Mutation<'_>, &[u8])> {
    let header = bytes.get(..RECORD_HEADER)?;
    if header[1..4] != [0; 3] {
        return None;
    }
    let len = read_u32(&header[4..]) as usize;
    let (value, rest) = bytes[RECORD_HEADER..].split_at_checked(len)?;
    let time = Timestamp {
        seconds: read_u64(&header[8..]),
        nanoseconds: read_u32(&header[16..]),
    };
    let mutation = match header[0] {
        1 if value.len() >= 16 => {
            let (inode, offset, bytes) = (read_u64(value), read_u64(&value[8..]), &value[16..]);
            check_write(inode, offset, bytes, time).ok()?;
            Mutation::Write {
                inode,
                offset,
                bytes,
                time,
            }
        }
        kind @ (2 | 8) if value.len() >= 18 + usize::from(kind == 8) => {
            let len = u16::from_le_bytes(value[16..18].try_into().unwrap()) as usize;
            let (old, new) = value[18 + usize::from(kind == 8)..].split_at_checked(len)?;
            let (from, to) = ((read_u64(value), old), (read_u64(&value[8..]), new));
            check_rename(from, to, time).ok()?;
            if kind == 2 {
                Mutation::Rename { from, to, time }
            } else {
                if value[18] > 1 {
                    return None;
                }
                Mutation::ReplaceName {
                    from,
                    to,
                    target_pinned: value[18] == 1,
                    time,
                }
            }
        }
        3 if value.len() == 16 => {
            let (inode, size) = (read_u64(value), read_u64(&value[8..]));
            check_truncate(inode, size, time).ok()?;
            Mutation::Truncate { inode, size, time }
        }
        4 if value.len() > 8 => {
            let (parent, name) = (read_u64(value), &value[8..]);
            check_unlink(parent, name, time).ok()?;
            Mutation::Unlink { parent, name, time }
        }
        5 if value.len() > 10 + INODE_BYTES => {
            let parent = read_u64(value);
            let name_len = u16::from_le_bytes(value[8..10].try_into().unwrap()) as usize;
            let record =
                InodeRecord::decode(value[10..10 + INODE_BYTES].try_into().unwrap()).ok()?;
            if record.changed != time {
                return None;
            }
            let (name, target) = value[10 + INODE_BYTES..].split_at_checked(name_len)?;
            let symlink = (record.mode & S_IFMT == S_IFLNK).then_some(target);
            let (normalized, expected_target) =
                create_record(parent, name, record, symlink).ok()?;
            if normalized != record || expected_target != target {
                return None;
            }
            Mutation::Create {
                parent,
                name,
                record,
                symlink,
            }
        }
        6 if value.len() > 16 => {
            let (inode, parent, name) = (read_u64(value), read_u64(&value[8..]), &value[16..]);
            if inode == 0 {
                return None;
            }
            check_unlink(parent, name, time).ok()?;
            Mutation::Link {
                inode,
                parent,
                name,
                time,
            }
        }
        7 if value.len() == 8 + INODE_BYTES => {
            let inode = read_u64(value);
            let record = InodeRecord::decode(value[8..].try_into().unwrap()).ok()?;
            if inode == 0 || record.changed != time {
                return None;
            }
            Mutation::SetInode { inode, record }
        }
        9 if value.len() > 9 && value[8] & !3 == 0 => {
            let (parent, name) = (read_u64(value), &value[9..]);
            check_unlink(parent, name, time).ok()?;
            Mutation::RemoveName {
                parent,
                name,
                directory: value[8] & 1 != 0,
                pinned: value[8] & 2 != 0,
                time,
            }
        }
        10 if value.len() == 8 && time.seconds == 0 && time.nanoseconds == 0 => {
            let inode = read_u64(value);
            if inode == 0 {
                return None;
            }
            Mutation::Reclaim { inode }
        }
        _ => return None,
    };
    Some((mutation, rest))
}

fn check_write(inode: u64, offset: u64, bytes: &[u8], time: Timestamp) -> Result<(), Errno> {
    if inode == 0 || bytes.is_empty() || time.nanoseconds >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    offset
        .checked_add(bytes.len() as u64)
        .filter(|&end| end <= i64::MAX as u64)
        .map(|_| ())
        .ok_or(Errno::EFBIG)
}

fn check_rename(from: (u64, &[u8]), to: (u64, &[u8]), time: Timestamp) -> Result<(), Errno> {
    if time.nanoseconds >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    validate_dirent_name(from.0, from.1)?;
    validate_dirent_name(to.0, to.1)
}

fn check_truncate(inode: u64, size: u64, time: Timestamp) -> Result<(), Errno> {
    if inode == 0 || time.nanoseconds >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    if size > i64::MAX as u64 {
        return Err(Errno::EFBIG);
    }
    Ok(())
}

fn check_unlink(parent: u64, name: &[u8], time: Timestamp) -> Result<(), Errno> {
    if time.nanoseconds >= 1_000_000_000 {
        return Err(Errno::EINVAL);
    }
    validate_dirent_name(parent, name)
}

fn create_record<'a>(
    parent: u64,
    name: &[u8],
    mut record: InodeRecord,
    symlink: Option<&'a [u8]>,
) -> Result<(InodeRecord, &'a [u8]), Errno> {
    validate_dirent_name(parent, name)?;
    let kind = record.mode & S_IFMT;
    if (kind == S_IFLNK) != symlink.is_some()
        || symlink.is_some_and(|target| target.is_empty() || target.contains(&0))
    {
        return Err(Errno::EINVAL);
    }
    // 2026-11-30: Store the inode shape created by KIFS. The allocator
    // replays from the same frozen namespace, so inode numbers stay stable.
    record.links = if kind == S_IFDIR { 2 } else { 1 };
    record.parent = if kind == S_IFDIR { parent } else { 0 };
    record.size = symlink.map_or(0, |target| target.len() as u64);
    record.data_blocks = 0;
    Ok((record, symlink.unwrap_or_default()))
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}
