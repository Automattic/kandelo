use runtime_core::kifs_v3::redo_journal::{Mutation, RedoJournal, checkpoint_identity};
use runtime_core::kifs_v3::{
    BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, InodeRecord, KifsNamespace, KifsVolume, ROOT_INODE,
    Timestamp,
};
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::{fs_changes, rootfs};
use std::sync::{Arc, Mutex};
use wasm_posix_shared::{
    Errno,
    flags::{O_CREAT, O_RDWR},
    mode::S_IFREG,
};

const BASE: [u8; 32] = [57; 32];
const TARGET: [u8; 32] = [58; 32];
const LOG: [u8; 32] = [83; 32];
const TIME: Timestamp = Timestamp {
    seconds: 301,
    nanoseconds: 7,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edge {
    Write(u64),
    Flush,
}

#[derive(Default)]
struct Disk {
    live: Vec<u8>,
    durable: Vec<u8>,
    operations: Vec<Edge>,
    fail: Option<(usize, Errno)>,
    reads: Vec<(u64, usize)>,
    fail_read: Option<u64>,
    fail_read_index: Option<usize>,
}

#[derive(Clone, Default)]
struct Storage(Arc<Mutex<Disk>>);

impl Storage {
    fn image(&self) -> Vec<u8> {
        self.0.lock().unwrap().durable.clone()
    }

    fn from_image(image: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Disk {
            live: image.clone(),
            durable: image,
            ..Disk::default()
        })))
    }

    fn operations(&self) -> Vec<Edge> {
        self.0.lock().unwrap().operations.clone()
    }

    fn fail(&self, after: usize, error: Errno) {
        let mut disk = self.0.lock().unwrap();
        disk.fail = Some((disk.operations.len() + after, error));
    }

    fn take_reads(&self) -> Vec<(u64, usize)> {
        std::mem::take(&mut self.0.lock().unwrap().reads)
    }
}

impl PositionedStorage for Storage {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.lock().unwrap().live.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        let index = disk.reads.len();
        disk.reads.push((offset, output.len()));
        if disk.fail_read == Some(offset) || disk.fail_read_index == Some(index) {
            disk.fail_read = None;
            disk.fail_read_index = None;
            return Err(Errno::EINTR);
        }
        output.copy_from_slice(
            disk.live
                .get(offset as usize..offset as usize + output.len())
                .ok_or(Errno::EIO)?,
        );
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        let fault = disk
            .fail
            .filter(|(after, _)| *after == disk.operations.len());
        disk.operations.push(Edge::Write(offset));
        let count = fault.map_or(bytes.len(), |_| bytes.len().min(73));
        let start = offset as usize;
        let end = start + count;
        if end > disk.live.len() {
            disk.live.resize(end, 0);
        }
        disk.live[start..end].copy_from_slice(&bytes[..count]);
        if let Some((_, error)) = fault {
            if end > disk.durable.len() {
                disk.durable.resize(end, 0);
            }
            disk.durable[start..end].copy_from_slice(&bytes[..count]);
            return Err(error);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        let fault = disk
            .fail
            .filter(|(after, _)| *after == disk.operations.len());
        disk.operations.push(Edge::Flush);
        if let Some((_, error)) = fault {
            return Err(error);
        }
        disk.durable = disk.live.clone();
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.0.lock().unwrap().live.resize(len as usize, 0);
        Ok(())
    }
}

#[derive(Clone, Default)]
struct Slot(Arc<Mutex<Option<Storage>>>);

impl Slot {
    fn point_at(&self, storage: Option<Storage>) {
        *self.0.lock().unwrap() = storage;
    }

    fn storage(&self) -> Result<Storage, Errno> {
        self.0.lock().unwrap().clone().ok_or(Errno::EBADF)
    }
}

impl PositionedStorage for Slot {
    fn len(&mut self) -> Result<u64, Errno> {
        self.storage()?.len()
    }

    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Errno> {
        self.storage()?.read_exact_at(offset, output)
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.storage()?.write_all_at(offset, bytes)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.storage()?.flush()
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.storage()?.truncate(len)
    }
}

#[derive(Clone)]
struct QuotaStorage {
    target: Slot,
    competing_file: Storage,
    capacity: u64,
}

impl QuotaStorage {
    fn admit_end(&mut self, end: u64) -> Result<(), Errno> {
        // Shrinking or overwriting existing bytes does not need new space.
        if end > self.target.len()? && end > self.capacity.saturating_sub(self.competing_file.len()?) {
            return Err(Errno::ENOSPC);
        }
        Ok(())
    }
}

impl PositionedStorage for QuotaStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        self.target.len()
    }

    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Errno> {
        self.target.read_exact_at(offset, output)
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let end = offset.checked_add(bytes.len() as u64).ok_or(Errno::EIO)?;
        self.admit_end(end)?;
        self.target.write_all_at(offset, bytes)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        self.target.flush()
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.admit_end(len)?;
        self.target.truncate(len)
    }
}

fn write(inode: u64, offset: u64, bytes: &[u8]) -> Mutation<'_> {
    Mutation::Write {
        inode,
        offset,
        bytes,
        time: TIME,
    }
}

fn rename<'a>(from: &'a [u8], to: &'a [u8]) -> Mutation<'a> {
    Mutation::Rename {
        from: (ROOT_INODE, from),
        to: (ROOT_INODE, to),
        time: TIME,
    }
}

#[test]
fn crc_creation_keeps_standalone_sha_journals_writable() {
    use sha2::{Digest, Sha256};

    let crc = Storage::default();
    RedoJournal::create(crc.clone(), LOG).unwrap();
    let crc_image = crc.image();
    assert_eq!(&crc_image[..8], b"KIFSWAL\x02");

    // Rebuild an empty descriptor in the previous format using standard SHA-256.
    let mut sha_image = crc_image.clone();
    for offset in [0, BLOCK_BYTES] {
        sha_image[offset + 7] = 1;
        let digest = Sha256::digest(&sha_image[offset..offset + 88]);
        sha_image[offset + 88..offset + 120].copy_from_slice(&digest);
    }
    let mut mixed = sha_image.clone();
    mixed[..BLOCK_BYTES].copy_from_slice(&crc_image[..BLOCK_BYTES]);
    assert!(matches!(RedoJournal::open(Storage::from_image(mixed), LOG), Err(Errno::EIO)));

    // One intact legacy replica must still be sufficient to recover and append.
    sha_image[7] = 0;
    let sha = Storage::from_image(sha_image);
    let mut journal = RedoJournal::open(sha.clone(), LOG).unwrap();
    let edit = write(7, 3, b"legacy");
    journal.stage(edit).unwrap();
    assert_eq!(journal.sync(), Ok(1));
    assert_eq!(&sha.image()[..8], b"KIFSWAL\x01");
    let mut reopened = RedoJournal::open(sha, LOG).unwrap();
    let mut edits = 0;
    reopened.replay(|observed| {
        assert_eq!(observed, edit);
        edits += 1;
        Ok(())
    }).unwrap();
    assert_eq!(edits, 1);
}

#[test]
fn journal_coalesces_ranges_on_each_side_of_namespace_edits() {
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    let initial_operations = storage.operations();
    let later = Timestamp { seconds: 302, nanoseconds: 17 };
    journal.stage(write(7, 50, b"hello")).unwrap();
    journal.stage(Mutation::Write { inode: 7, offset: 53, bytes: b"LO!", time: later }).unwrap();
    journal.stage(rename(b"first", b"second")).unwrap();
    journal.stage(write(7, 56, b" again")).unwrap();
    assert_eq!(storage.operations(), initial_operations);
    assert_eq!(journal.sync(), Ok(1));
    assert_eq!(
        &storage.operations()[initial_operations.len()..],
        &[
            Edge::Write((2 * BLOCK_BYTES) as u64),
            Edge::Write(0),
            Edge::Flush
        ],
    );
    let mut reopened = RedoJournal::open(Storage::from_image(storage.image()), LOG).unwrap();
    let expected = [
        Mutation::Write { inode: 7, offset: 50, bytes: b"helLO!", time: later },
        rename(b"first", b"second"),
        write(7, 56, b" again"),
    ];
    let mut next = expected.iter();
    reopened
        .replay(|mutation| {
            assert_eq!(&mutation, next.next().unwrap());
            Ok(())
        })
        .unwrap();
    assert!(next.next().is_none());
    assert!(matches!(
        RedoJournal::open(Storage::from_image(storage.image()), BASE),
        Err(Errno::EIO)
    ));
}

#[test]
fn journal_sync_retries_without_discarding_dirty_ranges() {
    for step in 0..3 {
        let storage = Storage::default();
        let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
        let old = [b'a'; 200];
        let new = [b'b'; 200];
        journal.stage(write(7, 0, &old)).unwrap();
        assert_eq!(journal.sync(), Ok(1));
        journal.stage(write(7, 0, &new)).unwrap();
        storage.fail(step, Errno::ENOSPC);
        assert_eq!(journal.sync(), Err(Errno::ENOSPC));
        let mut reopened = RedoJournal::open(Storage::from_image(storage.image()), LOG).unwrap();
        let mut count = 0;
        reopened
            .replay(|mutation| {
                count += 1;
                assert_eq!(mutation, write(7, 0, &old));
                Ok(())
            })
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(journal.sync(), Ok(2));
        let mut reopened = RedoJournal::open(Storage::from_image(storage.image()), LOG).unwrap();
        let mut count = 0;
        reopened
            .replay(|mutation| {
                count += 1;
                assert_eq!(mutation, write(7, 0, if count == 1 { &old } else { &new }));
                Ok(())
            })
            .unwrap();
        assert_eq!(count, 2);
    }
}

#[test]
fn incomplete_new_frame_retains_the_previous_committed_descriptor() {
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    journal.stage(write(7, 0, b"a")).unwrap();
    assert_eq!(journal.sync(), Ok(1));
    let earlier = storage.image();
    journal.stage(write(7, 1, b"b")).unwrap();
    assert_eq!(journal.sync(), Ok(2));
    let later = storage.image();
    for kept in [0, 17, later.len() - earlier.len() - 1] {
        let mut torn = earlier.clone();
        torn[BLOCK_BYTES..2 * BLOCK_BYTES].copy_from_slice(&later[BLOCK_BYTES..2 * BLOCK_BYTES]);
        let old_end = torn.len();
        torn.extend_from_slice(&later[old_end..old_end + kept]);
        torn.resize(later.len(), 0);
        let mut recovered = RedoJournal::open(Storage::from_image(torn), LOG).unwrap();
        assert_eq!(recovered.sync(), Ok(1));
    }
    let mut recovered = RedoJournal::open(Storage::from_image(later), LOG).unwrap();
    assert_eq!(recovered.sync(), Ok(2));
}

#[test]
fn torn_successor_reuses_only_an_exact_verified_commit_prefix() {
    const COMMITS: u64 = 12;
    const PAYLOAD: usize = 128 * 1024;
    let build_prefix = |value| {
        let storage = Storage::default();
        let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
        let bytes = vec![value; PAYLOAD];
        for sequence in 1..=COMMITS {
            journal.stage(write(7, 0, &bytes)).unwrap();
            assert_eq!(journal.sync(), Ok(sequence));
        }
        (storage, journal)
    };
    let (storage, mut journal) = build_prefix(0x52);
    let earlier = storage.image();
    journal.stage(write(7, 6, b"torn")).unwrap();
    assert_eq!(journal.sync(), Ok(COMMITS + 1));
    let latest = storage.image();
    let mut torn = latest.clone();
    *torn.last_mut().unwrap() ^= 1;

    let recovery = Storage::from_image(torn.clone());
    let mut recovered = RedoJournal::open(recovery.clone(), LOG).unwrap();
    let reads = recovery.take_reads();
    let scanned_bytes: usize = reads[2..].iter().map(|&(_, bytes)| bytes).sum();
    // 2026-12-02: The intact prefix and the torn suffix are read once
    // during selection. A second scan would restart at DATA_START.
    assert_eq!(reads.len(), 2 + 2 * COMMITS as usize + 1);
    assert_eq!(scanned_bytes, latest.len() - 2 * BLOCK_BYTES);
    assert_eq!(recovered.sync(), Ok(COMMITS));
    assert!(recovery.operations().is_empty());
    assert_eq!(recovery.image(), torn);

    // A storage interruption after the older frame matched is still an
    // error. Only an invalid newer commit permits the fallback.
    let interrupted = Storage::from_image(torn.clone());
    interrupted.0.lock().unwrap().fail_read_index = Some(reads.len() - 1);
    assert!(matches!(RedoJournal::open(interrupted.clone(), LOG), Err(Errno::EINTR)));
    assert_eq!(interrupted.take_reads(), reads);
    assert!(RedoJournal::open(interrupted, LOG).is_ok());

    // A checksum-valid descriptor from a different log prefix has the same
    // sequence and length. Its frame digest must also match to fall back.
    let (other, _) = build_prefix(0x53);
    let slot = ((COMMITS - 1) % 2) as usize * BLOCK_BYTES;
    let mut wrong_descriptor = torn;
    wrong_descriptor[slot..slot + BLOCK_BYTES]
        .copy_from_slice(&other.image()[slot..slot + BLOCK_BYTES]);
    assert!(matches!(
        RedoJournal::open(Storage::from_image(wrong_descriptor), LOG),
        Err(Errno::EIO)
    ));

    recovered.stage(write(7, 6, b"retry")).unwrap();
    assert_eq!(recovered.sync(), Ok(COMMITS + 1));
    assert_eq!(recovery.operations()[0], Edge::Write(earlier.len() as u64));
    let mut reopened = RedoJournal::open(Storage::from_image(recovery.image()), LOG).unwrap();
    let bytes = vec![0x52; PAYLOAD];
    let expected = write(7, 0, &bytes);
    let mut records = 0;
    reopened.replay(|mutation| {
        if records < COMMITS {
            assert_eq!(mutation, expected);
        } else {
            assert_eq!(mutation, write(7, 6, b"retry"));
        }
        records += 1;
        Ok(())
    }).unwrap();
    assert_eq!(records, COMMITS + 1);
}

