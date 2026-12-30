//! A computer that is not saved: an image that is only read, and changes in
//! memory.
use super::*;
use std::collections::BTreeMap;

/// A small generator, so that a failure repeats.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn bytes(&mut self, length: usize) -> Vec<u8> {
        let first = self.below(255) as u8 + 1;
        (0..length).map(|at| first.wrapping_add((at % 199) as u8)).collect()
    }
}

type Contents = Arc<Mutex<Vec<u8>>>;

/// What `/` must have. Names of one file share its contents.
#[derive(Default)]
struct Model {
    files: BTreeMap<String, Contents>,
    open: Vec<(i64, Contents)>,
}

const DIRECTORIES: usize = 6;
const FILES: usize = 40;

fn path(random: &mut Random) -> String {
    format!("/d{}/f{}", random.below(DIRECTORIES), random.below(FILES))
}

/// An image with some of the files, one with a hole and one of many blocks.
fn image(random: &mut Random, model: &mut Model) -> Vec<u8> {
    begin_image();
    for directory in 0..DIRECTORIES {
        mkdir(format!("/d{directory}").as_bytes(), 0o755, 0, 0).unwrap();
        for file in (0..FILES).step_by(3) {
            let length = random.below(20_000);
            let bytes = random.bytes(length);
            let name = format!("/d{directory}/f{file}");
            write_file_at(name.as_bytes(), 0, &bytes, 0o644, true, no_bytes()).unwrap();
            model.files.insert(name, Arc::new(Mutex::new(bytes)));
        }
    }
    exported()
}

fn step(random: &mut Random, model: &mut Model) {
    let name = path(random);
    match random.below(13) {
        0..=3 => {
            let handle = open(name.as_bytes(), O_CREAT | O_RDWR, 0o644, 0, 0).unwrap();
            let contents = model.files.entry(name).or_default().clone();
            change(random, handle, &contents);
            if model.open.len() < 8 && random.below(3) == 0 {
                model.open.push((handle, contents));
            } else {
                release_handle(handle);
            }
        }
        4 if !model.open.is_empty() => {
            let index = random.below(model.open.len());
            let (handle, contents) = &model.open[index];
            change(random, *handle, contents);
        }
        5 if !model.open.is_empty() => {
            let (handle, contents) = model.open.swap_remove(random.below(model.open.len()));
            check(handle, &contents.lock());
            release_handle(handle);
        }
        6 | 7 => {
            let removed = model.files.remove(&name).is_some();
            assert_eq!(unlink(name.as_bytes()).is_ok(), removed);
        }
        8 => {
            let target = path(random);
            let result = rename(name.as_bytes(), target.as_bytes());
            assert_eq!(result.is_ok(), model.files.contains_key(&name));
            let same = match (model.files.get(&name), model.files.get(&target)) {
                (Some(one), Some(other)) => Arc::ptr_eq(one, other),
                _ => false,
            };
            // Renaming to another name of the same file leaves both.
            if !same && let Some(contents) = model.files.remove(&name) {
                model.files.insert(target, contents);
            }
        }
        9 => {
            let other = path(random);
            let allowed = model.files.contains_key(&name) && !model.files.contains_key(&other);
            assert_eq!(link(name.as_bytes(), other.as_bytes()).is_ok(), allowed);
            if allowed {
                let contents = model.files[&name].clone();
                model.files.insert(other, contents);
            }
        }
        // Open files too, deleted or not, must not notice this.
        10 => ROOTFS.with(|state| state.mounted().mount.namespace.gather_now()),
        _ => {
            if let Some(contents) = model.files.get(&name) {
                let handle = open(name.as_bytes(), O_RDONLY, 0, 0, 0).unwrap();
                check(handle, &contents.lock());
                release_handle(handle);
            } else {
                assert_eq!(lstat(name.as_bytes()).unwrap_err(), Errno::ENOENT);
            }
        }
    }
}

fn change(random: &mut Random, handle: i64, contents: &Contents) {
    let mut contents = contents.lock();
    if random.below(4) == 0 {
        let length = random.below(30_000);
        truncate_handle(handle, length as i64, no_bytes()).unwrap();
        contents.resize(length, 0);
        return;
    }
    let at = random.below(contents.len() + 6000);
    let length = [1, 40, 1000, 4096, 9000][random.below(5)];
    let bytes = random.bytes(length);
    assert_eq!(write(handle, at as i64, &bytes, no_bytes()), Ok(length));
    let end = contents.len().max(at + length);
    contents.resize(end, 0);
    contents[at..at + length].copy_from_slice(&bytes);
}

