//! A `/` image that is a KIFS v3 volume.
use super::*;
use crate::kifs_v3::{
    BLOCK_BYTES, DEFERRED_FILE, InodeRecord, Key, KifsVolume, KifsVolumeBuilder, SYMLINK_TARGET,
    Timestamp,
};
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFREG};

const CAPACITY_BLOCKS: u64 = 4096;
const IDENTITY: [u8; 32] = [0; 32];

fn memory() -> SharedJournalStorage {
    SharedJournalStorage(Arc::new(Mutex::new(Vec::new())))
}

/// The loaded tree as a v3 image.
fn stage(source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>) -> Vec<u8> {
    let storage = memory();
    stage_kifs_v3(storage.clone(), CAPACITY_BLOCKS, IDENTITY, source).unwrap();
    let bytes = storage.0.lock().clone();
    bytes
}

fn load(image: &[u8]) -> Result<usize, Errno> {
    load_image_for_composition(image.len() as u64, image_host(image))
}

/// Compare every record in the volume with the loaded tree.
fn assert_loaded_tree_matches(image: &[u8]) {
    let volume = SharedJournalStorage(Arc::new(Mutex::new(image.to_vec())));
    let volume = KifsVolume::open(volume, IDENTITY).unwrap();
    super::super::kifs_import::trial_mount(volume, CAPACITY_BLOCKS, &mut image_host(image))
        .unwrap();
}

/// Everything `stat` says but the allocation: a file still in memory reports
/// its length there, and one in a volume its whole blocks.
fn describe(path: &[u8]) -> String {
    let stat = lstat(path).unwrap();
    alloc::format!(
        "{:?}",
        wasm_posix_shared::WasmStat {
            st_blocks: 0,
            ..stat
        }
    )
}

/// One of each thing an image can hold.
fn build_every_kind_of_entry() -> Vec<u8> {
    let older = sdef_only_image(b"https://example.invalid/big.bin", 777);
    load_image_for_composition(older.len() as u64, image_host(&older)).unwrap();
    mkdir(b"/dir", 0o1777, 7, 8).unwrap();
    mkdir(b"/dir/sub", 0o750, 0, 0).unwrap();
    let dense: Vec<u8> = (0..10_000u32).map(|byte| byte as u8).collect();
    write_file_at(b"/dir/dense", 0, &dense, 0o4755, true, &mut no_bytes()).unwrap();
    write_file_at(b"/dir/empty", 0, b"", 0o600, true, &mut no_bytes()).unwrap();
    write_file_at(b"/dir/sub/small", 0, b"small", 0o444, true, &mut no_bytes()).unwrap();
    link(b"/dir/dense", b"/dir/sub/alias").unwrap();
    symlink(b"../dir/dense", b"/link", 1, 2).unwrap();
    symlink(&[b'x'; 1300], b"/long-link", 0, 0).unwrap();
    mknod_special(b"/dir/fifo", 0o622, 0, 0, S_IFIFO).unwrap();
    utimensat(b"/dir/dense", -5, 1, 1_700_000_000, 999_999_999, 3, 4).unwrap();
    let metadata = alloc::format!(
        r#"{{"version":1,"kernelAbi":{}}}"#,
        wasm_posix_shared::ABI_VERSION,
    );
    ROOTFS.with(|state| {
        state.image_metadata = Some(own_metadata(metadata.as_bytes()).unwrap());
    });
    older
}

