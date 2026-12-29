use runtime_core::kifs_v3::{
    BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, KifsNamespace, KifsVolume, Timestamp,
};
use runtime_core::positioned_storage::PositionedStorage;
use runtime_core::rootfs;
use std::sync::{Arc, Mutex};
use wasm_posix_shared::Errno;

const ID: [u8; 32] = [71; 32];
const SAVED: &[u8] = b"/saved";
const ROOT_RECORD_BYTES: usize = 168;
static MOUNT: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
enum WriteCut {
    Offset(u64, Errno),
    Root(usize),
}

#[derive(Default)]
struct Disk {
    // A crash keeps completed flushes and any injected torn prefix.
    live: Vec<u8>,
    durable: Vec<u8>,
    writes: usize,
    written_bytes: usize,
    read_bytes: usize,
    root_writes: usize,
    write_cut: Option<WriteCut>,
    flush_cut: Option<usize>,
    order_fences: Option<Vec<Vec<u8>>>,
}

#[derive(Clone, Default)]
struct Storage(Arc<Mutex<Disk>>);

impl Storage {
    fn from_durable(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Disk {
            live: bytes.clone(),
            durable: bytes,
            ..Disk::default()
        })))
    }

    fn durable(&self) -> Vec<u8> {
        self.0.lock().unwrap().durable.clone()
    }

    fn mount(&self) {
        rootfs::mount_kifs_v3(Box::new(self.clone()), ID).unwrap();
    }

    fn recover(&self) -> Self {
        let recovered = Self::from_durable(self.durable());
        KifsVolume::open(recovered.clone(), ID)
            .unwrap()
            .verify()
            .unwrap();
        recovered.mount();
        recovered
    }

    fn io(&self) -> (usize, usize) {
        let disk = self.0.lock().unwrap();
        (disk.read_bytes, disk.writes)
    }
}

impl PositionedStorage for Storage {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.lock().unwrap().live.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        let start = offset as usize;
        output.copy_from_slice(
            disk.live
                .get(start..start + output.len())
                .ok_or(Errno::EIO)?,
        );
        disk.read_bytes += output.len();
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, input: &[u8]) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        disk.writes += 1;
        disk.written_bytes += input.len();
        let root = offset < (2 * BLOCK_BYTES) as u64;
        disk.root_writes += usize::from(root);
        let failure = match disk.write_cut {
            Some(WriteCut::Offset(at, error)) if at == offset => Some(error),
            Some(WriteCut::Root(call)) if root && call == disk.root_writes => Some(Errno::EIO),
            _ => None,
        };
        let start = offset as usize;
        let bytes = if failure.is_some() {
            &input[..input.len().min(73)]
        } else {
            input
        };
        let end = start + bytes.len();
        if disk.live.len() < end {
            disk.live.resize(end, 0);
        }
        disk.live[start..end].copy_from_slice(bytes);
        if let Some(error) = failure {
            if disk.durable.len() < end {
                disk.durable.resize(end, 0);
            }
            disk.durable[start..end].copy_from_slice(bytes);
            return Err(error);
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        let mut disk = self.0.lock().unwrap();
        if let Some(remaining) = &mut disk.flush_cut {
            if *remaining == 0 {
                return Err(Errno::ENOSPC);
            }
            *remaining -= 1;
        }
        let bytes = disk.live.clone();
        if let Some(fences) = &mut disk.order_fences {
            fences.push(bytes);
        } else {
            disk.durable = bytes;
        }
        Ok(())
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.lock().unwrap().live.truncate(length as usize);
        Ok(())
    }
}

fn seed() -> Storage {
    let storage = Storage::default();
    KifsNamespace::format(
        storage.clone(),
        DEFAULT_VOLUME_BLOCKS,
        ID,
        Timestamp {
            seconds: 100,
            nanoseconds: 0,
        },
    )
    .unwrap();
    storage.mount();
    assert_eq!(write(0, &[11; BLOCK_BYTES]), Ok(BLOCK_BYTES));
    rootfs::link(SAVED, b"/alias").unwrap();
    rootfs::sync_persistence().unwrap();
    storage
}