fn check(handle: i64, expected: &[u8]) {
    assert_eq!(size(handle), Ok(expected.len() as i64));
    let mut bytes = vec![0xee; expected.len() + 1];
    let mut done = 0;
    while done < expected.len() {
        done += read(handle, done as i64, &mut bytes[done..], no_bytes()).unwrap();
    }
    assert!(bytes[..done] == *expected);
}

fn check_all(model: &Model) {
    for directory in 0..DIRECTORIES {
        for file in 0..FILES {
            let name = format!("/d{directory}/f{file}");
            let Some(contents) = model.files.get(&name) else {
                assert_eq!(lstat(name.as_bytes()).unwrap_err(), Errno::ENOENT);
                continue;
            };
            let links = model.files.values().filter(|other| Arc::ptr_eq(contents, other)).count();
            assert_eq!(lstat(name.as_bytes()).unwrap().st_nlink as usize, links);
            let handle = open(name.as_bytes(), O_RDONLY, 0, 0, 0).unwrap();
            check(handle, &contents.lock());
            release_handle(handle);
        }
    }
    for (handle, contents) in &model.open {
        check(*handle, &contents.lock());
    }
}

fn memory_of_changes() -> usize {
    ROOTFS.with(|state| state.mounted().mount.namespace.bytes_in_memory())
}

#[test]
fn random_changes_agree_with_a_model_and_their_memory_comes_back() {
    let _guard = TestGuard::acquire();
    for seed in 1..=4 {
        let (mut random, mut model) = (Random(seed), Model::default());
        let image = image(&mut random, &mut model);
        load_image(image.len() as u64, image_host(&image)).unwrap();
        for round in 0..4 {
            for _ in 0..600 {
                step(&mut random, &mut model);
            }
            check_all(&model);
            if round == 2 {
                // Go on with a copy, which has nothing in memory.
                for (handle, _) in core::mem::take(&mut model.open) {
                    release_handle(handle);
                }
                let copy = exported();
                load_image(copy.len() as u64, image_host(&copy)).unwrap();
                assert_eq!(memory_of_changes(), 0);
                check_all(&model);
            }
        }
        for name in model.files.keys() {
            unlink(name.as_bytes()).unwrap();
        }
        assert!(memory_of_changes() > 0);
        for (handle, contents) in model.open {
            check(handle, &contents.lock());
            release_handle(handle);
        }
        // The last few hundred edits wait for more, with what they replaced.
        for _ in 0..300 {
            mkdir(b"/more", 0o755, 0, 0).unwrap();
            rmdir(b"/more").unwrap();
        }
        // What is left is the index of six empty directories.
        let left = memory_of_changes();
        assert!(left <= 64 * 1024, "seed {seed}: {left} bytes");
    }
}

#[test]
fn a_small_file_takes_little_memory() {
    let _guard = TestGuard::acquire();
    begin_image();
    let image = exported();
    load_image(image.len() as u64, image_host(&image)).unwrap();
    for file in 0..1000 {
        write_file_at(format!("/f{file}").as_bytes(), 0, &[7; 500], 0o644, true, no_bytes()).unwrap();
    }
    // A block of each takes 4 MB on a disk.
    let bytes = memory_of_changes();
    assert!(bytes < 2 << 20, "{bytes} bytes");
}

/// Files that programs make are remembered like those of the image, as long as
/// they exist.
#[test]
fn there_is_a_place_for_each_file_that_a_program_makes() {
    let _guard = TestGuard::acquire();
    let _normal = crate::io_buffer::test_budget(crate::page_cache::FULL_IO_LIMIT);
    begin_image();
    write_file_at(b"/of-the-image", 0, b"x", 0o644, true, no_bytes()).unwrap();
    let image = exported();
    load_image(image.len() as u64, image_host(&image)).unwrap();
    let places = || ROOTFS.with(|state| state.kifs.as_ref().unwrap().namespace.remembered());
    // Making and deleting files does not add up.
    for file in 0..10_000 {
        let path = format!("/t{file}");
        write_file_at(path.as_bytes(), 0, b"", 0o644, true, no_bytes()).unwrap();
        unlink(path.as_bytes()).unwrap();
    }
    assert!(places() <= 4096, "{} places", places());
    for file in 0..6000 {
        write_file_at(format!("/f{file}").as_bytes(), 0, b"", 0o644, true, no_bytes()).unwrap();
    }
    for _ in 0..3 {
        (0..6000).for_each(|file| { lstat(format!("/f{file}").as_bytes()).unwrap(); });
    }
    assert_eq!(places(), 8192);
}

