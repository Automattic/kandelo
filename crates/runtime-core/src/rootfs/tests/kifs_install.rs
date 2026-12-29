//! A new computer's disk, made from an image.
use super::kifs_image::{
    FILE, Hostile, Record, build_every_kind_of_entry, describe, inode, last_block, load, memory, stage,
};
use super::*;
use crate::kifs_v3::{BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, KifsVolume};
use crate::positioned_storage::PositionedStorage;

const COMPUTER: [u8; 32] = [9; 32];

/// Check an image and make a disk of it, the way a kernel does.
pub(super) fn install(image: &[u8]) -> Result<(SharedJournalStorage, SharedJournalStorage), Errno> {
    let (volume, journal) = (memory(), memory());
    check_image(image.len() as u64, image_host(image))?;
    install_image(volume.clone(), journal.clone(), COMPUTER, image_host(image))?;
    Ok((volume, journal))
}

pub(super) fn mount(volume: &SharedJournalStorage, journal: &SharedJournalStorage) -> Result<(), Errno> {
    mount_kifs_v3_journaled(Box::new(volume.clone()), Box::new(journal.clone()), COMPUTER, false)
}

#[test]
fn an_installed_image_is_a_disk_with_the_same_files() {
    let _guard = TestGuard::acquire();
    let image = {
        build_every_kind_of_entry();
        stage()
    };
    load(&image).unwrap();
    let paths = [&b"/"[..], b"/dir", b"/dir/dense", b"/link", b"/dir/fifo", b"/php", b"/big.bin"];
    let before = paths.map(describe);

    let (volume, journal) = install(&image).unwrap();
    // The two superblocks say whose disk it is, and what it remembers of its
    // image comes after the image.
    let bytes = volume.0.lock().clone();
    assert!((1..=BLOCK_BYTES).contains(&(bytes.len() - image.len())));
    assert!(bytes[2 * BLOCK_BYTES..image.len()] == image[2 * BLOCK_BYTES..]);

    mount(&volume, &journal).unwrap();
    assert_eq!(paths.map(describe), before);
    assert_eq!(statfs(b"/").unwrap().f_blocks, DEFAULT_VOLUME_BLOCKS);

    // Changes go to the journal, and a second mount finds them.
    write_file_at(b"/dir/dense", 0, b"changed", 0o600, true, &mut no_bytes()).unwrap();
    sync_persistence().unwrap();
    assert!(*volume.0.lock() == bytes);
    mount(&volume, &journal).unwrap();
    let mut read = [0; 7];
    assert_eq!(read_file_at(b"/dir/dense", 0, &mut read, no_bytes()), Ok(7));
    assert_eq!(&read, b"changed");
}

/// The copy starts another computer on this deployment, so nothing in it may
/// belong to this one.
#[test]
fn a_disk_saves_as_an_image() {
    let _guard = TestGuard::acquire();
    let image = {
        build_every_kind_of_entry();
        stage()
    };
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    write_file_at(b"/dir/dense", 0, b"changed", 0o600, true, &mut no_bytes()).unwrap();
    write_file_at(b"/deleted", 0, b"gone", 0o600, true, &mut no_bytes()).unwrap();
    let deleted = open(b"/deleted", O_RDONLY, 0, 0, 0).unwrap();
    unlink(b"/deleted").unwrap();
    let paths = [&b"/"[..], b"/dir", b"/dir/dense", b"/link", b"/dir/fifo", b"/php", b"/big.bin"];
    let before = paths.map(describe);

    let copy = memory();
    let size = export_volume(copy.clone(), None).unwrap();
    assert_eq!(size, DEFAULT_VOLUME_BLOCKS * BLOCK_BYTES as u64);
    release_handle(deleted);
    let copy = copy.0.lock().clone();
    load(&copy).unwrap();
    assert_eq!(paths.map(describe), before);
    install(&copy).unwrap();
}

#[test]
fn an_installed_image_keeps_a_larger_size_of_its_own() {
    let _guard = TestGuard::acquire();
    build_every_kind_of_entry();
    let storage = memory();
    let blocks = DEFAULT_VOLUME_BLOCKS + 7;
    set_image_capacity(blocks * BLOCK_BYTES as u64).unwrap();
    export_volume(storage.clone(), None).unwrap();
    let image = storage.0.lock().clone();
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    assert_eq!(statfs(b"/").unwrap().f_blocks, blocks);
}

/// Bytes read from the storage it wraps, and writes to it.
#[derive(Clone)]
struct Counted {
    storage: SharedJournalStorage,
    read: Arc<Mutex<u64>>,
}