#[test]
fn complete_undecodable_commit_is_not_a_torn_successor() {
    use sha2::{Digest, Sha256};

    let initial = Storage::default();
    RedoJournal::create(initial.clone(), LOG).unwrap();
    let mut sha_image = initial.image();
    for offset in [0, BLOCK_BYTES] {
        sha_image[offset + 7] = 1;
        let digest = Sha256::digest(&sha_image[offset..offset + 88]);
        sha_image[offset + 88..offset + 120].copy_from_slice(&digest);
    }

    let storage = Storage::from_image(sha_image);
    let mut journal = RedoJournal::open(storage.clone(), LOG).unwrap();
    journal.stage(write(7, 0, b"prior")).unwrap();
    assert_eq!(journal.sync(), Ok(1));
    let predecessor = storage.image();
    journal.stage(write(7, 0, b"newer")).unwrap();
    assert_eq!(journal.sync(), Ok(2));

    let mut media = storage.image();
    let successor = predecessor.len();
    let footer = media.len() - 32;
    // 2026-12-02: Model a complete extension using an unknown operation
    // in a known envelope. Bind its bytes to both checksums so it cannot
    // be mistaken for a partially written frame.
    media[successor + 16] = 0x7f;
    let mut hash = Sha256::new();
    hash.update(&predecessor[predecessor.len() - 32..]);
    hash.update(&media[successor..footer]);
    let digest = hash.finalize();
    media[footer..].copy_from_slice(&digest);
    let slot = BLOCK_BYTES;
    media[slot + 56..slot + 88].copy_from_slice(&digest);
    let descriptor = Sha256::digest(&media[slot..slot + 88]);
    media[slot + 88..slot + 120].copy_from_slice(&descriptor);

    let complete = Storage::from_image(media.clone());
    assert!(matches!(RedoJournal::open(complete.clone(), LOG), Err(Errno::EIO)));
    assert!(complete.operations().is_empty());
    assert_eq!(complete.image(), media);


    // A locally valid frame is insufficient when the selected descriptor
    // does not name it. Recovery can still choose the prior commit.
    let mut unrelated = media.clone();
    unrelated[slot + 56] ^= 1;
    let descriptor = Sha256::digest(&unrelated[slot..slot + 88]);
    unrelated[slot + 88..slot + 120].copy_from_slice(&descriptor);
    let mut recovered = RedoJournal::open(Storage::from_image(unrelated), LOG).unwrap();
    assert_eq!(recovered.sync(), Ok(1));

    // A frame whose bytes now disagree with the descriptor remains torn.
    // Returning the previous acknowledged commit is safe in this model.
    let mut torn = media;
    torn[footer] ^= 1;
    let mut recovered = RedoJournal::open(Storage::from_image(torn), LOG).unwrap();
    assert_eq!(recovered.sync(), Ok(1));
}

#[test]
fn recovery_reads_short_frames_in_bounded_windows_and_retries_interruption() {
    const COUNT: u64 = 700;
    const DATA_START: u64 = 2 * BLOCK_BYTES as u64;
    const WINDOW: usize = 64 * 1024;
    // 2026-12-01: A 127-byte frame puts four header bytes at the end
    // of the first window. Recovery must keep that prefix on refill.
    const PAYLOAD: usize = 43;
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    for index in 0..COUNT {
        journal
            .stage(write(7, index * PAYLOAD as u64, &[index as u8; PAYLOAD]))
            .unwrap();
        journal.sync().unwrap();
    }
    let image = storage.image();
    let tail = image.len() - DATA_START as usize - WINDOW;
    let storage = Storage::from_image(image);
    let mut recovered = RedoJournal::open(storage.clone(), LOG).unwrap();
    let reads = [(DATA_START, WINDOW), (DATA_START + WINDOW as u64, tail)];
    let open_reads = storage.take_reads();
    assert_eq!(open_reads.len(), 4);
    assert_eq!(open_reads[2..], reads);

    storage.0.lock().unwrap().fail_read = Some(DATA_START + WINDOW as u64);
    assert_eq!(recovered.replay(|_| Ok(())), Err(Errno::EINTR));
    assert_eq!(storage.take_reads(), reads);

    let mut index = 0;
    recovered
        .replay(|mutation| {
            assert_eq!(mutation, write(7, index * PAYLOAD as u64, &[index as u8; PAYLOAD]));
            index += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(index, COUNT);
    assert_eq!(recovered.sync(), Ok(COUNT));
    assert_eq!(storage.take_reads(), reads);
}

#[test]
fn several_frames_publish_together_or_recover_the_previous_commit() {
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    journal.stage(write(7, 0, b"original")).unwrap();
    journal.sync().unwrap();
    let before = storage.image();
    let operations = storage.operations().len();

    let bytes = vec![b'x'; 240 * 1024];
    let split = bytes.len() as u64;
    journal.stage(write(7, 0, &bytes)).unwrap();
    journal.stage(rename(b"first", b"second")).unwrap();
    journal.stage(write(7, split, &bytes)).unwrap();
    journal.stage(write(7, 2 * split, &bytes)).unwrap();
    assert_eq!(storage.operations().len(), operations);
    assert_eq!(journal.sync(), Ok(4));
    assert_eq!(
        &storage.operations()[operations..],
        &[
            Edge::Write(before.len() as u64),
            Edge::Write(BLOCK_BYTES as u64),
            Edge::Flush
        ]
    );
    let after = storage.image();
    for retained in [0, bytes.len() + 256, after.len() - before.len() - 1] {
        // The descriptor can reach storage even if the second or third frame tears.
        let mut torn = after.clone();
        torn[before.len() + retained..].fill(0);
        let mut recovered = RedoJournal::open(Storage::from_image(torn), LOG).unwrap();
        let mut records = 0;
        recovered
            .replay(|mutation| {
                records += 1;
                assert_eq!(mutation, write(7, 0, b"original"));
                Ok(())
            })
            .unwrap();
        assert_eq!(records, 1);
    }
    let mut recovered = RedoJournal::open(Storage::from_image(after), LOG).unwrap();
    let expected = [
        write(7, 0, b"original"),
        write(7, 0, &bytes),
        rename(b"first", b"second"),
        write(7, split, &bytes),
        write(7, 2 * split, &bytes),
    ];
    let mut records = expected.into_iter();
    recovered
        .replay(|mutation| {
            assert_eq!(Some(mutation), records.next());
            Ok(())
        })
        .unwrap();
    assert_eq!(records.next(), None);
}

#[test]
fn failed_multi_frame_sync_preserves_open_tail_for_amendment() {
    let large = vec![0x61; 136 * 1024];
    let edited = {
        let mut bytes = large.clone();
        bytes[23..25].copy_from_slice(b"ok");
        bytes.truncate(bytes.len() - 1);
        bytes.extend_from_slice(b"end");
        bytes
    };
    let width = large.len() as u64;
    let old = write(7, 0, b"acknowledged");
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    journal.stage(old).unwrap();
    assert_eq!(journal.sync(), Ok(1));
    let acknowledged = storage.image();
    journal.stage(write(7, 0, &large)).unwrap();
    journal.stage(write(7, width, &large)).unwrap();
    storage.fail(2, Errno::EIO);
    assert_eq!(journal.sync(), Err(Errno::EIO));
    assert_eq!(storage.image(), acknowledged);
    // 2026-11-30: A failed sync must leave the last frame writable. Its
    // amended digest becomes the predecessor of the next full frame.
    let later = Timestamp { seconds: 302, nanoseconds: 17 };
    journal.stage(Mutation::Write { inode: 7, offset: width + 23, bytes: b"ok", time: later }).unwrap();
    // 2026-12-02: Cross the end of the admitted record so the amendment
    // updates both existing bytes and the newly reserved suffix.
    journal.stage(Mutation::Write { inode: 7, offset: 2 * width - 1, bytes: b"end", time: later }).unwrap();
    journal.stage(write(7, 2 * width, &large)).unwrap();
    assert_eq!(journal.sync(), Ok(4));

    let expected = [
        old,
        write(7, 0, &large),
        Mutation::Write { inode: 7, offset: width, bytes: &edited, time: later },
        write(7, 2 * width, &large),
    ];
    let clean = Storage::from_image(acknowledged);
    let mut control = RedoJournal::open(clean.clone(), LOG).unwrap();
    for record in &expected[1..] {
        control.stage(*record).unwrap();
    }
    assert_eq!(control.sync(), Ok(4));
    assert_eq!(storage.image(), clean.image());

    let mut reopened = RedoJournal::open(Storage::from_image(storage.image()), LOG).unwrap();
    let mut records = expected.into_iter();
    reopened
        .replay(|mutation| {
            assert_eq!(Some(mutation), records.next());
            Ok(())
        })
        .unwrap();
    assert!(records.next().is_none());
}

#[test]
fn split_write_coalesces_only_the_final_record_after_failed_sync() {
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    let prior = write(9, 0, b"prior");
    journal.stage(prior).unwrap();
    assert_eq!(journal.sync(), Ok(1));
    let acknowledged = storage.image();

    let offset = 3;
    let bytes = vec![b'x'; 300 * 1024];
    let end = offset + bytes.len() as u64;
    journal.stage(write(7, offset, &bytes)).unwrap();
    storage.fail(2, Errno::ENOSPC);
    assert_eq!(journal.sync(), Err(Errno::ENOSPC));
    assert_eq!(storage.image(), acknowledged);
    let mut before_retry = RedoJournal::open(Storage::from_image(acknowledged), LOG).unwrap();
    let mut saw_prior = false;
    before_retry.replay(|record| {
        assert!(!saw_prior);
        assert_eq!(record, prior);
        saw_prior = true;
        Ok(())
    }).unwrap();
    assert!(saw_prior);

    journal.stage(write(7, end - 1, b"yz")).unwrap();
    assert_eq!(journal.sync(), Ok(3));

    let mut recovered = RedoJournal::open(Storage::from_image(storage.image()), LOG).unwrap();
    let mut next = offset;
    let mut writes = 0;
    saw_prior = false;
    recovered.replay(|record| {
        if !saw_prior {
            assert_eq!(record, prior);
            saw_prior = true;
            return Ok(());
        }
        let Mutation::Write { inode, offset, bytes, time } = record else {
            panic!("unexpected journal mutation {record:?}");
        };
        assert_eq!((inode, offset, time), (7, next, TIME));
        next += bytes.len() as u64;
        writes += 1;
        if next == end + 1 {
            assert!(bytes.ends_with(b"yz"));
            assert!(bytes[..bytes.len() - 2].iter().all(|byte| *byte == b'x'));
        } else {
            assert!(bytes.iter().all(|byte| *byte == b'x'));
        }
        Ok(())
    }).unwrap();
    assert_eq!((writes, next), (2, end + 1));
}

#[test]
fn full_log_applies_backpressure_before_accepting_more_records() {
    let storage = Storage::default();
    let mut journal = RedoJournal::create(storage.clone(), LOG).unwrap();
    let oversize = vec![1; 3 * 1024 * 1024];
    assert_eq!(journal.stage(write(7, 0, &oversize)), Err(Errno::E2BIG));
    let payload = vec![2; 250 * 1024];
    let mut sequence = 0;
    while journal.stage(write(7, 0, &payload)).is_ok() {
        sequence += 1;
        assert_eq!(journal.sync(), Ok(sequence));
    }
    assert!(sequence > 1 && sequence < 20);
    assert!(storage.image().len() <= 4 * 1024 * 1024);
    assert_eq!(journal.stage(write(7, 0, &payload)), Err(Errno::EAGAIN));
    assert_eq!(journal.sync(), Ok(sequence));
}

fn base_volume(capacity: u64) -> (Storage, u64) {
    let backing = Storage::default();
    let record = InodeRecord {
        mode: S_IFREG | 0o640,
        uid: 1,
        gid: 2,
        size: 0,
        links: 1,
        parent: 0,
        device: 0,
        data_blocks: 0,
        accessed: TIME,
        modified: TIME,
        changed: TIME,
    };
    let mut ns = KifsNamespace::format(backing.clone(), capacity, BASE, TIME).unwrap();
    let inode = ns.create(ROOT_INODE, b"first", record, None).unwrap();
    ns.link(inode, ROOT_INODE, b"alias", TIME).unwrap();
    ns.link(inode, ROOT_INODE, b"retired", TIME).unwrap();
    ns.write_file(inode, 0, b"baseline", TIME).unwrap();
    (backing, inode)
}

fn mount_journal(checkpoint: &Storage, journal: &Storage, initialize: bool) {
    rootfs::mount_kifs_v3_journaled(
        Box::new(checkpoint.clone()),
        Box::new(journal.clone()),
        BASE,
        initialize,
    )
    .unwrap();
}

fn mount_journal_after_cut(checkpoint: &[u8], journal: &[u8]) {
    rootfs::reset();
    mount_journal(
        &Storage::from_image(checkpoint.to_vec()),
        &Storage::from_image(journal.to_vec()),
        false,
    );
}

fn write_mounted_file(path: &[u8], offset: i64, bytes: &[u8]) -> Result<usize, Errno> {
    let handle = rootfs::open(path, O_RDWR, 0, 0, 0)?;
    let result = rootfs::write(handle, offset, bytes, |_, _| Err(Errno::EIO));
    rootfs::release_handle(handle);
    result
}

fn read_mounted_file(path: &[u8], offset: i64, bytes: &mut [u8]) -> Result<usize, Errno> {
    rootfs::read_file_at(path, offset, bytes, |_, _| Err(Errno::EIO))
}

fn mounted_space() -> (u64, u64, u64) {
    let stat = rootfs::statfs(b"/").unwrap();
    (stat.f_blocks, stat.f_bfree, stat.f_bavail)
}

#[test]
fn buffered_first_ranges_reserve_space_and_survive_checkpoint_retry() {
    let (base, _) = base_volume(7);
    let mut namespace = KifsNamespace::open(KifsVolume::open(base.clone(), BASE).unwrap()).unwrap();
    let file = InodeRecord {
        mode: S_IFREG | 0o640, uid: 1, gid: 2, size: 0, links: 1, parent: 0, device: 0,
        data_blocks: 0, accessed: TIME, modified: TIME, changed: TIME,
    };
    let first = namespace.create(ROOT_INODE, b"delta-a", file, None).unwrap();
    let second = namespace.create(ROOT_INODE, b"delta-b", file, None).unwrap();
    namespace.create(ROOT_INODE, b"refused", file, None).unwrap();
    let later = namespace.create(ROOT_INODE, b"sealed-later", file, None).unwrap();
    namespace.write_file(later, 0, b"checkpoint", TIME).unwrap();
    namespace.link(first, ROOT_INODE, b"delta-link", TIME).unwrap();
    let source = base.image();
    let log = Storage::default();
    rootfs::mount_kifs_v3_journaled(Box::new(base.clone()), Box::new(log.clone()), BASE, true).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, 2);
    let put = |name: &[u8], offset, bytes: &[u8]| {
        rootfs::write_file_at(name, offset, bytes, 0o640, false, |_, _| Err(Errno::EIO))
    };
    let start = (2 * BLOCK_BYTES) as i64;
    assert_eq!(put(b"/delta-b", 12, b"later"), Ok(5));
    assert_eq!(put(b"/delta-link", start + 44, b"tail"), Ok(4));
    assert_eq!(put(b"/delta-a", start + 34, b"left"), Ok(4));
    assert_eq!(put(b"/refused", 0, b"unallocated"), Err(Errno::ENOSPC));
    let check = || {
        let a = rootfs::lstat(b"/delta-a").unwrap();
        let link = rootfs::lstat(b"/delta-link").unwrap();
        let b = rootfs::lstat(b"/delta-b").unwrap();
        assert_eq!((a.st_ino, a.st_nlink, a.st_size), (first, 2, (start + 48) as u64));
        assert_eq!(link.st_ino, first);
        assert_eq!((b.st_ino, b.st_size), (second, 17));
        assert_eq!(rootfs::lstat(b"/refused").unwrap().st_size, 0);
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, 0);
        let mut data = [0xff; 53];
        assert_eq!(rootfs::read_file_at(b"/delta-link", start - 5, &mut data, |_, _| Err(Errno::EIO)), Ok(53));
        let mut expected = [0; 53];
        expected[39..43].copy_from_slice(b"left");
        expected[49..].copy_from_slice(b"tail");
        assert_eq!(data, expected);
        let mut data = [0xff; 17];
        assert_eq!(rootfs::read_file_at(b"/delta-b", 0, &mut data, |_, _| Err(Errno::EIO)), Ok(17));
        assert_eq!(&data[..12], &[0; 12]);
        assert_eq!(&data[12..], b"later");
        let mut sealed = [0; 10];
        assert_eq!(rootfs::read_file_at(b"/sealed-later", 0, &mut sealed, |_, _| Err(Errno::EIO)), Ok(10));
        assert_eq!(&sealed, b"checkpoint");
    };
    check();
    rootfs::sync_persistence().unwrap();
    let synced = log.image();
    let refused = Storage::default();
    refused.fail(0, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(
            Box::new(refused), Box::new(Storage::default()), TARGET,
            |_| panic!("incomplete checkpoint activated"),
        ),
        Err(Errno::ENOSPC)
    );
    assert_eq!(base.image(), source);
    assert_eq!(log.image(), synced);
    check();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(base), Box::new(log), BASE, false).unwrap();
    check();

    let target = Storage::default();
    let target_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(target.clone()), Box::new(target_log.clone()), TARGET, |_| Ok(()),
    ).unwrap();
    check();

    // 2026-12-01: Interrupt every successor write and flush, including the
    // shared data/index window and both roots, before authority can move.
    for (at, edge) in target.operations().iter().enumerate() {
        rootfs::reset();
        let old_checkpoint = Storage::from_image(source.clone());
        let old_log = Storage::from_image(synced.clone());
        rootfs::mount_kifs_v3_journaled(
            Box::new(old_checkpoint.clone()),
            Box::new(old_log.clone()),
            BASE,
            false,
        )
        .unwrap();
        let incomplete = Storage::default();
        incomplete.fail(at, Errno::ENOSPC);
        assert_eq!(
            rootfs::rotate_kifs_v3_journal(
                Box::new(incomplete),
                Box::new(Storage::default()),
                TARGET,
                |_| panic!("incomplete checkpoint activated at {at}, {edge:?}"),
            ),
            Err(Errno::ENOSPC),
            "successor fault at {at}, {edge:?}"
        );
        assert_eq!(old_checkpoint.image(), source);
        assert_eq!(old_log.image(), synced);
        rootfs::reset();
        rootfs::mount_kifs_v3_journaled(Box::new(old_checkpoint), Box::new(old_log), BASE, false)
            .unwrap();
        check();
        let retry_checkpoint = Storage::default();
        let retry_log = Storage::default();
        rootfs::rotate_kifs_v3_journal(
            Box::new(retry_checkpoint.clone()),
            Box::new(retry_log.clone()),
            TARGET,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(retry_checkpoint.image(), target.image());
        assert_eq!(retry_log.image(), target_log.image());
    }
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(target.clone()), Box::new(target_log.clone()), TARGET, false).unwrap();
    check();
    rootfs::unlink(b"/delta-b").unwrap();
    let held = rootfs::open(b"/refused", O_RDWR, 0, 0, 0).unwrap();
    rootfs::set_now(501, 0);
    assert_eq!(rootfs::write(held, 3, b"new", |_, _| Err(Errno::EIO)), Ok(3));
    let held_inode = rootfs::fstat(held).unwrap().st_ino;
    rootfs::set_now(502, 0);
    rootfs::link(b"/refused", b"/linked").unwrap();
    assert_eq!(rootfs::fstat(held).unwrap().st_nlink, 2);
    rootfs::set_now(503, 0);
    rootfs::rename(b"/linked", b"/moved").unwrap();
    assert_eq!(rootfs::lstat(b"/moved").unwrap().st_ino, held_inode);
    assert_eq!(rootfs::fstat(held).unwrap().st_ctime_sec, 503);
    rootfs::unlink(b"/refused").unwrap();
    rootfs::unlink(b"/moved").unwrap();
    assert_eq!(rootfs::fstat(held).unwrap().st_nlink, 0);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, 0);
    let mut detached = [0xff; 6];
    assert_eq!(rootfs::read(held, 0, &mut detached, |_, _| Err(Errno::EIO)), Ok(6));
    assert_eq!(&detached, b"\0\0\0new");
    assert!(rootfs::release_handle(held));
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, 1);
    rootfs::sync_persistence().unwrap();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(target), Box::new(target_log), TARGET, false).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, 1);
    assert_eq!(rootfs::lstat(b"/moved").unwrap_err(), Errno::ENOENT);
    assert_eq!(rootfs::lstat(b"/delta-link").unwrap().st_ino, first);
    rootfs::reset();
}