fn write(offset: i64, bytes: &[u8]) -> Result<usize, Errno> {
    rootfs::write_file_at(SAVED, offset, bytes, 0o640, false, |_, _| Err(Errno::EIO))
}

fn read(offset: i64, bytes: &mut [u8]) -> Result<usize, Errno> {
    rootfs::read_file_at(SAVED, offset, bytes, |_, _| Err(Errno::EIO))
}

fn free_blocks() -> u64 {
    rootfs::statfs(b"/").unwrap().f_bfree
}

#[test]
fn automatic_publication_reports_quota_before_the_next_mutation() {
    let _mount = MOUNT.lock().unwrap();
    for fail_index in [true, false] {
        let storage = seed();
        let durable = storage.durable();
        for value in 0..64 {
            assert_eq!(write(25, &[value]), Ok(1));
        }
        {
            let mut disk = storage.0.lock().unwrap();
            if fail_index {
                disk.write_cut = Some(WriteCut::Offset(disk.live.len() as u64, Errno::ENOSPC));
            } else {
                disk.flush_cut = Some(0);
            }
        }
        let mut byte = [0];
        assert_eq!(write(25, &[64]), Err(Errno::ENOSPC));
        assert_eq!(read(25, &mut byte), Ok(1));
        assert_eq!(byte, [63]);
        assert_eq!(rootfs::sync_persistence(), Err(Errno::ENOSPC));
        assert_eq!(&storage.durable()[..durable.len()], &durable);

        {
            let mut disk = storage.0.lock().unwrap();
            disk.write_cut = None;
            disk.flush_cut = None;
        }
        assert_eq!(write(25, &[64]), Ok(1));
        rootfs::sync_persistence().unwrap();
        storage.recover();
        assert_eq!(read(25, &mut byte), Ok(1));
        assert_eq!(byte, [64]);
        rootfs::reset();
    }
}