impl Counted {
    fn new(storage: SharedJournalStorage) -> Self {
        Self { storage, read: Arc::new(Mutex::new(0)) }
    }
}

impl PositionedStorage for Counted {
    fn len(&mut self) -> Result<u64, Errno> {
        self.storage.len()
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        *self.read.lock() += bytes.len() as u64;
        self.storage.read_exact_at(offset, bytes)
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.storage.write_all_at(offset, bytes)
    }
    fn flush(&mut self) -> Result<(), Errno> {
        self.storage.flush()
    }
    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.storage.truncate(len)
    }
}

/// Reading 400 blocks of one file would pass this, and reading their records
/// does not.
const RECORDS_ONLY: u64 = 64 * BLOCK_BYTES as u64;

fn image_with_a_large_file() -> Vec<u8> {
    build_every_kind_of_entry();
    write_file_at(b"/large", 0, &vec![5; 400 * BLOCK_BYTES], 0o600, true, &mut no_bytes()).unwrap();
    stage()
}

#[test]
fn installing_does_not_read_what_is_in_the_files() {
    let _guard = TestGuard::acquire();
    let image = image_with_a_large_file();
    check_image(image.len() as u64, image_host(&image)).unwrap();
    let volume = Counted::new(SharedJournalStorage(Arc::new(Mutex::new(image))));
    install_image(volume.clone(), memory(), COMPUTER, no_bytes()).unwrap();
    let read = *volume.read.lock();
    assert!(read < RECORDS_ONLY, "installing read {read} bytes");
}

/// A copy checks what it reads and what storage says about each write. It does
/// not read the finished copy.
#[test]
fn a_live_export_does_not_read_its_copy_again() {
    let _guard = TestGuard::acquire();
    let image = image_with_a_large_file();
    let as_is = |uri: &[u8]| crate::IoBuffer::copy_from(uri);
    let export = || {
        let copy = Counted::new(memory());
        export_volume(copy.clone(), Some(&as_is)).unwrap();
        let read = *copy.read.lock();
        assert!(read < RECORDS_ONLY, "the export read {read} bytes of its copy");
        let copy = copy.storage.0.lock().clone();
        load(&copy).unwrap();
        assert_eq!(lstat(b"/large").unwrap().st_size, 400 * BLOCK_BYTES as u64);
    };
    load(&image).unwrap();
    export();
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    export();
}

/// Nothing reads every block of a disk when a computer starts. A damaged one
/// is found by whoever reads it, and never handed on.
#[test]
fn a_damaged_block_is_found_when_it_is_read() {
    let _guard = TestGuard::acquire();
    let image = {
        build_every_kind_of_entry();
        stage()
    };
    let mut damaged = image.clone();
    let content = (0..=255u8).collect::<Vec<_>>();
    let at = image.windows(content.len()).position(|bytes| bytes == content).unwrap();
    damaged[at] ^= 1;
    let (volume, journal) = install(&damaged).unwrap();
    mount(&volume, &journal).unwrap();
    let mut bytes = [0; 5];
    assert_eq!(read_file_at(b"/dir/sub/small", 0, &mut bytes, no_bytes()), Ok(5));
    assert_eq!(&bytes, b"small");
    assert_eq!(read_file_at(b"/dir/dense", 0, &mut bytes, no_bytes()), Err(Errno::EIO));
    // Changing part of the block would give the rest a checksum that is right.
    assert_eq!(
        write_file_at(b"/dir/dense", 1, b"x", 0o600, false, &mut no_bytes()).err(),
        Some(Errno::EIO),
    );
    assert_eq!(export_volume(memory(), None).err(), Some(Errno::EIO));
}

/// One change to a file.
#[derive(Clone, Copy, Debug)]
enum Change {
    Write(usize, usize),
    /// `ftruncate`, and `fallocate`, which only ever makes a file longer.
    Resize(usize),
    /// A small write to another file, which ends the run of writes to this one.
    Elsewhere,
}