#[test]
fn buffered_allocated_ranges_survive_checkpoint_retry_without_growing_the_tree() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut namespace = KifsNamespace::open(KifsVolume::open(base.clone(), BASE).unwrap()).unwrap();
    let file = InodeRecord {
        mode: S_IFREG | 0o640, uid: 1, gid: 2, size: 0, links: 1, parent: 0, device: 0,
        data_blocks: 0, accessed: TIME, modified: TIME, changed: TIME,
    };
    let sparse = namespace.create(ROOT_INODE, b"sparse", file, None).unwrap();
    let second = namespace.create(ROOT_INODE, b"second", file, None).unwrap();
    namespace.write_file(second, 0, b"second", TIME).unwrap();
    let original = base.image();
    let journal = Storage::default();
    rootfs::mount_kifs_v3_journaled(
        Box::new(base.clone()), Box::new(journal.clone()), BASE, true,
    ).unwrap();
    let free_before = rootfs::statfs(b"/").unwrap().f_bfree;
    let first_fd = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let second_fd = rootfs::open(b"/second", O_RDWR, 0, 0, 0).unwrap();
    let write = |fd, at, bytes: &[u8]| rootfs::write(fd, at, bytes, |_, _| Err(Errno::EIO));
    let edges = journal.operations();
    // 2026-11-30: Switching between allocated files must not build a
    // private tree block for each edit and exhaust the bounded live tail.
    for round in 0..1200 {
        assert_eq!(write(first_fd, 4, b"NEW!"), Ok(4), "first file, round {round}");
        assert_eq!(write(second_fd, 1, b"XY"), Ok(2), "second file, round {round}");
    }
    assert_eq!(write(first_fd, 8, b"+"), Ok(1));
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free_before);
    let sparse_fd = rootfs::open(b"/sparse", O_RDWR, 0, 0, 0).unwrap();
    assert_eq!(write(sparse_fd, 3, b"h"), Ok(1));
    assert_eq!(journal.operations(), edges);
    let verify = || {
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free_before - 1);
        for (path, expected, number, links) in [
            (b"/first".as_slice(), b"baseNEW!+".as_slice(), inode, 3),
            (b"/alias", b"baseNEW!+", inode, 3),
            (b"/sparse", b"\0\0\0h", sparse, 1),
            (b"/second", b"sXYond", second, 1),
        ] {
            let mut data = [0xff; 16];
            let stat = rootfs::lstat(path).unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (number, links, expected.len() as u64));
            assert_eq!(
                rootfs::read_file_at(path, 0, &mut data, |_, _| Err(Errno::EIO)),
                Ok(expected.len())
            );
            assert_eq!(&data[..expected.len()], expected);
        }
    };
    verify();
    rootfs::sync_persistence().unwrap();
    let committed = journal.image();
    let refused = Storage::default();
    refused.fail(0, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(
            Box::new(refused), Box::new(Storage::default()), TARGET,
            |_| panic!("incomplete checkpoint activated"),
        ),
        Err(Errno::ENOSPC)
    );
    assert_eq!((base.image(), journal.image()), (original, committed));
    verify();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(base), Box::new(journal), BASE, false).unwrap();
    verify();
    let target = Storage::default();
    let target_journal = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(target.clone()), Box::new(target_journal.clone()), TARGET, |_| Ok(()),
    ).unwrap();
    verify();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(target), Box::new(target_journal), TARGET, false).unwrap();
    verify();
    rootfs::reset();
}

#[test]
fn disjoint_buffered_edits_preserve_base_bytes_through_recovery_and_rotation() {
    let (base, first) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut namespace = KifsNamespace::open(KifsVolume::open(base.clone(), BASE).unwrap()).unwrap();
    let source = namespace.inode(first).unwrap().unwrap();
    let second = namespace.create(ROOT_INODE, b"second", InodeRecord {
        size: 0, links: 1, data_blocks: 0, ..source
    }, None).unwrap();
    let contents: [u8; BLOCK_BYTES] = std::array::from_fn(|index| ((index % 251) + 1) as u8);
    let other = contents.map(|byte| byte.wrapping_add(3));
    namespace.write_file(first, 0, &contents, TIME).unwrap();
    namespace.write_file(second, 0, &other, TIME).unwrap();
    let frozen = base.image();
    let first_block = frozen.windows(contents.len()).rposition(|bytes| bytes == contents).unwrap() as u64;

    let log = Storage::default();
    rootfs::mount_kifs_v3_journaled(Box::new(base.clone()), Box::new(log.clone()), BASE, true).unwrap();
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    let first_fd = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let second_fd = rootfs::open(b"/second", O_RDWR, 0, 0, 0).unwrap();
    let write = |fd, offset: usize, byte| rootfs::write(fd, offset as i64, &[byte], |_, _| Err(Errno::EIO));
    let mut expected = [contents, other];
    let initial_edges = log.operations();
    assert_eq!(write(first_fd, 96, 201), Ok(1));
    expected[0][96] = 201;
    // The aligned window already owns the verified bytes between the edits.
    base.take_reads();
    assert_eq!(write(first_fd, 16, 202), Ok(1));
    expected[0][16] = 202;
    assert!(!base.take_reads().iter().any(|&(at, _)| at == first_block));
    let mut before_sync = [0; BLOCK_BYTES];
    assert_eq!(rootfs::read(first_fd, 0, &mut before_sync, |_, _| Err(Errno::EIO)), Ok(BLOCK_BYTES));
    assert_eq!(before_sync, expected[0]);
    for round in 0..4000 {
        let at = [96, 16, 54, 126][round % 4];
        for (slot, fd) in [first_fd, second_fd].into_iter().enumerate() {
            let byte = (round + slot) as u8;
            assert_eq!(write(fd, at, byte), Ok(1), "file {slot}, round {round}");
            expected[slot][at] = byte;
        }
    }
    assert_eq!(log.operations(), initial_edges);
    let verify = || {
        for (slot, (path, number, links)) in [(b"/alias".as_slice(), first, 3), (b"/second", second, 1)].into_iter().enumerate() {
            let stat = rootfs::lstat(path).unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (number, links, BLOCK_BYTES as u64));
            let mut bytes = [0; BLOCK_BYTES];
            assert_eq!(rootfs::read_file_at(path, 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(BLOCK_BYTES));
            assert_eq!(bytes, expected[slot]);
        }
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    };
    verify();
    rootfs::sync_persistence().unwrap();
    let committed = log.image();
    let refused = Storage::default();
    refused.fail(0, Errno::ENOSPC);
    assert_eq!(rootfs::rotate_kifs_v3_journal(Box::new(refused), Box::new(Storage::default()), TARGET,
        |_| panic!("incomplete checkpoint activated")), Err(Errno::ENOSPC));
    assert_eq!((base.image(), log.image()), (frozen, committed));
    verify();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(base), Box::new(log), BASE, false).unwrap();
    verify();
    let target = Storage::default();
    let target_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(Box::new(target.clone()), Box::new(target_log.clone()), TARGET, |_| Ok(())).unwrap();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(target), Box::new(target_log), TARGET, false).unwrap();
    verify();
    rootfs::reset();
}