#[test]
fn a_v3_image_loads_the_tree_its_source_image_describes() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let before = [
        &b"/"[..],
        b"/dir",
        b"/dir/dense",
        b"/dir/sub/small",
        b"/link",
        b"/dir/fifo",
        b"/php",
        b"/big.bin",
    ]
    .map(|path| (path, describe(path)));
    let image = stage(image_host(&older));

    // `/`, two directories, four regular files, one more name for a file, two
    // symlinks, a FIFO and two files whose bytes are elsewhere.
    assert_eq!(load(&image), Ok(12));
    assert_loaded_tree_matches(&image);
    for (path, stat) in before {
        assert_eq!(describe(path), stat);
    }
    assert_eq!(loaded_image_capacity_bytes(), Some(CAPACITY_BLOCKS * 4096));

    // Bytes that are elsewhere are still asked for by address.
    let asked = core::cell::RefCell::new(Vec::new());
    let handle = open(b"/big.bin", O_RDONLY, 0, 0, 0).unwrap();
    let _ = read(handle, 0, &mut [0; 8], |request: ByteReq, _: &mut [u8]| {
        asked.borrow_mut().push(alloc::format!("{request:?}"));
        Err(Errno::ENOSYS)
    });
    release_handle(handle);
    assert!(!asked.borrow().is_empty());
}

#[test]
fn restaging_a_loaded_v3_image_is_byte_identical() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let image = stage(image_host(&older));
    load(&image).unwrap();
    assert!(stage(image_host(&image)) == image);
}

#[test]
fn a_v3_image_serves_file_reads_at_any_offset() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let image = stage(image_host(&older));
    load(&image).unwrap();

    let dense = open(b"/dir/dense", O_RDONLY, 0, 0, 0).unwrap();
    let mut bytes = [0; 5000];
    let mut length = 0;
    while length < bytes.len() {
        length += read(
            dense,
            4000 + length as i64,
            &mut bytes[length..],
            image_host(&image),
        )
        .unwrap();
    }
    assert!(
        bytes
            .iter()
            .enumerate()
            .all(|(at, &byte)| byte == (4000 + at) as u8)
    );
    release_handle(dense);
}

#[test]
fn a_v3_image_keeps_the_holes_in_a_file() {
    let _guard = TestGuard::acquire();
    // 5000 bytes with only the second block allocated.
    let image = Hostile::new().build();
    load(&image).unwrap();
    assert!(
        stage(image_host(&image)) == image,
        "a hole was filled on the way"
    );

    let file = open(b"/dir/file", O_RDWR, 0, 0, 0).unwrap();
    assert_eq!(fstat(file).unwrap().st_blocks, 8);
    let content = |file| {
        let mut content = Vec::new();
        let mut bytes = [1; 4096];
        loop {
            match read(file, content.len() as i64, &mut bytes, image_host(&image)).unwrap() {
                0 => return content,
                count => content.extend_from_slice(&bytes[..count]),
            }
        }
    };
    let mut expected = vec![0; 4096];
    expected.resize(5000, 7);
    assert!(content(file) == expected);

    // The first write copies the file out of the image, hole included.
    write(file, 100, b"new", image_host(&image)).unwrap();
    expected[100..103].copy_from_slice(b"new");
    assert!(content(file) == expected);
    release_handle(file);
}

/// The older export has to size its image before writing it, and the two
/// formats count a file's blocks differently.
#[test]
fn a_loaded_v3_image_exports_in_the_older_format() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    // Past the direct blocks, where the older format adds a pointer block.
    let big: Vec<u8> = (0..300_000u32).map(|byte| (byte / 7) as u8).collect();
    write_file_at(b"/dir/big", 0, &big, 0o644, true, &mut no_bytes()).unwrap();
    let image = stage(image_host(&older));
    load(&image).unwrap();
    let exported = drain_container(64 * 1024, &mut image_host(&image));

    load(&exported).unwrap();
    let handle = open(b"/dir/big", O_RDONLY, 0, 0, 0).unwrap();
    let mut content = Vec::new();
    let mut bytes = [0; 8192];
    loop {
        let count = read(
            handle,
            content.len() as i64,
            &mut bytes,
            image_host(&exported),
        )
        .unwrap();
        if count == 0 {
            break;
        }
        content.extend_from_slice(&bytes[..count]);
    }
    release_handle(handle);
    assert!(content == big);
    assert_eq!(lstat(b"/dir/dense").unwrap().st_nlink, 2);
}