#[test]
fn ordered_automatic_publications_recover_across_two_groups() {
    let _mount = MOUNT.lock().unwrap();
    let storage = seed();
    let acknowledged = storage.durable();
    let inode = rootfs::lstat(SAVED).unwrap().st_ino;
    let initial_free = free_blocks();
    let names: [&[u8]; 3] = [b"/alias", b"/a001", b"/a002"];
    storage.0.lock().unwrap().order_fences = Some(Vec::new());

    // 2026-11-30: Issue two automatic checkpoints after a returned sync.
    // Record each barrier without making it durable in the crash model.
    for group in 1..=2 {
        let offset = (group * BLOCK_BYTES) as i64;
        assert_eq!(write(offset, &[group as u8; 31]), Ok(31));
        rootfs::rename(names[group - 1], names[group]).unwrap();
        for i in 0..62 {
            rootfs::set_now(300 + group as i64, i);
            assert_eq!(write(16, &[i as u8]), Ok(1));
        }
    }
    // The next mutation triggers the second checkpoint, then rejects a
    // duplicate link. There are no additional edits for fsync to publish.
    assert_eq!(rootfs::link(SAVED, names[2]), Err(Errno::EEXIST));
    assert_eq!(storage.durable(), acknowledged);
    let fences = storage.0.lock().unwrap().order_fences.take().unwrap();
    assert_eq!(fences.len(), 6);
    rootfs::sync_persistence().unwrap();
    // 2026-11-30: Changing the host primitive alone would let this fsync
    // return success with all ordered writes still outside the durable image.
    assert_eq!(storage.durable(), acknowledged);

    assert_eq!(write(17, &[91]), Ok(1));
    rootfs::sync_persistence().unwrap();
    let synced = storage.durable();

    let verify = |image, group: usize, explicit| {
        let reopened = Storage::from_durable(image);
        KifsVolume::open(reopened.clone(), ID)
            .unwrap()
            .verify()
            .unwrap();
        reopened.mount();
        let mut contents = [0; 2 * BLOCK_BYTES + 31];
        let mut expected = [0; 2 * BLOCK_BYTES + 31];
        expected[..BLOCK_BYTES].fill(11);
        for data in 1..=group {
            let offset = data * BLOCK_BYTES;
            expected[offset..offset + 31].fill(data as u8);
        }
        if group > 0 {
            expected[16] = 61;
        }
        if explicit {
            expected[17] = 91;
        }
        let len = if group == 0 {
            BLOCK_BYTES
        } else {
            group * BLOCK_BYTES + 31
        };
        assert_eq!(read(0, &mut contents), Ok(len));
        assert_eq!(contents, expected);
        let stat = rootfs::lstat(SAVED).unwrap();
        assert_eq!(
            (stat.st_ino, stat.st_nlink, stat.st_size),
            (inode, 2, len as u64)
        );
        for (index, name) in names.iter().enumerate() {
            assert_eq!(
                rootfs::lstat(name).map(|entry| entry.st_ino),
                if index == group { Ok(inode) } else { Err(Errno::ENOENT) },
            );
        }
        assert_eq!(free_blocks(), initial_free - group as u64);
        rootfs::reset();
    };

    verify(acknowledged.clone(), 0, false);
    for (index, group) in fences.chunks_exact(3).enumerate() {
        let prior = if index == 0 {
            &acknowledged
        } else {
            &fences[index * 3 - 1]
        };
        // A cut can retain part of the new data and index before the first
        // root is submitted. No prior acknowledged bytes need to be replaced.
        let middle = (prior.len() + group[0].len()) / 2;
        verify(group[0][..middle].to_vec(), index, false);
        verify(group[0].clone(), index, false);
        for phase in 1..=2 {
            let prior = &group[phase - 1];
            let submitted = &group[phase];
            verify(submitted.clone(), index + 1, false);
            let offset = [0, BLOCK_BYTES]
                .into_iter()
                .find(|&at| {
                    prior[at..at + ROOT_RECORD_BYTES] != submitted[at..at + ROOT_RECORD_BYTES]
                })
                .unwrap();
            // Hold every earlier barrier. Tear the one root write in the
            // current barrier, in either direction, before it reaches storage.
            for (start, end) in [(0, 73), (73, ROOT_RECORD_BYTES)] {
                let mut image = prior.clone();
                image[offset + start..offset + end]
                    .copy_from_slice(&submitted[offset + start..offset + end]);
                verify(image, index + usize::from(phase == 2), false);
            }
        }
    }

    verify(synced.clone(), 2, true);
    for offset in [0, BLOCK_BYTES] {
        let mut one_root = synced.clone();
        one_root[offset..offset + ROOT_RECORD_BYTES].fill(0);
        verify(one_root, 2, true);
    }

    // A complete later root with none of the ordered payload can fall
    // outside the acknowledged image. The test relies on actual ordering.
    let mut reordered = acknowledged;
    reordered[..2 * BLOCK_BYTES].copy_from_slice(&fences[5][..2 * BLOCK_BYTES]);
    assert!(matches!(
        KifsVolume::open(Storage::from_durable(reordered), ID),
        Err(Errno::EIO)
    ));
}

#[test]
fn repeated_writes_observe_metadata_changes_through_another_handle() {
    use wasm_posix_shared::flags::O_RDWR;

    let _mount = MOUNT.lock().unwrap();
    let storage = seed();
    let original = rootfs::open(SAVED, O_RDWR, 0, 0, 0).unwrap();
    let alias = rootfs::open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
    let inode = rootfs::lstat(SAVED).unwrap().st_ino;
    let original_free = free_blocks();
    let positioned = |offset, bytes: &[u8]| {
        rootfs::write(original, offset, bytes, |_, _| Err(Errno::EIO))
    };
    assert_eq!(positioned(BLOCK_BYTES as i64, b"first"), Ok(5));
    assert_eq!(rootfs::size(alias), Ok(BLOCK_BYTES as i64 + 5));
    assert_eq!(free_blocks(), original_free - 1);

    rootfs::truncate_handle(alias, 8, |_, _| Err(Errno::EIO)).unwrap();
    rootfs::chmod(b"/alias", 0o6751).unwrap();
    assert_eq!(rootfs::size(original), Ok(8));
    assert_eq!(positioned(rootfs::size(original).unwrap(), b"end"), Ok(3));
    assert_eq!(rootfs::size(alias), Ok(11));
    let stat = rootfs::lstat(b"/alias").unwrap();
    assert_eq!((stat.st_ino, stat.st_nlink, stat.st_mode & 0o7777), (inode, 2, 0o751));
    assert_eq!(free_blocks(), original_free);

    rootfs::release_handle(original);
    rootfs::release_handle(alias);
    rootfs::sync_persistence().unwrap();
    storage.recover();
    let mut bytes = [0; 12];
    assert_eq!(read(0, &mut bytes), Ok(11));
    assert_eq!(&bytes[..8], &[11; 8]);
    assert_eq!(&bytes[8..11], b"end");
    let reopened = rootfs::lstat(SAVED).unwrap();
    assert_eq!((reopened.st_ino, reopened.st_nlink, reopened.st_mode), (inode, 2, stat.st_mode));
    assert_eq!(free_blocks(), original_free);
    rootfs::reset();
}