#[test]
fn disjoint_journal_extensions_preserve_verified_gaps_across_syncs() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let open_base = || KifsVolume::open(base.clone(), BASE).unwrap();
    let mut initial = KifsNamespace::open(open_base()).unwrap();
    let bytes: [u8; BLOCK_BYTES] = std::array::from_fn(|index| (index % 251 + 1) as u8);
    initial.write_file(inode, 0, &bytes, TIME).unwrap();
    let log = Storage::default();
    mount_journal(&base, &log, true);
    assert_eq!(write_mounted_file(b"/alias", 96, b"x"), Ok(1));
    rootfs::sync_persistence().unwrap();

    assert_eq!(write_mounted_file(b"/first", 16, b"y"), Ok(1));
    log.fail(1, Errno::ENOSPC);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
    let mut live = [0; BLOCK_BYTES];
    assert_eq!(read_mounted_file(b"/alias", 0, &mut live), Ok(BLOCK_BYTES));
    assert_eq!(live[16], b'y');
    // 2026-12-02: Keep the bytes from the failed acknowledgement so the
    // same live mount can retry before the test reopens each disk image.
    let cut = log.image();
    rootfs::sync_persistence().unwrap();
    assert_eq!(write_mounted_file(b"/alias", 126, b"z"), Ok(1));
    rootfs::sync_persistence().unwrap();
    let space = mounted_space();

    let mut expected = bytes;
    expected[96] = b'x';
    mount_journal_after_cut(&base.image(), &cut);
    assert_eq!(read_mounted_file(b"/first", 0, &mut live), Ok(BLOCK_BYTES));
    assert_eq!(live, expected);
    expected[16] = b'y';
    expected[126] = b'z';
    let mut records = Vec::new();
    RedoJournal::open(log.clone(), checkpoint_identity(&open_base())).unwrap().replay(|mutation| {
        let Mutation::Write { offset, bytes, .. } = mutation else { panic!("unexpected metadata") };
        assert_eq!(bytes, &expected[offset as usize..offset as usize + bytes.len()]);
        records.push((offset, bytes.len()));
        Ok(())
    }).unwrap();
    assert_eq!(records, [(96, 1), (16, 80), (97, 30)]);
    mount_journal_after_cut(&base.image(), &log.image());
    assert_eq!(read_mounted_file(b"/first", 0, &mut live), Ok(BLOCK_BYTES));
    assert_eq!(live, expected);
    let alias = rootfs::lstat(b"/alias").unwrap();
    assert_eq!((alias.st_ino, alias.st_nlink), (inode, 3));
    assert_eq!(mounted_space(), space);
    rootfs::reset();
}

#[test]
fn mounted_live_blocks_keep_frozen_and_checkpoint_payload_verification() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut namespace = KifsNamespace::open(KifsVolume::open(base.clone(), BASE).unwrap()).unwrap();
    let frozen: Vec<_> = [31, 47, 61, 79].into_iter()
        .flat_map(|byte| std::iter::repeat_n(byte, BLOCK_BYTES))
        .collect();
    namespace.write_file(inode, 0, &frozen, TIME).unwrap();

    let log = Storage::default();
    rootfs::mount_kifs_v3_journaled(Box::new(base.clone()), Box::new(log.clone()), BASE, true).unwrap();
    let handle = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let appended = vec![103; 4 * BLOCK_BYTES];
    assert_eq!(rootfs::write(handle, 5, b"edited", |_, _| Err(Errno::EIO)), Ok(6));
    assert_eq!(
        rootfs::write(handle, frozen.len() as i64, &appended, |_, _| Err(Errno::EIO)),
        Ok(appended.len())
    );
    let mut expected = frozen;
    expected[5..11].copy_from_slice(b"edited");
    expected.extend_from_slice(&appended);
    let check = || {
        let mut bytes = vec![0; expected.len()];
        assert_eq!(rootfs::read_file_at(b"/first", 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(bytes.len()));
        assert_eq!(bytes, expected);
        let stat = rootfs::lstat(b"/alias").unwrap();
        assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
    };
    check();
    rootfs::sync_persistence().unwrap();
    assert!(rootfs::release_handle(handle));
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(base.clone()), Box::new(log.clone()), BASE, false).unwrap();
    check();

    let successor = Storage::default();
    let successor_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(successor.clone()), Box::new(successor_log), TARGET, |_| Ok(()),
    ).unwrap();
    KifsVolume::open(successor.clone(), TARGET).unwrap().verify().unwrap();
    check();
    rootfs::reset();

    let corrupt = |mut image: Vec<u8>, byte| {
        let block = vec![byte; BLOCK_BYTES];
        let at = image.windows(BLOCK_BYTES).position(|bytes| bytes == block).unwrap();
        image[at + 55] ^= 1;
        Storage::from_image(image)
    };
    let corrupted_successor = corrupt(successor.image(), 103);
    assert_eq!(KifsVolume::open(corrupted_successor, TARGET).unwrap().verify(), Err(Errno::EIO));
    rootfs::mount_kifs_v3_journaled(
        Box::new(corrupt(base.image(), 47)), Box::new(log), BASE, false,
    ).unwrap();
    let fd = rootfs::open(b"/first", O_RDWR, 0, 0, 0).unwrap();
    assert_eq!(
        rootfs::write(fd, BLOCK_BYTES as i64 + 1, b"edit", |_, _| Err(Errno::EIO)),
        Err(Errno::EIO)
    );
    let mut bytes = [0; 2 * BLOCK_BYTES];
    assert_eq!(
        rootfs::read_file_at(b"/first", BLOCK_BYTES as i64, &mut bytes, |_, _| Err(Errno::EIO)),
        Err(Errno::EIO)
    );
    rootfs::reset();
}

#[test]
fn mounted_journal_replays_ordered_writes_namespace_and_orphans() {
    let (base, original) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let journal = Storage::default();
    let frozen_base = base.image();
    let base_io = base.operations();
    rootfs::mount_kifs_v3_journaled(
        Box::new(base.clone()),
        Box::new(journal.clone()),
        BASE,
        true,
    )
    .unwrap();
    assert_eq!(rootfs::lstat(b"/first").unwrap().st_ino, original);
    let initial_io = journal.operations();
    rootfs::set_now(400, 0);
    rootfs::mkdir(b"/watched", 0o750, 1, 2).unwrap();
    fs_changes::watch(b"/watched", true).unwrap();
    let write = |path: &[u8], offset, bytes: &[u8]| {
        rootfs::write_file_at(path, offset, bytes, 0o600, false, |_, _| Err(Errno::EIO))
    };
    let read = |path: &[u8], buffer: &mut [u8]| {
        rootfs::read_file_at(path, 0, buffer, |_, _| Err(Errno::EIO))
    };
    assert_eq!(write(b"/watched/temp", 0, b"unlinked file"), Ok(13));
    let victim = rootfs::open(b"/watched/temp", O_RDWR, 0, 0, 0).unwrap();
    let victim_inode = rootfs::fstat(victim).unwrap().st_ino;
    assert_ne!(victim_inode, original);
    assert_eq!(write(b"/alias", 1, b"EDIT"), Ok(4));
    let source = rootfs::open(b"/first", O_RDWR, 0, 0, 0).unwrap();
    rootfs::truncate_handle(source, 5, |_, _| Err(Errno::EIO)).unwrap();
    assert!(rootfs::release_handle(source));
    assert_eq!(write(b"/alias", 5, b"ed"), Ok(2));
    rootfs::link(b"/first", b"/watched/extra").unwrap();
    rootfs::rename(b"/watched/extra", b"/watched/temp").unwrap();
    rootfs::unlink(b"/retired").unwrap();
    rootfs::chmod(b"/watched/temp", 0o6750).unwrap();
    rootfs::symlink(b"temp", b"/watched/sym", 1, 2).unwrap();
    assert_eq!(rootfs::fstat(victim).unwrap().st_nlink, 0);
    let free_with_pin = rootfs::statfs(b"/").unwrap().f_bfree;
    let mut buffer = [0; 32];
    assert_eq!(read(b"/watched/sym", &mut buffer), Ok(7));
    assert_eq!(&buffer[..7], b"bEDITed");
    let mut notices = [0; 128];
    let length = fs_changes::drain(&mut notices).unwrap();
    assert!(
        notices[..length]
            .windows(b"/watched/temp".len())
            .any(|n| n == b"/watched/temp")
    );
    assert!(
        notices[..length]
            .windows(b"/watched/extra".len())
            .any(|n| n == b"/watched/extra")
    );
    assert_eq!(journal.operations(), initial_io);

    let pending_export = Storage::default();
    rootfs::compact_kifs_v3(pending_export.clone()).unwrap();
    let mut copied = KifsNamespace::open(KifsVolume::open(pending_export, BASE).unwrap()).unwrap();
    let (alias, record) = copied.lookup(ROOT_INODE, b"alias").unwrap().unwrap();
    assert_eq!((alias, record.links), (original, 3));
    assert_eq!(copied.read_file(alias, 0, &mut buffer), Ok(7));
    assert_eq!(&buffer[..7], b"bEDITed");
    assert_eq!(journal.operations(), initial_io);

    // A failure on the flush leaves live bytes and the kernel watch state intact.
    journal.fail(2, Errno::ENOSPC);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
    assert_eq!(read(b"/alias", &mut buffer), Ok(7));
    assert_eq!(&buffer[..7], b"bEDITed");
    assert_eq!(fs_changes::drain(&mut notices), Ok(0));
    rootfs::sync_persistence().unwrap();
    let failed_checkpoint = Storage::default();
    failed_checkpoint.fail(0, Errno::ENOSPC);
    assert_eq!(
        rootfs::compact_kifs_v3(failed_checkpoint),
        Err(Errno::ENOSPC)
    );
    assert_eq!(base.operations(), base_io);
    assert_eq!(base.image(), frozen_base);
    let remount = |image| {
        rootfs::reset();
        let log = Storage::from_image(image);
        let checkpoint = Storage::from_image(frozen_base.clone());
        rootfs::mount_kifs_v3_journaled(Box::new(checkpoint), Box::new(log.clone()), BASE, false)
            .unwrap();
        log
    };
    // Lose the descriptor pin by restarting. Its old inode is reclaimed by
    // a journaled operation and that operation is stable on another restart.
    let recovered = remount(journal.image());
    let free_without_pin = rootfs::statfs(b"/").unwrap().f_bfree;
    assert_eq!(free_without_pin, free_with_pin + 1);
    rootfs::sync_persistence().unwrap();
    remount(recovered.image());
    let current = rootfs::lstat(b"/watched/temp").unwrap();
    assert_eq!(current.st_ino, original);
    assert_eq!(current.st_nlink, 3);
    assert_eq!(current.st_mode & 0o7777, 0o6750);
    assert_eq!(rootfs::lstat(b"/alias").unwrap().st_ino, original);
    assert_eq!(rootfs::lstat(b"/retired").err(), Some(Errno::ENOENT));
    assert_eq!(rootfs::lstat(b"/watched/extra").err(), Some(Errno::ENOENT));
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free_without_pin);
    assert_eq!(read(b"/watched/sym", &mut buffer), Ok(7));
    assert_eq!(&buffer[..7], b"bEDITed");
    let checkpoint = Storage::default();
    rootfs::compact_kifs_v3(checkpoint.clone()).unwrap();
    let mut exported = KifsNamespace::open(
        KifsVolume::open(Storage::from_image(checkpoint.image()), BASE).unwrap(),
    )
    .unwrap();
    let (directory, _) = exported.lookup(ROOT_INODE, b"watched").unwrap().unwrap();
    assert_eq!(
        exported.lookup(directory, b"temp").unwrap().unwrap().0,
        original
    );
    assert_eq!(exported.read_file(original, 0, &mut buffer), Ok(7));
    assert_eq!(&buffer[..7], b"bEDITed");
    fs_changes::watch(b"/watched", false).unwrap();
    rootfs::reset();
}

