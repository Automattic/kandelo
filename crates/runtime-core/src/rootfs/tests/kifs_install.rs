//! A new computer's disk, made from a KIFS v3 image without converting it.
use super::kifs_image::{
    FILE, Hostile, Record, build_every_kind_of_entry, describe, inode, last_block, load, memory, stage,
};
use super::*;
use crate::kifs_v3::{BLOCK_BYTES, DEFAULT_VOLUME_BLOCKS, KifsVolume};
use crate::positioned_storage::PositionedStorage;

const COMPUTER: [u8; 32] = [9; 32];

/// Load an image and make a disk of it, the way a kernel does.
fn install(image: &[u8]) -> Result<(SharedJournalStorage, SharedJournalStorage), Errno> {
    let (volume, journal) = (memory(), memory());
    load(image)?;
    copy_image(volume.clone(), image_host(image))?;
    install_image(volume.clone(), journal.clone(), COMPUTER)?;
    Ok((volume, journal))
}

fn mount(volume: &SharedJournalStorage, journal: &SharedJournalStorage) -> Result<(), Errno> {
    mount_kifs_v3_journaled(Box::new(volume.clone()), Box::new(journal.clone()), COMPUTER, false)
}

#[test]
fn an_installed_image_is_a_disk_with_the_same_files() {
    let _guard = TestGuard::acquire();
    let image = stage(image_host(&build_every_kind_of_entry()));
    load(&image).unwrap();
    let paths = [&b"/"[..], b"/dir", b"/dir/dense", b"/link", b"/dir/fifo", b"/php", b"/big.bin"];
    let before = paths.map(describe);

    let (volume, journal) = install(&image).unwrap();
    // Only the two superblocks say whose disk it is.
    let bytes = volume.0.lock().clone();
    assert_eq!(bytes.len(), image.len());
    assert!(bytes[2 * BLOCK_BYTES..] == image[2 * BLOCK_BYTES..]);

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
    let image = stage(image_host(&build_every_kind_of_entry()));
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    write_file_at(b"/dir/dense", 0, b"changed", 0o600, true, &mut no_bytes()).unwrap();
    write_file_at(b"/deleted", 0, b"gone", 0o600, true, &mut no_bytes()).unwrap();
    let deleted = open(b"/deleted", O_RDONLY, 0, 0, 0).unwrap();
    unlink(b"/deleted").unwrap();
    let paths = [&b"/"[..], b"/dir", b"/dir/dense", b"/link", b"/dir/fifo", b"/php", b"/big.bin"];
    let before = paths.map(describe);

    let copy = memory();
    let size = export_volume(copy.clone(), None, no_bytes()).unwrap();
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
    let older = build_every_kind_of_entry();
    let storage = memory();
    let blocks = DEFAULT_VOLUME_BLOCKS + 7;
    stage_kifs_v3(storage.clone(), blocks, [0; 32], image_host(&older)).unwrap();
    let image = storage.0.lock().clone();
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    assert_eq!(statfs(b"/").unwrap().f_blocks, blocks);
}

#[test]
fn installing_finds_damage_in_any_block_of_a_file() {
    let _guard = TestGuard::acquire();
    let image = stage(image_host(&build_every_kind_of_entry()));
    let mut damaged = image.clone();
    let content = (0..=255u8).collect::<Vec<_>>();
    let at = image.windows(content.len()).position(|bytes| bytes == content).unwrap();
    damaged[at] ^= 1;
    // A load leaves file contents alone, so only the install can say it.
    load(&damaged).unwrap();
    assert_eq!(install(&damaged).err(), Some(Errno::EIO));
}

#[test]
fn an_image_with_bytes_after_the_end_of_a_file_is_refused() {
    let _guard = TestGuard::acquire();
    install(&Hostile::new().build()).unwrap();
    // Growing the file would show them.
    let mut block = last_block();
    block[5000 - BLOCK_BYTES] = 1;
    let mut image = Hostile::new();
    image.set(Record::Block(FILE, 1), block);
    let image = image.build();
    load(&image).unwrap();
    assert_eq!(install(&image).err(), Some(Errno::EIO));
}

#[test]
fn a_disk_does_not_grant_setuid_to_bytes_its_image_cannot_name() {
    let _guard = TestGuard::acquire();
    let older = url_backed_image(b"https://example.invalid/big.bin", 777);
    load(&older).unwrap();
    chmod(b"/big.bin", 0o6755).unwrap();
    let image = stage(image_host(&older));
    let (volume, journal) = install(&image).unwrap();
    mount(&volume, &journal).unwrap();
    assert_eq!(lstat(b"/big.bin").unwrap().st_mode & 0o7777, 0o755);
}

#[test]
fn an_image_that_was_not_built_as_a_volume_cannot_be_installed() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    assert_eq!(install(&older).err(), Some(Errno::EOPNOTSUPP));
}

#[test]
fn the_volume_must_be_the_loaded_image() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let other = stage(image_host(&older));
    let image = Hostile::new().build();
    load(&image).unwrap();
    let volume = SharedJournalStorage(Arc::new(Mutex::new(other)));
    assert_eq!(install_image(volume, memory(), COMPUTER), Err(Errno::EIO));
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
    let image = Hostile::new().build();
    install(&image).unwrap();
    let (mut finished, mut was_image, mut adopted, mut mounted) = (false, false, false, false);
    for allowed in 0..200 {
        let (volume, journal) = (memory(), memory());
        let left = Arc::new(Mutex::new(allowed));
        let interrupt = |storage: &SharedJournalStorage| Interrupted {
            storage: storage.clone(),
            left: left.clone(),
        };
        load(&image).unwrap();
        let result = copy_image(interrupt(&volume), image_host(&image))
            .and_then(|()| install_image(interrupt(&volume), interrupt(&journal), COMPUTER));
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
        // The volume is a cut copy, the image, or this computer's disk.
        let image = KifsVolume::open(volume.clone(), [0; 32]).is_ok();
        let disk = KifsVolume::open(volume, COMPUTER).is_ok();
        assert!(!(image && disk), "after {allowed} steps");
        // It becomes a disk once, and only a disk mounts.
        assert!(!adopted || disk, "after {allowed} steps");
        assert!(!mounted || disk, "after {allowed} steps");
        adopted = disk;
        was_image |= image;
    }
    assert!(finished && was_image && adopted);
}

#[test]
fn a_file_with_a_hole_at_its_end_installs() {
    let _guard = TestGuard::acquire();
    let mut image = Hostile::new();
    image.set(Record::Inode(FILE), inode(S_IFREG | 0o644, 1, 3 * BLOCK_BYTES as u64 - 5, 0, 1));
    install(&image.build()).unwrap();
}