/// An image can come from anyone, and its last block can hold bytes after the
/// end of the file. A program must read zeros there once the file is longer.
#[test]
fn bytes_after_the_end_of_a_file_never_become_part_of_it() {
    use Change::*;
    let _guard = TestGuard::acquire();
    // 5000 bytes: a hole, then 904 bytes and 3192 that are not the file's.
    let mut block = last_block();
    block[5000 - BLOCK_BYTES..].fill(0xee);
    let mut image = Hostile::new();
    image.set(Record::Block(FILE, 1), block);
    let image = image.build();
    let changes: &[&[Change]] = &[
        &[],
        &[Resize(5001)],
        &[Resize(8192)],
        &[Resize(20_000)],
        &[Resize(4500), Resize(6000)],
        // Appends: kept in a range, too long for one, and past the block.
        &[Write(5000, 3)],
        &[Write(5000, 3), Write(5003, 3), Write(5006, 3)],
        &[Write(5000, 3), Elsewhere, Write(5003, 3), Write(5100, 3)],
        &[Write(5000, 200)],
        &[Write(5000, 200), Write(5200, 3), Write(5300, 3)],
        &[Write(5000, 4000)],
        &[Write(4998, 4)],
        // Writes that leave a gap in the block, near and far.
        &[Write(5010, 4)],
        &[Write(5100, 4)],
        &[Write(8000, 4)],
        &[Write(8000, 4), Write(5500, 4)],
        &[Write(6000, 1000)],
        // Writes that leave the block behind.
        &[Write(8192, 1)],
        &[Write(8192, BLOCK_BYTES)],
        &[Write(20_000, 4)],
        &[Write(20_000, 5000)],
        // Writes inside the file, which grows afterwards.
        &[Write(4200, 3), Resize(8000)],
        &[Write(4200, 3), Write(5010, 3)],
        &[Write(4200, 3), Write(4300, 3), Write(5500, 3)],
        &[Write(4200, 500), Write(4300, 500), Write(5500, 500)],
        &[Write(4096, 904), Write(5500, 3)],
        &[Write(100, 3), Elsewhere, Write(5500, 3)],
        &[Write(4096, BLOCK_BYTES)],
    ];
    for journaled in [true, false] {
        for changes in changes {
            check_growth(&image, changes, journaled);
        }
    }
}

fn check_growth(image: &[u8], changes: &[Change], journaled: bool) {
    let context = alloc::format!("{changes:?}, journaled {journaled}");
    let mut expected = vec![0; 5000];
    expected[BLOCK_BYTES..].fill(7);
    let (volume, journal) = install(image).unwrap();
    let start = || match journaled {
        true => mount(&volume, &journal).unwrap(),
        false => mount_kifs_v3(Box::new(volume.clone()), COMPUTER).unwrap(),
    };
    start();
    let file = open(b"/dir/file", O_RDWR, 0, 0, 0).unwrap();
    for change in changes {
        match *change {
            Change::Write(at, length) => {
                let bytes = vec![9; length];
                assert_eq!(write(file, at as i64, &bytes, no_bytes()), Ok(length));
                expected.resize(expected.len().max(at + length), 0);
                expected[at..at + length].fill(9);
            }
            Change::Resize(size) => {
                truncate_handle(file, size as i64, no_bytes()).unwrap();
                expected.resize(size, 0);
            }
            Change::Elsewhere => {
                write_file_at(b"/dir/other", 0, b"x", 0o600, false, &mut no_bytes()).unwrap();
            }
        }
        assert!(content(b"/dir/file") == expected, "live: {context}");
    }
    release_handle(file);
    sync_persistence().unwrap();
    start();
    assert!(content(b"/dir/file") == expected, "after a restart: {context}");

    // The copy has whatever the block had, and the next computer grows it.
    let copy = memory();
    export_volume(copy.clone(), None).unwrap();
    let copy = copy.0.lock().clone();
    let (volume, journal) = install(&copy).unwrap();
    mount(&volume, &journal).unwrap();
    assert!(content(b"/dir/file") == expected, "in a copy: {context}");
    let file = open(b"/dir/file", O_RDWR, 0, 0, 0).unwrap();
    truncate_handle(file, 30_000, no_bytes()).unwrap();
    release_handle(file);
    expected.resize(30_000, 0);
    assert!(content(b"/dir/file") == expected, "in a longer copy: {context}");
}

fn content(path: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    let mut bytes = [1; 1000];
    loop {
        match read_file_at(path, content.len() as i64, &mut bytes, no_bytes()).unwrap() {
            0 => return content,
            count => content.extend_from_slice(&bytes[..count]),
        }
    }
}

/// A computer that has not been saved changes its files in memory instead.
#[test]
fn bytes_after_the_end_of_a_file_stay_out_of_an_unsaved_computer() {
    let _guard = TestGuard::acquire();
    let mut block = last_block();
    block[5000 - BLOCK_BYTES..].fill(0xee);
    let mut image = Hostile::new();
    image.set(Record::Block(FILE, 1), block);
    let image = image.build();
    for size in [8000, 20_000] {
        load(&image).unwrap();
        let file = open(b"/dir/file", O_RDWR, 0, 0, 0).unwrap();
        truncate_handle(file, size, image_host(&image)).unwrap();
        let mut bytes = [1; 3000];
        assert_eq!(read(file, 5000, &mut bytes, image_host(&image)), Ok(3000));
        assert!(bytes.iter().all(|byte| *byte == 0));
        release_handle(file);
    }
}