#[test]
fn a_v3_image_for_another_abi_is_refused() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    ROOTFS.with(|state| {
        state.image_metadata = Some(own_metadata(br#"{"version":1,"kernelAbi":1}"#).unwrap());
    });
    let image = stage(image_host(&older));
    assert_eq!(load(&image), Err(Errno::EPROTO));
    assert!(!is_enabled());
}

#[test]
fn a_v3_image_does_not_grant_setuid_to_bytes_it_cannot_name() {
    let _guard = TestGuard::acquire();
    let older = url_backed_image(b"https://example.invalid/big.bin", 777);
    load(&older).unwrap();
    chmod(b"/big.bin", 0o4755).unwrap();
    let image = stage(image_host(&older));
    load(&image).unwrap();
    assert_eq!(lstat(b"/big.bin").unwrap().st_mode & 0o7777, 0o755);
}

#[test]
fn the_retired_overlay_journal_refuses_a_v3_image() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let image = stage(image_host(&older));
    load(&image).unwrap();
    let digest = Sha256::digest(&image).into();
    assert_eq!(
        enable_resizable_persistence(Box::new(memory()), digest, &mut image_host(&image)).err(),
        Some(Errno::EOPNOTSUPP),
    );
}

/// A volume built record by record, so that its checksums and its space
/// accounting are right and only what the records say is wrong.
struct Hostile {
    records: Vec<(Record, Vec<u8>)>,
    next_inode: u64,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Record {
    Inode(u64),
    Dirent(u64, &'static [u8]),
    Block(u64, u64),
    Attribute(u64, u32, u32),
    Archive(u32, u32),
    Orphan(u64),
}

const ROOT: u64 = 1;
const DIRECTORY: u64 = 2;
const FILE: u64 = 3;
const LINK: u64 = 4;
const DEFERRED: u64 = 5;
const MEMBER: u64 = 6;

fn inode(mode: u32, links: u32, size: u64, parent: u64, data_blocks: u64) -> Vec<u8> {
    let time = Timestamp {
        seconds: 0,
        nanoseconds: 0,
    };
    InodeRecord {
        mode,
        uid: 0,
        gid: 0,
        links,
        size,
        parent,
        device: 0,
        data_blocks,
        accessed: time,
        modified: time,
        changed: time,
    }
    .encode()
    .unwrap()
    .to_vec()
}

fn descriptor(reference: u32, path: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in [reference, path.len() as u32, 0, 0] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(&[0; 32]);
    bytes.extend_from_slice(path);
    bytes
}

/// The second block of a 5000-byte file, with nothing after its end.
fn last_block() -> Vec<u8> {
    let mut block = vec![7; 5000 - BLOCK_BYTES];
    block.resize(BLOCK_BYTES, 0);
    block
}

impl Hostile {
    /// `/dir/file`, `/link`, `/deferred` and `/member`: a good image.
    fn new() -> Self {
        let mut image = Self {
            records: Vec::new(),
            next_inode: 100,
        };
        image
            .set(Record::Inode(ROOT), inode(S_IFDIR | 0o755, 3, 4, ROOT, 0))
            .set(
                Record::Inode(DIRECTORY),
                inode(S_IFDIR | 0o755, 2, 1, ROOT, 0),
            )
            .set(Record::Inode(FILE), inode(S_IFREG | 0o644, 1, 5000, 0, 1))
            .set(Record::Inode(LINK), inode(S_IFLNK | 0o777, 1, 4, 0, 0))
            .set(
                Record::Inode(DEFERRED),
                inode(S_IFREG | 0o644, 1, 100, 0, 0),
            )
            .set(Record::Inode(MEMBER), inode(S_IFREG | 0o644, 1, 100, 0, 0))
            .entry(ROOT, b"dir", DIRECTORY)
            .entry(DIRECTORY, b"file", FILE)
            .entry(ROOT, b"link", LINK)
            .entry(ROOT, b"deferred", DEFERRED)
            .entry(ROOT, b"member", MEMBER)
            .set(Record::Block(FILE, 1), last_block())
            .set(Record::Attribute(LINK, SYMLINK_TARGET, 0), b"file".to_vec())
            .set(
                Record::Attribute(DEFERRED, DEFERRED_FILE, 0),
                descriptor(0, b""),
            )
            .set(
                Record::Attribute(MEMBER, DEFERRED_FILE, 0),
                descriptor(9, b"bin/x"),
            )
            .set(Record::Archive(9, 0), descriptor(0, b""));
        image
    }

    fn set(&mut self, record: Record, value: Vec<u8>) -> &mut Self {
        self.remove(record.clone());
        self.records.push((record, value));
        self
    }

    fn entry(&mut self, parent: u64, name: &'static [u8], child: u64) -> &mut Self {
        self.set(Record::Dirent(parent, name), child.to_le_bytes().to_vec())
    }

    fn remove(&mut self, record: Record) -> &mut Self {
        self.records.retain(|(present, _)| *present != record);
        self
    }

    fn build(&self) -> Vec<u8> {
        let storage = memory();
        let mut builder =
            KifsVolumeBuilder::new(storage.clone(), CAPACITY_BLOCKS, IDENTITY).unwrap();
        let mut records = self.records.clone();
        records.sort();
        for (record, value) in &records {
            let key = match *record {
                Record::Block(inode, block) => {
                    let bytes = value.as_slice().try_into().unwrap();
                    builder.push_block(inode, block, bytes).unwrap();
                    continue;
                }
                Record::Inode(inode) => Key::Inode(inode),
                Record::Dirent(parent, name) => Key::Dirent { parent, name },
                Record::Attribute(inode, kind, chunk) => Key::Attribute { inode, kind, chunk },
                Record::Archive(id, chunk) => Key::Archive { id, chunk },
                Record::Orphan(inode) => Key::Orphan(inode),
            };
            builder.push_metadata(key, value).unwrap();
        }
        builder.finish(self.next_inode).unwrap();
        let bytes = storage.0.lock().clone();
        bytes
    }
}

#[test]
fn hostile_v3_images_are_refused() {
    let _guard = TestGuard::acquire();
    assert_eq!(
        load(&Hostile::new().build()),
        Ok(6),
        "the image the cases below break"
    );

    type Break = fn(&mut Hostile);
    let cases: [(&str, Break); 31] = [
        ("no room to number a new file", |image| {
            image.next_inode = u64::MAX;
        }),
        ("a directory with two names", |image| {
            image
                .set(Record::Inode(ROOT), inode(S_IFDIR, 4, 5, ROOT, 0))
                .entry(ROOT, b"dir2", DIRECTORY);
        }),
        ("a directory whose record names another parent", |image| {
            image.set(Record::Inode(DIRECTORY), inode(S_IFDIR, 2, 1, FILE, 0));
        }),
        ("two directories inside each other", |image| {
            image
                .set(Record::Inode(10), inode(S_IFDIR, 3, 1, 11, 0))
                .set(Record::Inode(11), inode(S_IFDIR, 3, 1, 10, 0))
                .entry(10, b"a", 11)
                .entry(11, b"b", 10);
        }),
        ("a directory inside itself", |image| {
            image
                .set(Record::Inode(10), inode(S_IFDIR, 3, 1, 10, 0))
                .entry(10, b"a", 10);
        }),
        ("`/` inside a directory", |image| {
            image
                .set(Record::Inode(DIRECTORY), inode(S_IFDIR, 3, 2, ROOT, 0))
                .entry(DIRECTORY, b"up", ROOT);
        }),
        ("an entry for an inode that is not there", |image| {
            image
                .set(Record::Inode(ROOT), inode(S_IFDIR, 3, 5, ROOT, 0))
                .entry(ROOT, b"no", 50);
        }),
        ("an entry in a directory that is not there", |image| {
            image
                .set(Record::Inode(FILE), inode(S_IFREG, 2, 5000, 0, 1))
                .entry(50, b"x", FILE);
        }),
        ("an entry in a file", |image| {
            image
                .set(Record::Inode(FILE), inode(S_IFREG, 2, 5000, 0, 1))
                .entry(FILE, b"x", FILE);
        }),
        ("too many links", |image| {
            image.set(Record::Inode(FILE), inode(S_IFREG, 2, 5000, 0, 1));
        }),
        ("too few links", |image| {
            image
                .set(Record::Inode(ROOT), inode(S_IFDIR, 3, 5, ROOT, 0))
                .entry(ROOT, b"x", FILE);
        }),
        ("no links", |image| {
            image.set(Record::Inode(10), inode(S_IFREG, 0, 0, 0, 0));
        }),
        ("a file without a name", |image| {
            image.set(Record::Inode(10), inode(S_IFREG, 1, 0, 0, 0));
        }),
        ("a directory without a name", |image| {
            image.set(Record::Inode(10), inode(S_IFDIR, 2, 0, ROOT, 0));
        }),
        ("a directory with the wrong link count", |image| {
            image.set(Record::Inode(DIRECTORY), inode(S_IFDIR, 3, 1, ROOT, 0));
        }),
        ("a directory with the wrong size", |image| {
            image.set(Record::Inode(DIRECTORY), inode(S_IFDIR, 2, 2, ROOT, 0));
        }),
        ("no `/`", |image| {
            image.remove(Record::Inode(ROOT));
        }),
        ("a file as `/`", |image| {
            image.set(Record::Inode(ROOT), inode(S_IFREG, 1, 0, 0, 0));
        }),
        ("a device", |image| {
            image.set(Record::Inode(DEFERRED), inode(0o060000, 1, 0, 0, 0));
        }),
        ("an orphan marker", |image| {
            image.set(Record::Orphan(FILE), vec![1]);
        }),
        ("an attribute of an unknown kind", |image| {
            image.set(Record::Attribute(FILE, 123, 0), vec![1]);
        }),
        ("an attribute missing its first part", |image| {
            image
                .remove(Record::Attribute(LINK, SYMLINK_TARGET, 0))
                .set(Record::Attribute(LINK, SYMLINK_TARGET, 1), b"file".to_vec());
        }),
        ("an attribute with a short middle part", |image| {
            image.set(Record::Attribute(LINK, SYMLINK_TARGET, 1), b"x".to_vec());
        }),
        ("a symlink without a target", |image| {
            image.remove(Record::Attribute(LINK, SYMLINK_TARGET, 0));
        }),
        ("a symlink target of another length", |image| {
            image.set(
                Record::Attribute(LINK, SYMLINK_TARGET, 0),
                b"other".to_vec(),
            );
        }),
        ("a target on a file", |image| {
            image.set(Record::Attribute(FILE, SYMLINK_TARGET, 0), b"x".to_vec());
        }),
        ("a block past the end of the file", |image| {
            image
                .remove(Record::Block(FILE, 1))
                .set(Record::Block(FILE, 2), vec![7; BLOCK_BYTES]);
        }),
        ("fewer blocks than the record counts", |image| {
            image.set(Record::Inode(FILE), inode(S_IFREG, 1, 5000, 0, 2));
        }),
        ("a block in a symlink", |image| {
            image.set(Record::Block(LINK, 0), vec![7; BLOCK_BYTES]);
        }),
        ("a file that is elsewhere and here", |image| {
            image.set(
                Record::Attribute(FILE, DEFERRED_FILE, 0),
                descriptor(0, b""),
            );
        }),
        ("a member of an archive that is not there", |image| {
            image.remove(Record::Archive(9, 0));
        }),
    ];
    for (name, damage) in cases {
        let mut image = Hostile::new();
        damage(&mut image);
        assert_eq!(load(&image.build()), Err(Errno::EIO), "{name}");
        assert!(!is_enabled(), "{name}: a tree was left behind");
    }

    let good = Hostile::new().build();
    for (name, field) in [("metadata bytes", 32), ("data blocks", 40)] {
        let mut image = good.clone();
        for slot in [0, BLOCK_BYTES] {
            image[slot + field] ^= 1;
            let checksum = crate::kifs_v3::checksum::digest(&image[slot..slot + 136]);
            image[slot + 136..slot + 168].copy_from_slice(&checksum);
        }
        assert_eq!(load(&image), Err(Errno::EIO), "wrong {name}");
    }
}

#[test]
fn damaged_v3_images_are_refused() {
    let _guard = TestGuard::acquire();
    let good = Hostile::new().build();
    let read_everything = |image: &[u8]| -> Result<(), Errno> {
        load(image)?;
        let handle = open(b"/dir/file", O_RDONLY, 0, 0, 0)?;
        let mut bytes = [0; 5000];
        let mut at = 0;
        let result = loop {
            match read(handle, at, &mut bytes, image_host(image)) {
                Ok(0) => break Ok(()),
                Ok(count) => at += count as i64,
                Err(error) => break Err(error),
            }
        };
        release_handle(handle);
        result
    };
    read_everything(&good).unwrap();

    // Every byte after the superblocks is in a tree page or a file block, and
    // each has a checksum. Both superblock copies must go before one is lost.
    for at in (2 * BLOCK_BYTES..good.len())
        .step_by(97)
        .chain([good.len() - 1])
    {
        let mut image = good.clone();
        image[at] ^= 0x10;
        assert_eq!(read_everything(&image), Err(Errno::EIO), "byte {at}");
    }
    let mut image = good.clone();
    image[9] ^= 1;
    image[BLOCK_BYTES + 9] ^= 1;
    assert_eq!(load(&image), Err(Errno::EIO));

    for length in [8, 100, BLOCK_BYTES, 2 * BLOCK_BYTES, good.len() - 1] {
        let result = load(&good[..length]);
        assert!(
            matches!(result, Err(Errno::EIO | Errno::EINVAL)),
            "cut to {length}: {result:?}"
        );
    }
    let mut image = good.clone();
    image.push(0);
    assert_eq!(load(&image), Err(Errno::EIO), "bytes after the end");
}

/// A boot may read an image in pages from a file or OPFS. Loading must not read
/// the files' contents; each block is checked when something reads it.
#[test]
fn loading_a_v3_image_does_not_read_file_blocks() {
    let _guard = TestGuard::acquire();
    let mut image = Hostile::new().build();
    let block = image
        .windows(BLOCK_BYTES)
        .position(|window| window == last_block())
        .unwrap();
    let mut fetched = image_host(&image);
    let count = load_image(image.len() as u64, |request, output| {
        if let ByteReq::Image { offset } = request {
            let end = offset + output.len() as u64;
            assert!(end <= block as u64 || offset >= (block + BLOCK_BYTES) as u64);
        }
        fetched(request, output)
    });
    drop(fetched);
    assert_eq!(count, Ok(6));

    image[block] ^= 1;
    assert_eq!(load(&image), Ok(6));
    let handle = open(b"/dir/file", O_RDONLY, 0, 0, 0).unwrap();
    let read = read(handle, BLOCK_BYTES as i64, &mut [0; 16], image_host(&image));
    assert_eq!(read, Err(Errno::EIO));
    release_handle(handle);
}

/// A saved computer's volume may need its journal, and is somebody's disk.
#[test]
fn a_saved_computers_volume_is_not_an_image() {
    let _guard = TestGuard::acquire();
    let older = build_every_kind_of_entry();
    let storage = memory();
    stage_kifs_v3(
        storage.clone(),
        CAPACITY_BLOCKS,
        [3; 32],
        image_host(&older),
    )
    .unwrap();
    let image = storage.0.lock().clone();
    assert_eq!(load(&image), Err(Errno::EIO));
}