#[test]
fn checkpoint_resumes_after_another_backing_file_releases_space() {
    let (mut checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut log = Storage::default();
    let [active, spare, active_log] = [Slot::default(), Slot::default(), Slot::default()];
    active.point_at(Some(checkpoint.clone()));
    active_log.point_at(Some(log.clone()));
    rootfs::mount_kifs_v3_journaled(
        Box::new(active.clone()),
        Box::new(active_log.clone()),
        BASE,
        true,
    )
    .unwrap();
    let initial_free = rootfs::statfs(b"/").unwrap().f_bfree;
    let mut contents = vec![b'd'; 96 * 1024];
    // Cross the maintenance threshold by overwriting the same extent.
    // Failing to checkpoint must retain pressure and the acknowledged data.
    for _ in 0..32 {
        assert_eq!(
            rootfs::write_file_at(b"/alias", 0, &contents, 0o600, false, |_, _| Err(Errno::EIO)),
            Ok(contents.len())
        );
        rootfs::sync_persistence().unwrap();
    }
    rootfs::rename(b"/retired", b"/kept").unwrap();
    rootfs::sync_persistence().unwrap();
    assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
    let predecessor = (checkpoint.image(), log.image());
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    assert_eq!(free, initial_free - (contents.len() / BLOCK_BYTES - 1) as u64);
    let verify = |expected: &[u8]| {
        let mut bytes = vec![0; expected.len()];
        assert_eq!(
            rootfs::read_file_at(b"/kept", 0, &mut bytes, |_, _| Err(Errno::EIO)),
            Ok(expected.len())
        );
        assert_eq!(bytes, expected);
        for path in [b"/first".as_slice(), b"/alias", b"/kept"] {
            let stat = rootfs::lstat(path).unwrap();
            assert_eq!(
                (stat.st_ino, stat.st_nlink, stat.st_size),
                (inode, 3, expected.len() as u64)
            );
        }
        assert_eq!(rootfs::lstat(b"/retired").err(), Some(Errno::ENOENT));
        let statfs = rootfs::statfs(b"/").unwrap();
        assert_eq!(
            (statfs.f_blocks, statfs.f_bfree, statfs.f_bavail),
            (DEFAULT_VOLUME_BLOCKS, free, free)
        );
    };

    let mut filler = Storage::default();
    let capacity = 256 * 1024;
    // 2026-12-02: Allow a full checkpoint window to reach storage so
    // this exercises retry after a partially written successor.
    let available = 80 * 1024;
    filler.truncate(capacity - available).unwrap();
    filler.flush().unwrap();
    let mut target = Storage::default();
    spare.point_at(Some(target.clone()));
    let constrained = QuotaStorage {
        target: spare.clone(),
        competing_file: filler.clone(),
        capacity,
    };
    let mut authority = Storage::from_image(BASE.to_vec());
    // 2026-12-02: The mounted adapters use the spare handle for the
    // checkpoint first and the log second. Keep it constrained across
    // restart and free host space before reusing it.
    for attempt in 0..2 {
        if attempt == 1 {
            rootfs::reset();
            checkpoint = Storage::from_image(checkpoint.image());
            log = Storage::from_image(log.image());
            active.point_at(Some(checkpoint.clone()));
            active_log.point_at(Some(log.clone()));
            rootfs::mount_kifs_v3_journaled(
                Box::new(active.clone()),
                Box::new(active_log.clone()),
                authority.image().try_into().unwrap(),
                false,
            )
            .unwrap();
            verify(&contents);
            assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
        }
        target.truncate(0).unwrap();
        target.flush().unwrap();
        assert_eq!(
            rootfs::prepare_kifs_journal_checkpoint(
                Box::new(constrained.clone()),
                TARGET,
                Box::new(active.clone()),
            ),
            Err(Errno::ENOSPC)
        );
        assert_eq!(
            rootfs::finish_kifs_journal_handoff(Ok(())),
            Err(Errno::EINVAL)
        );
        assert!((1..=available).contains(&target.len().unwrap()));
        verify(&contents);
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
        assert_eq!((checkpoint.image(), log.image()), predecessor);
        assert_eq!(authority.image(), BASE);
    }
    filler.truncate(0).unwrap();
    filler.flush().unwrap();
    target.truncate(0).unwrap();
    target.flush().unwrap();
    rootfs::prepare_kifs_journal_checkpoint(
        Box::new(constrained),
        TARGET,
        Box::new(active.clone()),
    )
    .unwrap();
    let new_log = Storage::default();
    spare.point_at(Some(new_log.clone()));
    rootfs::prepare_kifs_journal_log(Box::new(spare.clone()), Box::new(active_log.clone()))
        .unwrap();
    assert_eq!((checkpoint.image(), log.image()), predecessor);
    assert_eq!(authority.image(), BASE);
    let mut successor = KifsVolume::open(Storage::from_image(target.image()), TARGET).unwrap();
    successor.verify().unwrap();
    RedoJournal::open(
        Storage::from_image(new_log.image()),
        checkpoint_identity(&successor),
    )
    .unwrap();
    authority.write_all_at(0, &TARGET).unwrap();
    authority.flush().unwrap();
    spare.point_at(None);
    active.point_at(Some(target.clone()));
    active_log.point_at(Some(new_log.clone()));
    rootfs::finish_kifs_journal_handoff(Ok(())).unwrap();
    verify(&contents);
    assert_eq!(rootfs::kifs_compaction_needed(), Ok(false));
    let amendment = b"next";
    assert_eq!(
        rootfs::write_file_at(b"/first", 6, amendment, 0o600, false, |_, _| Err(Errno::EIO)),
        Ok(amendment.len())
    );
    rootfs::sync_persistence().unwrap();
    assert_eq!((checkpoint.image(), log.image()), predecessor);
    contents[6..6 + amendment.len()].copy_from_slice(amendment);
    for _ in 0..2 {
        rootfs::reset();
        rootfs::mount_kifs_v3_journaled(
            Box::new(Storage::from_image(target.image())),
            Box::new(Storage::from_image(new_log.image())),
            authority.image().try_into().unwrap(),
            false,
        )
        .unwrap();
        verify(&contents);
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(false));
    }
    rootfs::reset();
}

#[test]
fn mounted_journal_rotates_after_checkpoint_retry_without_losing_open_inodes() {
    let (mut checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut log = Storage::default();
    rootfs::mount_kifs_v3_journaled(
        Box::new(checkpoint.clone()),
        Box::new(log.clone()),
        BASE,
        true,
    )
    .unwrap();
    let handle = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let write = |at, bytes: &[u8]| rootfs::write(handle, at, bytes, |_, _| Err(Errno::EIO));
    assert_eq!(write(0, b"synced!!"), Ok(8));
    rootfs::sync_persistence().unwrap();
    let old_checkpoint = checkpoint.image();
    let old_log = log.image();
    let old_free = rootfs::statfs(b"/").unwrap().f_bfree;

    let denied = Storage::default();
    denied.fail(0, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(
            Box::new(denied),
            Box::new(Storage::default()),
            TARGET,
            |_| panic!("cannot publish an incomplete checkpoint"),
        ),
        Err(Errno::ENOSPC)
    );
    let denied = Storage::default();
    denied.fail(2, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(
            Box::new(Storage::default()),
            Box::new(denied),
            TARGET,
            |_| panic!("cannot publish without a durable successor journal"),
        ),
        Err(Errno::ENOSPC)
    );
    assert_eq!(checkpoint.image(), old_checkpoint);
    assert_eq!(log.image(), old_log);

    let successor = Storage::default();
    let successor_log = Storage::default();
    let mut authority = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(successor.clone()),
        Box::new(successor_log.clone()),
        TARGET,
        |binding| {
            let target = KifsVolume::open(Storage::from_image(successor.image()), TARGET)?;
            assert_eq!(checkpoint_identity(&target), binding);
            RedoJournal::open(Storage::from_image(successor_log.image()), binding)?;
            authority.write_all_at(0, &binding)?;
            authority.flush()
        },
    )
    .unwrap();

    // Simulate retirement only after the authority has acknowledged the new pair.
    checkpoint.truncate(0).unwrap();
    checkpoint.flush().unwrap();
    log.truncate(0).unwrap();
    log.flush().unwrap();
    assert_eq!(rootfs::fstat(handle).unwrap().st_ino, inode);
    assert_eq!(rootfs::fstat(handle).unwrap().st_nlink, 3);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, old_free);
    assert_eq!(write(8, b"next"), Ok(4));
    rootfs::sync_persistence().unwrap();

    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(
        Box::new(Storage::from_image(successor.image())),
        Box::new(Storage::from_image(successor_log.image())),
        TARGET,
        false,
    )
    .unwrap();
    let mut output = [0; 12];
    let read = rootfs::read_file_at(b"/first", 0, &mut output, |_, _| Err(Errno::EIO));
    assert_eq!(read, Ok(12));
    assert_eq!(&output, b"synced!!next");
    assert_eq!(rootfs::lstat(b"/retired").unwrap().st_ino, inode);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, old_free);
    rootfs::reset();
}

#[test]
fn ambiguous_journal_activation_fences_writes_and_recovers_either_pair() {
    for publish_durable in [false, true] {
        let (checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
        let journal = Storage::default();
        let previous_binding =
            checkpoint_identity(&KifsVolume::open(checkpoint.clone(), BASE).unwrap());
        rootfs::mount_kifs_v3_journaled(
            Box::new(checkpoint.clone()),
            Box::new(journal.clone()),
            BASE,
            true,
        )
        .unwrap();
        let write = |path: &[u8], input: &[u8]| {
            rootfs::write_file_at(path, 0, input, 0o640, false, |_, _| Err(Errno::EIO))
        };
        assert_eq!(write(b"/alias", b"durable!"), Ok(8));
        rootfs::rename(b"/retired", b"/moved").unwrap();
        rootfs::sync_persistence().unwrap();
        let old_free = rootfs::statfs(b"/").unwrap().f_bfree;

        let successor = Storage::default();
        let successor_log = Storage::default();
        let mut authority = Storage::default();
        authority.write_all_at(0, &previous_binding).unwrap();
        authority.flush().unwrap();
        if !publish_durable {
            authority.fail(1, Errno::EIO);
        }
        assert_eq!(
            rootfs::rotate_kifs_v3_journal(
                Box::new(successor.clone()),
                Box::new(successor_log.clone()),
                TARGET,
                |binding| {
                    authority.write_all_at(0, &binding)?;
                    authority.flush()?;
                    // The authority reached durable storage but its reply was lost.
                    Err(Errno::EIO)
                },
            ),
            Err(Errno::EIO)
        );
        assert_eq!(write(b"/first", b"unsafe"), Err(Errno::EIO));
        assert_eq!(rootfs::sync_persistence(), Err(Errno::EIO));
        let export = Storage::default();
        assert_eq!(rootfs::compact_kifs_v3(export.clone()), Err(Errno::EIO));
        assert!(export.image().is_empty());
        rootfs::reset();
        let use_successor = authority.image() != previous_binding;
        assert_eq!(use_successor, publish_durable);
        let (image, log, identity) = if use_successor {
            (successor.image(), successor_log.image(), TARGET)
        } else {
            (checkpoint.image(), journal.image(), BASE)
        };

        for _ in 0..2 {
            rootfs::mount_kifs_v3_journaled(
                Box::new(Storage::from_image(image.clone())),
                Box::new(Storage::from_image(log.clone())),
                identity,
                false,
            )
            .unwrap();
            let mut bytes = [0; 8];
            assert_eq!(
                rootfs::read_file_at(b"/moved", 0, &mut bytes, |_, _| Err(Errno::EIO)),
                Ok(8)
            );
            assert_eq!(&bytes, b"durable!");
            let stat = rootfs::lstat(b"/moved").unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
            assert_eq!(rootfs::lstat(b"/retired").err(), Some(Errno::ENOENT));
            assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, old_free);
            rootfs::reset();
        }
    }
}