/// An image says how large it is meant to be. That is no limit for a computer.
#[test]
fn there_is_room_for_more_than_the_image_declares() {
    let _guard = TestGuard::acquire();
    begin_image();
    set_image_capacity(64 * 1024).unwrap();
    let image = exported();
    load_image(image.len() as u64, image_host(&image)).unwrap();
    assert_eq!(statfs(b"/").unwrap().f_blocks, crate::kifs_v3::DEFAULT_VOLUME_BLOCKS);
    let bytes = vec![5; 1 << 20];
    assert_eq!(write_file_at(b"/large", 0, &bytes, 0o644, true, no_bytes()), Ok(bytes.len()));
}

/// `f_files` and `f_ffree` count inode numbers, of which none is used twice.
#[test]
fn deleted_files_give_back_room_but_not_their_numbers() {
    let _guard = TestGuard::acquire();
    begin_image();
    write_file_at(b"/of-the-image", 0, b"x", 0o644, true, no_bytes()).unwrap();
    let image = exported();
    let numbers = || {
        let stat = statfs(b"/").unwrap();
        (stat.f_files - stat.f_ffree, stat.f_ffree)
    };
    let check = || {
        let (used, free) = numbers();
        assert!(used >= 2 && free > 1_000_000, "{used} used, {free} free");
        for file in 0..100 {
            write_file_at(format!("/f{file}").as_bytes(), 0, b"", 0o644, true, no_bytes()).unwrap();
        }
        let (more, less) = numbers();
        assert_eq!(more, used + 100);
        assert!(less <= free - 100, "{less} of {free} free");
        for file in 0..100 {
            unlink(format!("/f{file}").as_bytes()).unwrap();
        }
        assert_eq!(numbers(), (used + 100, free));
    };
    load_image(image.len() as u64, image_host(&image)).unwrap();
    check();
    let (volume, journal) = super::kifs_install::install(&image).unwrap();
    super::kifs_install::mount(&volume, &journal).unwrap();
    check();
}

/// An image whose storage answers a number of times more.
struct Limited(SharedJournalStorage, Arc<AtomicU64>);

impl PositionedStorage for Limited {
    fn len(&mut self) -> Result<u64, Errno> {
        self.0.len()
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        if self.1.load(Ordering::SeqCst) == 0 {
            return Err(Errno::EIO);
        }
        self.1.fetch_sub(1, Ordering::SeqCst);
        self.0.read_exact_at(offset, bytes)
    }
    fn write_all_at(&mut self, _: u64, _: &[u8]) -> Result<(), Errno> {
        panic!("nothing writes to the image");
    }
    fn flush(&mut self) -> Result<(), Errno> {
        panic!("nothing writes to the image");
    }
    fn truncate(&mut self, _: u64) -> Result<(), Errno> {
        panic!("nothing writes to the image");
    }
}

fn start_with_limit(image: &[u8]) -> Arc<AtomicU64> {
    let left = Arc::new(AtomicU64::new(u64::MAX));
    check_image(image.len() as u64, image_host(image)).unwrap();
    let storage = SharedJournalStorage(Arc::new(Mutex::new(image.to_vec())));
    mount_image_in_memory(Box::new(Limited(storage, left.clone()))).unwrap();
    left
}

/// The last close of a deleted file has nobody to tell about an error, and one
/// must not spoil the rest of `/`.
#[test]
fn a_deleted_file_that_cannot_be_cleaned_up_harms_nothing_else() {
    let _guard = TestGuard::acquire();
    begin_image();
    for name in [b"/deleted", b"/another"] {
        write_file_at(name, 0, &vec![3; 2 << 20], 0o644, true, no_bytes()).unwrap();
    }
    let image = exported();
    let left = start_with_limit(&image);
    let handle = open(b"/deleted", O_RDONLY, 0, 0, 0).unwrap();
    unlink(b"/deleted").unwrap();
    crate::page_cache::clear();
    let before = statfs(b"/").unwrap().f_bfree;
    left.store(0, Ordering::SeqCst);
    assert!(release_handle(handle));
    assert_eq!(statfs(b"/").unwrap().f_bfree, before, "the clean-up needed the storage");
    // A change that needs the storage changes nothing either.
    assert_eq!(write_file_at(b"/another", 1 << 20, b"x", 0o644, false, no_bytes()), Err(Errno::EIO));
    left.store(u64::MAX, Ordering::SeqCst);
    assert_eq!(write_file_at(b"/another", 1 << 20, b"x", 0o644, false, no_bytes()), Ok(1));
    mkdir(b"/new", 0o755, 0, 0).unwrap();
    sync_persistence().unwrap();
    let mut bytes = [0; 3];
    assert_eq!(read_file_at(b"/another", (1 << 20) - 1, &mut bytes, no_bytes()), Ok(3));
    assert_eq!(&bytes, b"\x03x\x03");
}