#[test]
fn a_disk_does_not_grant_setuid_to_bytes_its_image_cannot_name() {
    let _guard = TestGuard::acquire();
    let base = url_backed_image(b"https://example.invalid/big.bin", 777);
    load(&base).unwrap();
    chmod(b"/big.bin", 0o6755).unwrap();
    let image = stage();
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    assert_eq!(lstat(b"/big.bin").unwrap().st_mode & 0o7777, 0o755);
}

/// A download can be written where the disk will be. Nothing copies it again.
#[test]
fn a_volume_that_already_holds_the_image_becomes_the_disk() {
    let _guard = TestGuard::acquire();
    let image = {
        build_every_kind_of_entry();
        stage()
    };
    check_image(image.len() as u64, image_host(&image)).unwrap();
    let (volume, journal) = (SharedJournalStorage(Arc::new(Mutex::new(image.clone()))), memory());
    install_image(volume.clone(), journal.clone(), COMPUTER, no_bytes()).unwrap();
    assert!(volume.0.lock()[2 * BLOCK_BYTES..image.len()] == image[2 * BLOCK_BYTES..]);
    mount(&volume, &journal).unwrap();
    assert_eq!(statfs(b"/").unwrap().f_blocks, DEFAULT_VOLUME_BLOCKS);
}

#[test]
fn the_volume_must_be_the_checked_image() {
    let _guard = TestGuard::acquire();
    build_every_kind_of_entry();
    let other = stage();
    let image = Hostile::new().build();
    check_image(image.len() as u64, image_host(&image)).unwrap();
    let volume = SharedJournalStorage(Arc::new(Mutex::new(other)));
    assert_eq!(install_image(volume, memory(), COMPUTER, no_bytes()), Err(Errno::EIO));
}

/// Storage that stops accepting writes and flushes after `left` of them.
#[derive(Clone)]
struct Interrupted {
    storage: SharedJournalStorage,
    left: Arc<Mutex<usize>>,
}

impl Interrupted {
    fn step(&self) -> Result<(), Errno> {
        let mut left = self.left.lock();
        *left = left.checked_sub(1).ok_or(Errno::EIO)?;
        Ok(())
    }
}

impl PositionedStorage for Interrupted {
    fn len(&mut self) -> Result<u64, Errno> {
        self.storage.len()
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        self.storage.read_exact_at(offset, bytes)
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        self.step()?;
        self.storage.write_all_at(offset, bytes)
    }
    fn flush(&mut self) -> Result<(), Errno> {
        self.step()?;
        self.storage.flush()
    }
    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        self.step()?;
        self.storage.truncate(len)
    }
}

#[test]
fn an_interrupted_install_never_mounts_as_a_different_disk() {
    let _guard = TestGuard::acquire();
    let image = &Hostile::new().build()[..];
    let (mut finished, mut was_image, mut adopted, mut mounted) = (false, false, false, false);
    for allowed in 0..2000 {
        let (volume, journal) = (memory(), memory());
        let left = Arc::new(Mutex::new(allowed));
        let interrupt = |storage: &SharedJournalStorage| Interrupted {
            storage: storage.clone(),
            left: left.clone(),
        };
        check_image(image.len() as u64, image_host(image)).unwrap();
        let result =
            install_image(interrupt(&volume), interrupt(&journal), COMPUTER, image_host(image));
        if result.is_ok() {
            mount(&volume, &journal).unwrap();
            finished = true;
            break;
        }
        if mount(&volume, &journal).is_ok() {
            // Everything was written and only the last flush is missing.
            assert_eq!(lstat(b"/dir/file").unwrap().st_size, 5000);
            mounted = true;
        }
        // The volume is unfinished, the image, or this computer's disk.
        let image = KifsVolume::open(volume.clone(), [0; 32]).is_ok();
        let disk = KifsVolume::open(volume, COMPUTER).is_ok();
        assert!(!(image && disk), "after {allowed} steps");
        // It becomes a disk once, and only a disk mounts.
        assert!(!adopted || disk, "after {allowed} steps");
        assert!(!mounted || disk, "after {allowed} steps");
        adopted = disk;
        was_image |= image;
    }
    assert!(finished && adopted && was_image);
}