#[test]
fn three_positioned_slots_sustain_repeated_journal_handoffs() {
    let (mut checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut log = Storage::default();
    let slots = [Slot::default(), Slot::default(), Slot::default()];
    slots[0].point_at(Some(checkpoint.clone()));
    slots[2].point_at(Some(log.clone()));
    rootfs::mount_kifs_v3_journaled(
        Box::new(slots[0].clone()),
        Box::new(slots[2].clone()),
        BASE,
        true,
    )
    .unwrap();
    let handle = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let write = |bytes: &[u8]| rootfs::write(handle, 0, bytes, |_, _| Err(Errno::EIO));
    let mut authority = Storage::default();
    let mut usage = None;

    for generation in 1..=3 {
        let bytes = vec![generation; 768 * 1024];
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(false));
        for _ in 0..4 {
            assert_eq!(write(&bytes), Ok(bytes.len()));
            rootfs::sync_persistence().unwrap();
        }
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
        let free = rootfs::statfs(b"/").unwrap().f_bfree;
        assert_eq!(free, *usage.get_or_insert(free));
        let identity = [generation; 32];
        let previous = (checkpoint.image(), log.image(), authority.image());

        let unused = Storage::default();
        slots[1].point_at(Some(unused));
        rootfs::prepare_kifs_journal_checkpoint(
            Box::new(slots[1].clone()),
            identity,
            Box::new(slots[0].clone()),
        )
        .unwrap();
        assert_eq!(
            rootfs::finish_kifs_journal_handoff(Ok(())),
            Err(Errno::EINVAL)
        );
        assert_eq!(write(b"refused"), Err(Errno::EBUSY));
        rootfs::cancel_kifs_journal_handoff().unwrap();
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));

        // 2026-12-02: The checkpoint is already durable when the owner
        // rebinds the spare slot for the log. Fail each descriptor write
        // and its flush across successive handoffs before any publication.
        slots[1].point_at(Some(Storage::default()));
        rootfs::prepare_kifs_journal_checkpoint(
            Box::new(slots[1].clone()),
            identity,
            Box::new(slots[0].clone()),
        )
        .unwrap();
        let rejected_log = Storage::default();
        rejected_log.fail(usize::from(generation - 1), Errno::ENOSPC);
        slots[1].point_at(Some(rejected_log.clone()));
        assert_eq!(
            rootfs::prepare_kifs_journal_log(Box::new(slots[1].clone()), Box::new(slots[2].clone())),
            Err(Errno::ENOSPC)
        );
        let log_creation = [Edge::Write(0), Edge::Write(BLOCK_BYTES as u64), Edge::Flush];
        assert_eq!(
            rejected_log.operations(),
            log_creation[..usize::from(generation)]
        );
        assert_eq!(
            rootfs::finish_kifs_journal_handoff(Ok(())),
            Err(Errno::EINVAL)
        );
        assert_eq!((checkpoint.image(), log.image(), authority.image()), previous);
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));

        let next = Storage::default();
        let next_log = Storage::default();
        slots[1].point_at(Some(next.clone()));
        rootfs::prepare_kifs_journal_checkpoint(
            Box::new(slots[1].clone()),
            identity,
            Box::new(slots[0].clone()),
        )
        .unwrap();
        slots[1].point_at(Some(next_log.clone()));
        rootfs::prepare_kifs_journal_log(Box::new(slots[1].clone()), Box::new(slots[2].clone()))
            .unwrap();
        let mut visible = [0; 1];
        assert_eq!(
            rootfs::read(handle, 0, &mut visible, |_, _| Err(Errno::EIO)),
            Ok(1)
        );
        assert_eq!(visible, [generation]);

        // Record durable selection before reassigning the active handles.
        slots[1].point_at(None);
        authority.write_all_at(0, &identity).unwrap();
        authority.flush().unwrap();
        slots[0].point_at(Some(next.clone()));
        slots[2].point_at(Some(next_log.clone()));
        rootfs::finish_kifs_journal_handoff(Ok(())).unwrap();
        checkpoint.truncate(0).unwrap();
        checkpoint.flush().unwrap();
        log.truncate(0).unwrap();
        log.flush().unwrap();
        checkpoint = next;
        log = next_log;
        let stat = rootfs::fstat(handle).unwrap();
        assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    }

    assert_eq!(write(b"last"), Ok(4));
    rootfs::sync_persistence().unwrap();
    rootfs::reset();
    let actual: [u8; 32] = authority.image().try_into().unwrap();
    rootfs::mount_kifs_v3_journaled(Box::new(checkpoint), Box::new(log), actual, false).unwrap();
    let mut bytes = [0; 8];
    assert_eq!(
        rootfs::read_file_at(b"/retired", 0, &mut bytes, |_, _| Err(Errno::EIO)),
        Ok(8)
    );
    assert_eq!(&bytes, b"last\x03\x03\x03\x03");
    assert_eq!(rootfs::lstat(b"/first").unwrap().st_ino, inode);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, usage.unwrap());
    rootfs::reset();
}

fn fill_mounted_journal(log: &mut Storage) {
    const JOURNAL_CAPACITY: usize = 4 * 1024 * 1024;
    let block = vec![b'z'; 192 * 1024];
    let write = |bytes: &[u8]| {
        rootfs::write_file_at(b"/alias", 0, bytes, 0o600, false, |_, _| Err(Errno::EIO))
    };
    let before = log.len().unwrap() as usize;
    assert_eq!(write(&block), Ok(block.len()));
    rootfs::sync_persistence().unwrap();
    let overhead = log.len().unwrap() as usize - before - block.len();
    loop {
        let remaining = JOURNAL_CAPACITY - log.len().unwrap() as usize;
        if remaining == 0 {
            break;
        }
        assert!(remaining > overhead);
        let bytes = &block[..block.len().min(remaining - overhead)];
        assert_eq!(write(bytes), Ok(bytes.len()));
        rootfs::sync_persistence().unwrap();
    }
    assert_eq!(log.len(), Ok(JOURNAL_CAPACITY as u64));
}

#[test]
fn full_journal_reclaims_closed_orphan_during_rotation() {
    let (checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut log = Storage::default();
    rootfs::mount_kifs_v3_journaled(Box::new(checkpoint), Box::new(log.clone()), BASE, true).unwrap();
    let detached = |name: &[u8]| {
        assert_eq!(
            rootfs::write_file_at(name, 0, b"detached", 0o600, false, |_, _| Err(Errno::EIO)),
            Ok(8)
        );
        let handle = rootfs::open(name, O_RDWR, 0, 0, 0).unwrap();
        rootfs::unlink(name).unwrap();
        handle
    };
    let closed = detached(b"/closed");
    let pinned = detached(b"/pinned");
    let mapped = detached(b"/mapped");
    let mapped_inode = rootfs::fstat(mapped).unwrap().st_ino;
    rootfs::pin_mapping(mapped).unwrap();
    assert!(rootfs::release_handle(mapped));
    let pinned_inode = rootfs::fstat(pinned).unwrap().st_ino;
    rootfs::sync_persistence().unwrap();
    fill_mounted_journal(&mut log);
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    assert!(rootfs::release_handle(closed));
    assert!(!rootfs::take_compaction_request());
    assert_eq!(rootfs::sync_persistence(), Err(Errno::EAGAIN));
    assert!(rootfs::take_compaction_request());
    assert!(!rootfs::take_compaction_request());

    let refused = Storage::default();
    refused.fail(0, Errno::ENOSPC);
    let before = log.image();
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(Box::new(refused), Box::new(Storage::default()), TARGET, |_| {
            panic!("a failed checkpoint must never publish authority");
        }),
        Err(Errno::ENOSPC)
    );
    assert_eq!(log.image(), before);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::EAGAIN));

    let probe = Storage::default();
    rootfs::prepare_kifs_journal_checkpoint(
        Box::new(probe.clone()), TARGET, Box::new(Storage::default()),
    ).unwrap();
    let export = Storage::default();
    assert_eq!(rootfs::compact_kifs_v3(export.clone()), Err(Errno::EBUSY));
    assert!(export.image().is_empty());
    rootfs::cancel_kifs_journal_handoff().unwrap();
    let reclaim_flush = probe.operations().iter().rposition(|edge| *edge == Edge::Flush).unwrap();
    let refused_reclaim = Storage::default();
    refused_reclaim.fail(reclaim_flush, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(Box::new(refused_reclaim), Box::new(Storage::default()), TARGET, |_| {
            panic!("a failed reclaim must never publish authority");
        }),
        Err(Errno::ENOSPC)
    );
    assert_eq!(log.image(), before);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);

    let next = Storage::default();
    let next_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(Box::new(next.clone()), Box::new(next_log.clone()), TARGET, |_| Ok(())).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free + 1);
    let stat = rootfs::fstat(pinned).unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink), (pinned_inode, 0));
    let mut bytes = [0; 8];
    assert_eq!(rootfs::read(pinned, 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(8));
    assert_eq!(&bytes, b"detached");
    let stat = rootfs::fstat(mapped).unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink), (mapped_inode, 0));
    assert_eq!(rootfs::read(mapped, 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(8));
    assert_eq!(&bytes, b"detached");
    assert!(rootfs::unpin_mapping(mapped));
    assert!(rootfs::release_handle(pinned));
    rootfs::sync_persistence().unwrap();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(next), Box::new(next_log), TARGET, false).unwrap();
    let stat = rootfs::lstat(b"/alias").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free + 3);
    assert_eq!(rootfs::read_file_at(b"/first", 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(8));
    assert_eq!(bytes, [b'z'; 8]);
    rootfs::reset();
}

#[test]
fn full_journal_can_reopen_with_a_detached_inode_and_request_rotation() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let mut log = Storage::default();
    rootfs::mount_kifs_v3_journaled(Box::new(base.clone()), Box::new(log.clone()), BASE, true).unwrap();
    assert_eq!(rootfs::write_file_at(b"/detached", 0, b"x", 0o600, false, |_, _| Err(Errno::EIO)), Ok(1));
    let _pinned = rootfs::open(b"/detached", O_RDWR, 0, 0, 0).unwrap();
    rootfs::unlink(b"/detached").unwrap();
    rootfs::sync_persistence().unwrap();
    fill_mounted_journal(&mut log);
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    let base_image = base.image();
    let log_image = log.image();

    for _ in 0..2 {
        rootfs::reset();
        rootfs::mount_kifs_v3_journaled(
            Box::new(Storage::from_image(base_image.clone())),
            Box::new(Storage::from_image(log_image.clone())),
            BASE,
            false,
        ).unwrap();
        assert_eq!(rootfs::lstat(b"/detached").err(), Some(Errno::ENOENT));
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
        assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
        let stat = rootfs::lstat(b"/first").unwrap();
        assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
    }
    let next = Storage::default();
    let next_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(Box::new(next.clone()), Box::new(next_log.clone()), TARGET, |_| Ok(())).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free + 1);
    rootfs::sync_persistence().unwrap();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(next), Box::new(next_log), TARGET, false).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free + 1);
    let mut bytes = [0; 8];
    assert_eq!(rootfs::read_file_at(b"/alias", 0, &mut bytes, |_, _| Err(Errno::EIO)), Ok(8));
    assert_eq!(bytes, [b'z'; 8]);
    rootfs::reset();
}

#[test]
fn mounted_journal_uses_one_checkpoint_root_selection() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let no_source = |_, _: &mut [u8]| Err(Errno::EIO);
    let journal = Storage::default();
    rootfs::mount_kifs_v3_journaled(
        Box::new(base.clone()), Box::new(journal.clone()), BASE, true,
    ).unwrap();
    assert_eq!(
        rootfs::write_file_at(b"/alias", 1, b"EDIT", 0o600, false, no_source),
        Ok(4)
    );
    rootfs::rename(b"/first", b"/moved").unwrap();
    rootfs::sync_persistence().unwrap();
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    let checkpoint_image = base.image();
    let journal_image = journal.image();
    rootfs::reset();

    // 2026-12-02: Keep one validated root selection per mount, including
    // recovery from either torn replica. The frozen wrapper must not reread it.
    for torn in [None, Some(0), Some(BLOCK_BYTES)] {
        let mut image = checkpoint_image.clone();
        if let Some(offset) = torn {
            image[offset] ^= 1;
        }
        let checkpoint = Storage::from_image(image.clone());
        let stored_log = Storage::from_image(journal_image.clone());
        rootfs::mount_kifs_v3_journaled(
            Box::new(checkpoint.clone()), Box::new(stored_log.clone()), BASE, false,
        ).unwrap();
        let replicas: Vec<_> = checkpoint.take_reads().into_iter()
            .filter_map(|(offset, _)| (offset < 2 * BLOCK_BYTES as u64).then_some(offset))
            .collect();
        assert_eq!(replicas, [0, BLOCK_BYTES as u64]);
        assert_eq!(rootfs::lstat(b"/first").err(), Some(Errno::ENOENT));
        for path in [b"/moved".as_slice(), b"/alias"] {
            let stat = rootfs::lstat(path).unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
            let mut bytes = [0; 8];
            assert_eq!(rootfs::read_file_at(path, 0, &mut bytes, no_source), Ok(bytes.len()));
            assert_eq!(&bytes, b"bEDITine");
        }
        assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
        assert_eq!(checkpoint.image(), image);
        assert_eq!(stored_log.image(), journal_image);
        rootfs::reset();
    }
}