/// A program's Worker cannot read the image. A change that needs a page of it
/// must do nothing, so that the kernel's Worker can make it from the start.
#[test]
fn a_change_that_cannot_read_the_image_does_nothing() {
    type Change = (&'static str, fn() -> Result<(), Errno>);
    let changes: [Change; 7] = [
        ("write", || {
            let handle = open(b"/d1/f30", O_RDWR, 0, 0, 0)?;
            let result = write(handle, 5000, &[9; 6000], no_bytes());
            release_handle(handle);
            result.map(drop)
        }),
        ("append", || {
            let handle = open(b"/d1/f30", O_RDWR, 0, 0, 0)?;
            let result = write(handle, 12_000, &[9; 10], no_bytes());
            release_handle(handle);
            result.map(drop)
        }),
        ("create", || open(b"/d1/new", O_CREAT | O_EXCL | O_RDWR, 0o644, 0, 0).map(|handle| drop(release_handle(handle)))),
        ("empty", || open(b"/d2/f7", O_TRUNC | O_RDWR, 0, 0, 0).map(|handle| drop(release_handle(handle)))),
        ("unlink", || unlink(b"/d2/f8")),
        ("rename", || rename(b"/d3/f1", b"/d4/f1")),
        ("link", || link(b"/d3/f2", b"/d1/linked")),
    ];
    let _guard = TestGuard::acquire();
    begin_image();
    for directory in 0..5 {
        mkdir(format!("/d{directory}").as_bytes(), 0o755, 0, 0).unwrap();
        for file in 0..60 {
            write_file_at(format!("/d{directory}/f{file}").as_bytes(), 0, &[directory + 1; 12_000], 0o644, true, no_bytes()).unwrap();
        }
    }
    let image = exported();
    for (name, change) in changes {
        start_with_limit(&image);
        let before = exported();
        change().unwrap();
        let after = exported();
        let mut refused = 0;
        for allowed in 0.. {
            let left = start_with_limit(&image);
            crate::page_cache::clear();
            left.store(allowed, Ordering::SeqCst);
            let result = change();
            left.store(u64::MAX, Ordering::SeqCst);
            if result.is_ok() {
                assert!(exported() == after, "{name} with {allowed} reads");
                break;
            }
            refused += 1;
            assert_eq!(result, Err(Errno::EIO), "{name}");
            assert!(exported() == before, "{name} with {allowed} reads left something");
            change().unwrap();
            assert!(exported() == after, "{name} again after {allowed} reads");
        }
        assert!(refused > 0, "{name} needed no page of the image");
    }
}

/// The kernel needs a part of its memory for itself.
#[test]
fn a_full_disk_refuses_new_contents_only() {
    let _guard = TestGuard::acquire();
    let block = [7; 16 * 1024];
    let file = open(b"/large", O_CREAT | O_RDWR, 0o644, 0, 0).unwrap();
    write(file, 0, &block, no_bytes()).unwrap();
    let before = statfs(b"/").unwrap();
    crate::kernel_memory::with_test_room(64 * 1024, || {
        let part = statfs(b"/").unwrap();
        assert_eq!((part.f_bfree, part.f_bavail), (16, 16));
        assert_eq!(part.f_blocks - part.f_bfree, before.f_blocks - before.f_bfree);
        assert_eq!(part.f_files - part.f_ffree, before.f_files - before.f_ffree);
        assert!(part.f_ffree < before.f_ffree / 1000);
    });
    crate::kernel_memory::with_test_room(1000, || {
        assert_eq!(statfs(b"/").unwrap().f_bfree, 0);
        assert_eq!(write(file, 10, &block, no_bytes()), Err(Errno::ENOSPC));
        assert_eq!(fstat(file).unwrap().st_size, block.len() as u64);
        for error in [
            open(b"/other", O_CREAT | O_RDWR, 0o644, 0, 0).map(drop),
            mkdir(b"/directory", 0o755, 0, 0),
            symlink(b"large", b"/link", 0, 0),
        ] {
            assert_eq!(error, Err(Errno::ENOSPC));
        }
        // What is there can change, and go.
        assert_eq!(write(file, 5, b"changed", no_bytes()), Ok(7));
        rename(b"/large", b"/renamed").unwrap();
        unlink(b"/renamed").unwrap();
    });
    release_handle(file);
    open(b"/other", O_CREAT | O_RDWR, 0o644, 0, 0).map(release_handle).unwrap();
}