#[test]
fn cached_directory_prefixes_follow_mode_and_name_changes() {
    let _mount = MOUNT.lock().unwrap();
    let storage = seed();
    rootfs::mkdir(b"/directory", 0o755, 0, 0).unwrap();
    rootfs::link(SAVED, b"/directory/file").unwrap();
    let directory = rootfs::lstat(b"/directory").unwrap();
    let file = rootfs::lstat(b"/directory/file").unwrap();
    let end = i64::try_from(file.st_size).unwrap();
    rootfs::sync_persistence().unwrap();
    let committed = storage.durable();
    let original_free = free_blocks();
    let next_payload = storage.0.lock().unwrap().live.len() as u64;
    storage.0.lock().unwrap().write_cut = Some(WriteCut::Offset(next_payload, Errno::ENOSPC));

    // 2026-11-29: A short append to backing storage must leave primed
    // lookups, quota accounting and the acknowledged image at the old state.
    assert_eq!(write(end, b"edit"), Err(Errno::ENOSPC));
    let after_failure = rootfs::lstat(b"/directory/file").unwrap();
    assert_eq!(after_failure.st_ino, file.st_ino);
    assert_eq!(after_failure.st_size, file.st_size);
    assert_eq!(after_failure.st_nlink, file.st_nlink);
    assert_eq!(free_blocks(), original_free);
    assert_eq!(read(end, &mut [0; 4]), Ok(0));
    assert_eq!(&storage.durable()[..committed.len()], &committed);

    storage.0.lock().unwrap().write_cut = None;
    assert_eq!(write(end, b"edit"), Ok(4));
    let after_write = rootfs::lstat(b"/directory/file").unwrap();
    assert_eq!(after_write.st_ino, file.st_ino);
    assert_eq!(after_write.st_size, file.st_size + 4);
    assert_eq!(free_blocks(), original_free - 1);

    rootfs::chmod(b"/directory", 0o711).unwrap();
    assert_eq!(rootfs::lstat(b"/directory").unwrap().st_mode & 0o7777, 0o711);
    rootfs::rename(b"/directory", b"/moved").unwrap();
    assert_eq!(rootfs::lstat(b"/directory/file").err(), Some(Errno::ENOENT));
    assert_eq!(rootfs::lstat(b"/moved").unwrap().st_ino, directory.st_ino);
    assert_eq!(rootfs::lstat(b"/moved/file").unwrap().st_ino, file.st_ino);

    rootfs::sync_persistence().unwrap();
    storage.recover();
    assert_eq!(rootfs::lstat(b"/directory/file").err(), Some(Errno::ENOENT));
    assert_eq!(rootfs::lstat(b"/moved").unwrap().st_mode & 0o7777, 0o711);
    let reopened = rootfs::lstat(b"/moved/file").unwrap();
    assert_eq!(reopened.st_ino, file.st_ino);
    assert_eq!(reopened.st_size, file.st_size + 4);
    assert_eq!(reopened.st_nlink, file.st_nlink);
    assert_eq!(free_blocks(), original_free - 1);
    let mut contents = [0; 4];
    assert_eq!(read(end, &mut contents), Ok(4));
    assert_eq!(&contents, b"edit");
    rootfs::reset();
}