#[test]
fn a_file_with_a_hole_at_its_end_installs() {
    let _guard = TestGuard::acquire();
    let mut image = Hostile::new();
    image.set(Record::Inode(FILE), inode(S_IFREG | 0o644, 1, 3 * BLOCK_BYTES as u64 - 5, 0, 1));
    install(&image.build()).unwrap();
}

/// A host changes a new computer's disk before anything runs on it.
#[test]
fn a_host_can_give_a_directory_an_owner_and_a_mode() {
    let _guard = TestGuard::acquire();
    let (volume, journal) = install(&{
        build_every_kind_of_entry();
        stage()
    }).unwrap();
    mount(&volume, &journal).unwrap();
    let directory = |path: &[u8]| {
        let stat = lstat(path).unwrap();
        (stat.st_mode, stat.st_uid, stat.st_gid)
    };
    prepare_directory(b"/home/maker", 0o750, 1000, 1001).unwrap();
    assert_eq!(directory(b"/home"), (S_IFDIR | 0o755, 0, 0));
    assert_eq!(directory(b"/home/maker"), (S_IFDIR | 0o750, 1000, 1001));
    // A directory that is there keeps what is in it.
    prepare_directory(b"/dir", 0o1777, 7, 8).unwrap();
    assert_eq!(directory(b"/dir"), (S_IFDIR | 0o1777, 7, 8));
    assert!(lstat(b"/dir/dense").is_ok());
    prepare_directory(b"/", 0o700, 0, 0).unwrap();
    assert_eq!(directory(b"/"), (S_IFDIR | 0o700, 0, 0));
    // A link to a directory stays a link.
    symlink(b"/dir", b"/to-dir", 0, 0).unwrap();
    prepare_directory(b"/to-dir", 0o755, 3, 4).unwrap();
    assert_eq!(directory(b"/dir"), (S_IFDIR | 0o755, 3, 4));
    assert_eq!(lstat(b"/to-dir").unwrap().st_mode & S_IFMT, S_IFLNK);
    assert_eq!(prepare_directory(b"/dir/dense", 0o755, 0, 0), Err(Errno::ENOTDIR));
}

/// A new computer has its image checked, and then a disk with the files in it.
/// An unsaved one reads the image. The list of files never comes into memory.
#[test]
fn a_new_computer_starts_without_a_list_of_its_files() {
    let _guard = TestGuard::acquire();
    for number in 0..3000 {
        let name = alloc::format!("/file-with-a-long-name-{number}");
        write_file_at(name.as_bytes(), 0, b"", 0o644, true, no_bytes()).unwrap();
    }
    let image = stage();
    let (volume, journal) = install(&image).unwrap();
    assert!(metadata_budget_usage().0 < 4096, "{:?}", metadata_budget_usage());
    mount(&volume, &journal).unwrap();
    let started = || {
        assert!(metadata_budget_usage().0 < 16 * 1024, "{:?}", metadata_budget_usage());
        assert!(lstat(b"/file-with-a-long-name-2999").is_ok());
    };
    started();
    load_image(image.len() as u64, image_host(&image)).unwrap();
    started();
}

/// Emptying a file whose bytes are elsewhere needs none of them, so it is a
/// file of the disk's own from then on.
#[test]
fn a_disk_can_replace_what_is_in_a_deferred_file() {
    let _guard = TestGuard::acquire();
    let (volume, journal) = install(&{
        build_every_kind_of_entry();
        stage()
    }).unwrap();
    mount(&volume, &journal).unwrap();
    assert!(lazy_info(b"/big.bin").unwrap().0);
    let before = lstat(b"/big.bin").unwrap();
    let reader = open(b"/big.bin", O_RDONLY, 0, 0, 0).unwrap();
    let writer = open(b"/big.bin", O_RDWR | O_TRUNC, 0, 0, 0).unwrap();
    assert_eq!(write(writer, 0, b"mine", no_bytes()), Ok(4));
    for handle in [reader, writer] {
        let mut bytes = [0; 8];
        assert_eq!(read(handle, 0, &mut bytes, no_bytes()), Ok(4));
        assert_eq!(&bytes[..4], b"mine");
        release_handle(handle);
    }
    let check = || {
        assert!(!lazy_info(b"/big.bin").unwrap().0);
        assert_eq!(content(b"/big.bin"), b"mine");
        assert_eq!(lstat(b"/big.bin").unwrap().st_ino, before.st_ino);
    };
    check();
    sync_persistence().unwrap();
    mount(&volume, &journal).unwrap();
    check();
}