#[test]
fn mounted_journal_refuses_interrupted_replay_and_retries_from_the_checkpoint() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let durable_base = base.image();
    let journal = Storage::default();
    let mount = |base: &Storage, journal: &Storage, initialize| {
        rootfs::mount_kifs_v3_journaled(
            Box::new(base.clone()), Box::new(journal.clone()), BASE, initialize,
        )
    };
    let free_space = || {
        let stat = rootfs::statfs(b"/").unwrap();
        (stat.f_bfree, stat.f_bavail)
    };
    let no_source = |_, _: &mut [u8]| Err(Errno::EIO);
    mount(&base, &journal, true).unwrap();
    let old_free = free_space();
    assert_eq!(
        rootfs::write_file_at(b"/alias", 1, b"EDIT", 0o600, false, no_source),
        Ok(4)
    );
    rootfs::rename(b"/first", b"/moved").unwrap();
    rootfs::sync_persistence().unwrap();
    let earlier = journal.image();

    // 2026-12-01: Keep the first commit smaller than one read-ahead window.
    // A failure fetching the next frame can then occur after replay has
    // already applied the first commit's data and rename.
    let payload: Vec<u8> = (0..2 * 64 * 1024).map(|index| (index % 251) as u8).collect();
    let offset = 2 * BLOCK_BYTES;
    assert_eq!(
        rootfs::write_file_at(b"/moved", offset as i64, &payload, 0o600, false, no_source),
        Ok(payload.len())
    );
    rootfs::unlink(b"/retired").unwrap();
    rootfs::sync_persistence().unwrap();
    let acknowledged_free = free_space();
    assert!(acknowledged_free.0 < old_free.0);
    let durable_log = journal.image();
    assert_eq!(base.image(), durable_base);

    let mut expected = vec![0; offset];
    expected[..8].copy_from_slice(b"bEDITine");
    expected.extend_from_slice(&payload);
    let verify_acknowledged = || {
        for name in [b"/moved".as_slice(), b"/alias"] {
            let stat = rootfs::lstat(name).unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink, stat.st_mode & 0o777), (inode, 2, 0o640));
            assert_eq!(stat.st_size as usize, expected.len());
        }
        for name in [b"/first".as_slice(), b"/retired"] {
            assert_eq!(rootfs::lstat(name).err(), Some(Errno::ENOENT));
        }
        let mut actual = vec![0; expected.len()];
        assert_eq!(
            rootfs::read_file_at(b"/alias", 0, &mut actual, no_source),
            Ok(expected.len())
        );
        assert_eq!(actual, expected);
        assert_eq!(free_space(), acknowledged_free);
    };

    rootfs::reset();
    let observed = Storage::from_image(durable_log.clone());
    mount(&base, &observed, false).unwrap();
    verify_acknowledged();
    let reads = observed.take_reads();
    let data_start = 2 * BLOCK_BYTES as u64;
    let replay_start = reads.iter().rposition(|&(offset, _)| offset == data_start).unwrap();
    assert!(replay_start > 2 && reads.len() > replay_start + 1);

    for at in 0..reads.len() {
        rootfs::reset();
        let current = Storage::from_image(durable_base.clone());
        rootfs::mount_kifs_v3(Box::new(current), BASE).unwrap();
        let checkpoint = Storage::from_image(durable_base.clone());
        let retry_log = Storage::from_image(durable_log.clone());
        retry_log.0.lock().unwrap().fail_read_index = Some(at);
        assert_eq!(mount(&checkpoint, &retry_log, false), Err(Errno::EINTR), "read {at}");
        assert_eq!(retry_log.take_reads(), reads[..=at]);

        // The failed mount must leave the installed namespace intact.
        let mut original = [0; 8];
        assert_eq!(rootfs::read_file_at(b"/first", 0, &mut original, no_source), Ok(8));
        assert_eq!(&original, b"baseline");
        assert_eq!(rootfs::lstat(b"/moved").err(), Some(Errno::ENOENT));
        assert_eq!(rootfs::lstat(b"/first").unwrap().st_nlink, 3);
        assert_eq!(free_space(), old_free);

        mount(&checkpoint, &retry_log, false).unwrap();
        verify_acknowledged();
        assert_eq!(retry_log.take_reads(), reads);
        assert!(retry_log.operations().is_empty());
        assert!(checkpoint.operations().is_empty());
        assert_eq!(retry_log.image(), durable_log);
        assert_eq!(checkpoint.image(), durable_base);
    }
    rootfs::reset();
    let mut torn = durable_log;
    assert!(torn.len() > earlier.len());
    *torn.last_mut().unwrap() ^= 1;
    let recovered = Storage::from_image(torn.clone());
    mount(&base, &recovered, false).unwrap();
    let mut contents = [0; 16];
    for name in [b"/moved".as_slice(), b"/alias", b"/retired"] {
        let stat = rootfs::lstat(name).unwrap();
        assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (inode, 3, 8));
        assert_eq!(rootfs::read_file_at(name, 0, &mut contents, no_source), Ok(8));
        assert_eq!(&contents[..8], b"bEDITine");
    }
    assert_eq!(rootfs::lstat(b"/first").err(), Some(Errno::ENOENT));
    assert_eq!(free_space(), old_free);
    assert_eq!(recovered.image(), torn);
    assert_eq!(base.image(), durable_base);
    rootfs::reset();
}