/// After any image. An earlier change time would be moved there.
const LATER: i64 = 2_000_000_000;

#[test]
fn repeated_partial_writes_reuse_authenticated_bytes_and_submit_each_replacement() {
    let _mount = MOUNT.lock().unwrap();
    for error in [Errno::EIO, Errno::ENOSPC] {
        let storage = seed();
        let original_free = free_blocks();
        rootfs::set_now(LATER, 1);
        assert_eq!(write(25, b"first"), Ok(5));
        let second_slot = storage.0.lock().unwrap().live.len() as u64;
        let (reads, writes) = storage.io();
        rootfs::set_now(LATER, 2);
        assert_eq!(write(25, b"later"), Ok(5));
        assert_eq!(storage.io(), (reads, writes + 1));

        let (end, submitted) = {
            let disk = storage.0.lock().unwrap();
            (disk.live.len(), disk.written_bytes)
        };
        rootfs::set_now(LATER, 3);
        assert_eq!(write(64, &[82; 100]), Ok(100));
        assert_eq!(storage.io(), (reads, writes + 2));
        {
            let disk = storage.0.lock().unwrap();
            assert_eq!(disk.live.len(), end);
            assert_eq!(disk.written_bytes - submitted, 164 - 25);
        }

        // Independently persisting a torn patch to the spare must preserve both
        // the current live bytes and the earlier acknowledged durable root.
        storage.0.lock().unwrap().write_cut = Some(WriteCut::Offset(second_slot + 64, error));
        // 2026-11-28: Force a distinct inode edit in the failing operation.
        rootfs::set_now(LATER, 4);
        assert_eq!(write(200, b"x"), Err(error));
        let stat = rootfs::lstat(SAVED).unwrap();
        assert_eq!((stat.st_mtime_sec, stat.st_mtime_nsec), (LATER, 3));
        assert_eq!((stat.st_ctime_sec, stat.st_ctime_nsec), (LATER, 3));
        assert_eq!(rootfs::lstat(b"/alias").unwrap().st_ino, stat.st_ino);
        let mut bytes = [0; BLOCK_BYTES];
        let mut expected = [11; BLOCK_BYTES];
        expected[25..30].copy_from_slice(b"later");
        expected[64..164].fill(82);
        assert_eq!(read(0, &mut bytes), Ok(BLOCK_BYTES));
        assert_eq!(bytes, expected);
        let mut durable = KifsVolume::open(Storage::from_durable(storage.durable()), ID).unwrap();
        durable.verify().unwrap();
        let mut namespace = KifsNamespace::open(durable).unwrap();
        let inode = namespace.lookup(1, b"saved").unwrap().unwrap().0;
        assert_eq!(namespace.read_file(inode, 0, &mut bytes), Ok(BLOCK_BYTES));
        assert_eq!(bytes, [11; BLOCK_BYTES]);

        storage.0.lock().unwrap().write_cut = None;
        rootfs::set_now(LATER, 5);
        assert_eq!(write(200, b"y"), Ok(1));
        expected[200] = b'y';
        rootfs::sync_persistence().unwrap();
        storage.recover();
        assert_eq!(read(0, &mut bytes), Ok(BLOCK_BYTES));
        assert_eq!(bytes, expected);
        let reopened = rootfs::lstat(SAVED).unwrap();
        assert_eq!((reopened.st_ino, reopened.st_nlink), (stat.st_ino, 2));
        assert_eq!((reopened.st_mtime_sec, reopened.st_mtime_nsec), (LATER, 5));
        assert_eq!((reopened.st_ctime_sec, reopened.st_ctime_nsec), (LATER, 5));
        assert_eq!(free_blocks(), original_free);
        rootfs::reset();
    }
}

#[test]
fn namespace_and_accounting_recover_together_after_publication_faults() {
    let _mount = MOUNT.lock().unwrap();
    let original = seed();
    let inode = rootfs::lstat(SAVED).unwrap().st_ino;
    let original_free = free_blocks();
    let original_bytes = original.durable();
    let tail = (BLOCK_BYTES + 19) as i64;

    let mutate = || {
        assert_eq!(write(tail, b"next"), Ok(4));
        rootfs::link(SAVED, b"/extra").unwrap();
        rootfs::rename(b"/alias", b"/moved").unwrap();
    };
    let check = |new, free| {
        let mut bytes = [0; BLOCK_BYTES + 23];
        let len = if new { bytes.len() } else { BLOCK_BYTES };
        assert_eq!(read(0, &mut bytes), Ok(len));
        assert_eq!(&bytes[..BLOCK_BYTES], &[11; BLOCK_BYTES]);
        assert_eq!(&bytes[BLOCK_BYTES..BLOCK_BYTES + 19], &[0; 19]);
        assert_eq!(
            &bytes[BLOCK_BYTES + 19..],
            if new { b"next" } else { &[0; 4] }
        );
        let stat = rootfs::lstat(SAVED).unwrap();
        assert_eq!(
            (stat.st_ino, stat.st_size, stat.st_nlink),
            (inode, len as u64, if new { 3 } else { 2 })
        );
        assert_eq!(
            rootfs::lstat(if new { b"/moved" } else { b"/alias" })
                .unwrap()
                .st_ino,
            inode
        );
        assert_eq!(
            rootfs::lstat(if new { b"/alias" } else { b"/moved" }).err(),
            Some(Errno::ENOENT)
        );
        if new {
            assert_eq!(rootfs::lstat(b"/extra").unwrap().st_ino, inode);
        } else {
            assert_eq!(rootfs::lstat(b"/extra").err(), Some(Errno::ENOENT));
        }
        assert_eq!(free_blocks(), free);
    };

    for error in [Errno::ENOSPC, Errno::EIO] {
        let storage = original.recover();
        let end = storage.0.lock().unwrap().live.len() as u64;
        storage.0.lock().unwrap().write_cut = Some(WriteCut::Offset(end, error));
        assert_eq!(write(tail, b"next"), Err(error));
        check(false, original_free);
        assert_eq!(
            &storage.durable()[..2 * BLOCK_BYTES],
            &original_bytes[..2 * BLOCK_BYTES]
        );
        // Try again on the same owner.
        storage.0.lock().unwrap().write_cut = None;
        mutate();
        let next_free = free_blocks();
        assert_eq!(next_free, original_free - 1);
        rootfs::sync_persistence().unwrap();
        storage.recover();
        check(true, next_free);
    }

    for cut in 0..=5 {
        let storage = original.recover();
        mutate();
        let next_free = free_blocks();
        {
            let mut disk = storage.0.lock().unwrap();
            disk.root_writes = 0;
            match cut {
                0 => disk.write_cut = Some(WriteCut::Offset(disk.live.len() as u64, Errno::EIO)),
                1 => disk.flush_cut = Some(0),
                2 => disk.write_cut = Some(WriteCut::Root(1)),
                3 => disk.flush_cut = Some(1),
                4 => disk.write_cut = Some(WriteCut::Root(2)),
                5 => disk.flush_cut = Some(2),
                _ => unreachable!(),
            }
        }
        let error = if cut % 2 == 0 {
            Errno::EIO
        } else {
            Errno::ENOSPC
        };
        assert_eq!(rootfs::sync_persistence(), Err(error));
        let committed = cut >= 4;
        if cut < 2 {
            let failed_bytes = storage.durable();
            assert_eq!(
                &failed_bytes[..2 * BLOCK_BYTES],
                &original_bytes[..2 * BLOCK_BYTES]
            );
            let failed_snapshot = Storage::from_durable(failed_bytes);
            KifsVolume::open(failed_snapshot, ID)
                .unwrap()
                .verify()
                .unwrap();
            check(true, next_free);
            {
                let mut disk = storage.0.lock().unwrap();
                disk.write_cut = None;
                disk.flush_cut = None;
            }
            rootfs::sync_persistence().unwrap();
            storage.recover();
        } else {
            assert_eq!(rootfs::sync_persistence(), Err(error));
            let recovered = storage.recover();
            check(committed, if committed { next_free } else { original_free });
            if !committed {
                mutate();
            }
            rootfs::sync_persistence().unwrap();
            recovered.recover();
        }
        check(true, next_free);
    }
    rootfs::reset();
}