#[test]
fn acknowledged_ordered_mutations_survive_failed_checkpoint_and_retry() {
    let (backing, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let base_image = backing.image();
    let storage = Storage::default();
    mount_journal(&backing, &storage, true);
    let (_, base_free, _) = mounted_space();

    assert_eq!(write_mounted_file(b"/alias", 0, b"latest"), Ok(6));
    rootfs::rename(b"/first", b"/second").unwrap();
    let premature_target = Storage::default();
    storage.fail(2, Errno::ENOSPC);
    assert_eq!(
        rootfs::prepare_kifs_journal_checkpoint(
            Box::new(premature_target.clone()),
            TARGET,
            Box::new(backing.clone()),
        ),
        Err(Errno::ENOSPC)
    );
    assert!(premature_target.operations().is_empty());
    rootfs::sync_persistence().unwrap();

    let block = BLOCK_BYTES as i64;
    assert_eq!(write_mounted_file(b"/retired", block + 1, b"gone"), Ok(4));
    let handle = rootfs::open(b"/second", O_RDWR, 0, 0, 0).unwrap();
    rootfs::truncate_handle(handle, 8, |_, _| Err(Errno::EIO)).unwrap();
    assert!(rootfs::release_handle(handle));
    assert_eq!(write_mounted_file(b"/alias", block + 5, b"tail"), Ok(4));
    rootfs::rename(b"/second", b"/third").unwrap();
    rootfs::unlink(b"/retired").unwrap();
    rootfs::sync_persistence().unwrap();
    let journal_image = storage.image();
    let expected_space = (DEFAULT_VOLUME_BLOCKS, base_free - 1, base_free - 1);
    let verify = || {
        for name in [b"/alias".as_slice(), b"/third"] {
            let stat = rootfs::lstat(name).unwrap();
            assert_eq!((stat.st_ino, stat.st_nlink, stat.st_mode & 0o777), (inode, 2, 0o640));
            assert_eq!(stat.st_size, (BLOCK_BYTES + 9) as u64);
        }
        for name in [b"/first".as_slice(), b"/second", b"/retired"] {
            assert_eq!(rootfs::lstat(name).err(), Some(Errno::ENOENT));
        }
        let mut bytes = [0; BLOCK_BYTES + 9];
        assert_eq!(read_mounted_file(b"/third", 0, &mut bytes), Ok(bytes.len()));
        assert_eq!(&bytes[..8], b"latestne");
        assert!(bytes[8..BLOCK_BYTES + 5].iter().all(|&byte| byte == 0));
        assert_eq!(&bytes[BLOCK_BYTES + 5..], b"tail");
        assert_eq!(mounted_space(), expected_space);
    };
    verify();

    mount_journal_after_cut(&base_image, &journal_image);
    let successful = Storage::default();
    let successful_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(successful.clone()),
        Box::new(successful_log.clone()),
        TARGET,
        |_| Ok(()),
    )
    .unwrap();
    verify();
    let expected = successful.image();
    let expected_log = successful_log.image();

    // 2026-12-02: Cut the streaming checkpoint itself at each positioned
    // write and flush. It writes the rebuilt tree and then both roots.
    let trace = successful.operations();
    assert_eq!(trace.iter().filter(|&&edge| edge == Edge::Flush).count(), 3);
    assert!(trace.contains(&Edge::Write(0)));
    assert!(trace.contains(&Edge::Write(block as u64)));
    assert!(trace.iter().any(|edge| matches!(edge, Edge::Write(at) if *at >= 2 * block as u64)));
    for (at, edge) in trace.iter().enumerate() {
        let base = Storage::from_image(base_image.clone());
        let log = Storage::from_image(journal_image.clone());
        mount_journal(&base, &log, false);
        let target = Storage::default();
        target.fail(at, Errno::ENOSPC);
        assert_eq!(
            rootfs::prepare_kifs_journal_checkpoint(
                Box::new(target.clone()), TARGET, Box::new(base.clone()),
            ),
            Err(Errno::ENOSPC),
            "checkpoint fault at {at}, {edge:?}"
        );
        assert_eq!(target.operations(), trace[..=at]);
        assert_eq!(rootfs::finish_kifs_journal_handoff(Ok(())), Err(Errno::EINVAL));
        assert_eq!((base.image(), log.image()), (base_image.clone(), journal_image.clone()));
        verify();

        mount_journal_after_cut(&base.image(), &log.image());
        verify();
        let replacement = Storage::default();
        let replacement_log = Storage::default();
        rootfs::rotate_kifs_v3_journal(
            Box::new(replacement.clone()),
            Box::new(replacement_log.clone()),
            TARGET,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(replacement.image(), expected);
        assert_eq!(replacement_log.image(), expected_log);
        rootfs::reset();
        rootfs::mount_kifs_v3_journaled(
            Box::new(Storage::from_image(replacement.image())),
            Box::new(Storage::from_image(replacement_log.image())),
            TARGET,
            false,
        )
        .unwrap();
        verify();
    }
    rootfs::reset();
}

#[test]
fn live_namespace_reads_accepted_bytes_through_links_and_retries_sync() {
    let (backing, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let base_image = backing.image();
    let base_operations = backing.operations();
    let journal = Storage::default();
    mount_journal(&backing, &journal, true);
    let empty_log = journal.image();
    let journal_operations = journal.operations();

    // Cross multiple ordinary KIFS publication windows without sending
    // any writes or flushes to either durable backing file.
    let handle = rootfs::open(b"/first", O_RDWR, 0, 0, 0).unwrap();
    for iteration in 0..513 {
        assert_eq!(rootfs::write(handle, 0, &[iteration as u8; 4], |_, _| Err(Errno::EIO)), Ok(4));
    }
    rootfs::rename(b"/alias", b"/moved").unwrap();
    assert_eq!(write_mounted_file(b"/moved", BLOCK_BYTES as i64, b"gone"), Ok(4));
    rootfs::truncate_handle(handle, 6, |_, _| Err(Errno::EIO)).unwrap();
    assert!(rootfs::release_handle(handle));
    assert_eq!(write_mounted_file(b"/retired", BLOCK_BYTES as i64 + 3, b"tail"), Ok(4));
    rootfs::unlink(b"/retired").unwrap();
    assert_eq!(backing.operations(), base_operations);
    assert_eq!(journal.operations(), journal_operations);
    let visible_space = mounted_space();
    let mut expected = [0; BLOCK_BYTES + 7];
    expected[4..6].copy_from_slice(b"li");
    expected[BLOCK_BYTES + 3..].copy_from_slice(b"tail");
    let verify = || {
        let stat = rootfs::lstat(b"/moved").unwrap();
        assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (inode, 2, expected.len() as u64));
        assert_eq!(rootfs::lstat(b"/first").unwrap().st_ino, inode);
        assert_eq!(rootfs::lstat(b"/retired").err(), Some(Errno::ENOENT));
        let mut visible = [0; BLOCK_BYTES + 7];
        assert_eq!(read_mounted_file(b"/moved", 0, &mut visible), Ok(visible.len()));
        assert_eq!(visible, expected);
        assert_eq!(mounted_space(), visible_space);
    };
    verify();

    journal.fail(2, Errno::ENOSPC);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
    verify();
    assert_eq!(journal.image(), empty_log);
    rootfs::sync_persistence().unwrap();
    assert_eq!(backing.image(), base_image);
    assert_eq!(backing.operations(), base_operations);

    mount_journal_after_cut(&base_image, &empty_log);
    assert_eq!(rootfs::lstat(b"/moved").err(), Some(Errno::ENOENT));
    let mut visible = [0; 8];
    assert_eq!(read_mounted_file(b"/alias", 0, &mut visible), Ok(8));
    assert_eq!(&visible, b"baseline");

    mount_journal_after_cut(&base_image, &journal.image());
    verify();

    let target = Storage::default();
    rootfs::compact_kifs_v3(target.clone()).unwrap();
    let usage = KifsVolume::open(target, BASE).unwrap().usage();
    let free = usage.capacity_blocks - usage.allocated_blocks();
    assert_eq!(
        (usage.capacity_blocks, free, free),
        visible_space
    );
    rootfs::reset();
}

#[test]
fn live_quota_failure_preserves_accepted_coalesced_bytes() {
    // Two root blocks, one metadata block and one allocated data block.
    let (backing, inode) = base_volume(4);
    let base_image = backing.image();
    let journal = Storage::default();
    mount_journal(&backing, &journal, true);
    let before = journal.operations();
    let end = BLOCK_BYTES as i64;
    assert_eq!(write_mounted_file(b"/alias", end - 3, b"old"), Ok(3));
    assert_eq!(
        write_mounted_file(b"/first", end - 2, b"REFUSE"),
        Err(Errno::ENOSPC)
    );
    assert_eq!(rootfs::rename(b"/missing", b"/other"), Err(Errno::ENOENT));
    assert_eq!(journal.operations(), before);
    let verify = || {
        let mut bytes = [0; 6];
        assert_eq!(read_mounted_file(b"/first", end - 3, &mut bytes), Ok(3));
        assert_eq!(&bytes[..3], b"old");
        assert_eq!(rootfs::lstat(b"/alias").unwrap().st_ino, inode);
        assert_eq!(mounted_space(), (4, 0, 0));
    };
    verify();
    rootfs::sync_persistence().unwrap();

    mount_journal_after_cut(&base_image, &journal.image());
    verify();
    rootfs::reset();
}

#[test]
fn quota_refuses_a_large_write_before_any_fragment_becomes_live() {
    let (checkpoint, inode) = base_volume(10);
    let log = Storage::default();
    mount_journal(&checkpoint, &log, true);
    assert_eq!(write_mounted_file(b"/alias", 0, b"safe"), Ok(4));
    let prior = mounted_space();
    let operations = log.operations();
    let refused = vec![b'x'; 512 * 1024];
    assert_eq!(write_mounted_file(b"/first", 2, &refused), Err(Errno::ENOSPC));
    assert_eq!(mounted_space(), prior);
    assert_eq!(log.operations(), operations);
    rootfs::sync_persistence().unwrap();
    mount_journal_after_cut(&checkpoint.image(), &log.image());
    let mut contents = [0; 10];
    assert_eq!(read_mounted_file(b"/alias", 0, &mut contents), Ok(8));
    assert_eq!(&contents[..8], b"safeline");
    let stat = rootfs::lstat(b"/first").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
    assert_eq!(mounted_space(), prior);
    rootfs::reset();
}

#[test]
fn mounted_large_write_is_short_at_batch_bound_and_recovers_the_whole_prefix() {
    let (checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let log = Storage::default();
    rootfs::mount_kifs_v3_journaled(
        Box::new(checkpoint.clone()),
        Box::new(log.clone()),
        BASE,
        true,
    )
    .unwrap();
    let initial = log.operations().len();
    let offset = 37;
    let handle = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let mut requested: Vec<u8> = (0..3 * 1024 * 1024)
        .map(|i| ((i / BLOCK_BYTES) % 251) as u8)
        .collect();
    let count = rootfs::write(handle, offset, &requested, |_, _| Err(Errno::EIO)).unwrap();
    assert!(count > 2 * 1024 * 1024 && count < requested.len());
    assert_eq!(
        rootfs::lstat(b"/first").unwrap().st_size as usize,
        offset as usize + count
    );
    assert_eq!(rootfs::lstat(b"/first").unwrap().st_ino, inode);
    let last_byte = offset + count as i64 - 1;
    assert_eq!(
        rootfs::write(handle, last_byte, b"x", |_, _| Err(Errno::EIO)),
        Ok(1)
    );
    requested[count - 1] = b'x';
    rootfs::rename(b"/first", b"/renamed").unwrap();
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    assert_eq!(log.operations().len(), initial);
    log.fail(2, Errno::ENOSPC);
    assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
    let mut byte = [0];
    assert_eq!(
        rootfs::read_file_at(b"/renamed", last_byte, &mut byte, |_, _| Err(Errno::EIO)),
        Ok(1)
    );
    assert_eq!(byte[0], requested[count - 1]);
    rootfs::sync_persistence().unwrap();
    let base_image = checkpoint.image();
    let committed = log.image();
    let reopen = |image| {
        rootfs::reset();
        rootfs::mount_kifs_v3_journaled(
            Box::new(Storage::from_image(base_image.clone())),
            Box::new(Storage::from_image(image)),
            BASE,
            false,
        )
        .unwrap();
    };
    let mut torn = committed.clone();
    let last_sector = torn.len() - 512;
    // Keep the new descriptor but lose the end of the published byte range.
    torn[last_sector..].fill(0);
    reopen(torn);
    assert_eq!(rootfs::lstat(b"/first").unwrap().st_size, 8);
    assert_eq!(rootfs::lstat(b"/renamed").err(), Some(Errno::ENOENT));
    reopen(committed);
    let stat = rootfs::lstat(b"/renamed").unwrap();
    assert_eq!(stat.st_ino, inode);
    assert_eq!(stat.st_nlink, 3);
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    let mut recovered = vec![0; count];
    assert_eq!(
        rootfs::read_file_at(b"/alias", offset, &mut recovered, |_, _| Err(Errno::EIO)),
        Ok(count)
    );
    assert_eq!(recovered, requested[..count]);
    rootfs::reset();
}

#[test]
fn live_journal_retains_the_buffer_when_batch_pressure_requires_a_failed_sync() {
    let (checkpoint, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let log = Storage::default();
    mount_journal(&checkpoint, &log, true);
    assert_eq!(write_mounted_file(b"/first", 0, b"first"), Ok(5));
    assert_eq!(write_mounted_file(b"/alias", 12, b"tail"), Ok(4));
    let mut content = [0; 32];
    assert_eq!(rootfs::lstat(b"/alias").unwrap().st_size, 16);
    assert_eq!(read_mounted_file(b"/alias", 0, &mut content), Ok(16));
    assert_eq!(&content[..16], b"firstine\0\0\0\0tail");
    let payload = vec![b'w'; 250 * 1024];
    let offset = BLOCK_BYTES as i64;
    let payload_len = payload.len() as i64;
    let operations = log.operations().len();
    for batch in 0..12 {
        assert_eq!(
            write_mounted_file(b"/alias", offset + batch * payload_len, &payload),
            Ok(payload.len())
        );
    }
    assert_eq!(log.operations().len(), operations);
    let next = offset + 12 * payload_len;
    let old_space = mounted_space();
    log.fail(2, Errno::ENOSPC);
    assert_eq!(write_mounted_file(b"/first", next, &payload), Err(Errno::ENOSPC));
    assert_eq!(mounted_space(), old_space);
    assert_eq!(rootfs::lstat(b"/alias").unwrap().st_size, next as u64);
    assert_eq!(read_mounted_file(b"/alias", 0, &mut content), Ok(32));
    assert_eq!(&content[..16], b"firstine\0\0\0\0tail");
    assert_eq!(write_mounted_file(b"/first", next, &payload), Ok(payload.len()));
    rootfs::sync_persistence().unwrap();
    let expected = mounted_space();
    mount_journal_after_cut(&checkpoint.image(), &log.image());
    assert_eq!(mounted_space(), expected);
    let stat = rootfs::lstat(b"/first").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (inode, 3, (next + payload_len) as u64));
    assert_eq!(read_mounted_file(b"/alias", 0, &mut content), Ok(32));
    assert_eq!(&content[..16], b"firstine\0\0\0\0tail");
    assert_eq!(
        read_mounted_file(b"/retired", next + payload_len - 32, &mut content),
        Ok(32)
    );
    assert_eq!(content, [b'w'; 32]);
    rootfs::reset();
}

#[test]
fn live_tail_backpressure_keeps_the_earlier_bytes_syncable() {
    let (backing, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let base_image = backing.image();
    let journal = Storage::default();
    mount_journal(&backing, &journal, true);
    let mut refused_at = None;
    let block_bytes = BLOCK_BYTES as i64;
    for block in 1..=2049 {
        let at = block * block_bytes;
        match write_mounted_file(b"/alias", at, b"x") {
            Ok(1) => {}
            Err(Errno::EAGAIN) => {
                refused_at = Some(at);
                break;
            }
            result => panic!("unexpected result at block {block}: {result:?}"),
        }
    }
    let refused_at = refused_at.expect("the bounded live tail should fill");
    let size = refused_at - block_bytes + 1;
    assert_eq!(
        rootfs::lstat(b"/alias").unwrap().st_size,
        size as u64
    );
    assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
    rootfs::sync_persistence().unwrap();
    assert_eq!(backing.image(), base_image);
    let synced_space = mounted_space();
    let journal_image = journal.image();
    mount_journal_after_cut(&base_image, &journal_image);
    let stat = rootfs::lstat(b"/alias").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (inode, 3, size as u64));
    let mut byte = [0];
    assert_eq!(read_mounted_file(b"/first", size - 1, &mut byte), Ok(1));
    assert_eq!(byte, [b'x']);
    assert_eq!(mounted_space(), synced_space);

    let successor = Storage::default();
    let successor_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(successor.clone()),
        Box::new(successor_log.clone()),
        TARGET,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(write_mounted_file(b"/retired", refused_at, b"y"), Ok(1));
    rootfs::sync_persistence().unwrap();
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(
        Box::new(Storage::from_image(successor.image())),
        Box::new(Storage::from_image(successor_log.image())),
        TARGET,
        false,
    )
    .unwrap();
    assert_eq!(read_mounted_file(b"/alias", refused_at, &mut byte), Ok(1));
    assert_eq!(byte, [b'y']);
    assert_eq!(journal.image(), journal_image);
    rootfs::reset();
}

#[test]
fn mounted_journal_can_checkpoint_under_live_tail_pressure() {
    let (base, inode) = base_volume(DEFAULT_VOLUME_BLOCKS);
    let log = Storage::default();
    rootfs::mount_kifs_v3_journaled(
        Box::new(base.clone()), Box::new(log.clone()), BASE, true,
    ).unwrap();
    let source = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    for offset in [0, 1] {
        assert_eq!(rootfs::write(source, offset, b"s", |_, _| Err(Errno::EIO)), Ok(1));
    }
    rootfs::sync_persistence().unwrap();

    let mut refused = false;
    let mut names = Vec::new();
    for i in 0..4096u32 {
        let name = format!("/spread-{i:04}");
        let handle = match rootfs::open(name.as_bytes(), O_CREAT | O_RDWR, 0o640, 0, 0) {
            Ok(handle) => handle,
            Err(Errno::EAGAIN) => {
                refused = true;
                break;
            }
            result => panic!("unexpected open result at {i}: {result:?}"),
        };
        let result = rootfs::write(handle, 0, b"x", |_, _| Err(Errno::EIO));
        assert!(rootfs::release_handle(handle));
        match result {
            Ok(1) => names.push(name),
            Err(Errno::EAGAIN) => {
                refused = true;
                break;
            }
            result => panic!("unexpected write result at {i}: {result:?}"),
        }
    }
    assert!(refused, "expected the live tail to reach backpressure");
    assert_eq!(rootfs::kifs_compaction_needed(), Ok(true));
    rootfs::sync_persistence().unwrap();
    let free = rootfs::statfs(b"/").unwrap().f_bfree;
    let predecessor = (base.image(), log.image());
    let export = Storage::default();
    rootfs::compact_kifs_v3(export.clone()).unwrap();
    assert_eq!((base.image(), log.image()), predecessor);
    let volume = KifsVolume::open(export, BASE).unwrap();
    let usage = volume.usage();
    assert_eq!(usage.capacity_blocks - usage.allocated_blocks(), free as u64);
    let mut exported = KifsNamespace::open(volume).unwrap();
    let (alias, record) = exported.lookup(ROOT_INODE, b"alias").unwrap().unwrap();
    assert_eq!((alias, record.links), (inode, 3));
    let last_name = names.last().unwrap().as_bytes().strip_prefix(b"/").unwrap();
    let (last, _) = exported.lookup(ROOT_INODE, last_name).unwrap().unwrap();
    let mut byte = [0];
    assert_eq!(exported.read_file(last, 0, &mut byte), Ok(1));
    assert_eq!(byte, [b'x']);
    let refused_target = Storage::default();
    refused_target.fail(0, Errno::ENOSPC);
    assert_eq!(
        rootfs::rotate_kifs_v3_journal(
            Box::new(refused_target), Box::new(Storage::default()), TARGET,
            |_| panic!("failed checkpoint reached activation"),
        ),
        Err(Errno::ENOSPC)
    );
    assert_eq!((base.image(), log.image()), predecessor);
    let checkpoint = Storage::default();
    let successor_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(checkpoint.clone()), Box::new(successor_log.clone()), TARGET, |_| Ok(()),
    )
    .unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    let stat = rootfs::fstat(source).unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink), (inode, 3));
    // 2026-11-30: The data and index stream must use fewer positioned
    // writes than a block-at-a-time copy while publishing roots afterward.
    let operations = checkpoint.operations();
    let payload_writes = operations
        .iter()
        .take_while(|edge| matches!(edge, Edge::Write(_)))
        .count();
    assert!(payload_writes > 0 && payload_writes < names.len() / 2);
    assert_eq!(
        operations[payload_writes..],
        [
            Edge::Flush,
            Edge::Write(BLOCK_BYTES as u64),
            Edge::Flush,
            Edge::Write(0),
            Edge::Flush,
        ]
    );

    // Extend the same block twice so the second write is still buffered.
    assert_eq!(rootfs::write(source, 8, b"p", |_, _| Err(Errno::EIO)), Ok(1));
    assert_eq!(rootfs::write(source, 10, b"q", |_, _| Err(Errno::EIO)), Ok(1));
    rootfs::sync_persistence().unwrap();
    let identity = [60; 32];
    let checkpoint = Storage::default();
    let successor_log = Storage::default();
    rootfs::rotate_kifs_v3_journal(
        Box::new(checkpoint.clone()), Box::new(successor_log.clone()), identity, |_| Ok(()),
    ).unwrap();
    assert!(rootfs::release_handle(source));
    rootfs::reset();
    rootfs::mount_kifs_v3_journaled(Box::new(checkpoint), Box::new(successor_log), identity, false).unwrap();
    assert_eq!(rootfs::statfs(b"/").unwrap().f_bfree, free);
    let stat = rootfs::lstat(b"/alias").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink, stat.st_size), (inode, 3, 11));
    let mut content = [0; 11];
    assert_eq!(rootfs::read_file_at(b"/first", 0, &mut content, |_, _| Err(Errno::EIO)), Ok(11));
    assert_eq!(&content, b"ssselinep\0q");
    let mut byte = [0];
    for name in [names.first().unwrap(), names.last().unwrap()] {
        assert_eq!(rootfs::read_file_at(name.as_bytes(), 0, &mut byte, |_, _| Err(Errno::EIO)), Ok(1));
        assert_eq!(byte, [b'x']);
    }
    rootfs::reset();
}
