//! Test inputs built at test time from their producers, instead of committed
//! binaries.
//!
//! Committed generator output goes stale silently: when the producer changes
//! or is deleted, tests keep passing against bytes nothing emits any more.
//! `tiny.vfs` was exactly that, written once by the TypeScript
//! `MemoryFileSystem.saveImage` that has since been deleted, and it had
//! drifted from what any producer would write.
//!
//! Each fixture is built once per test binary and shared.

extern crate std;

use alloc::collections::BTreeMap;
use std::sync::OnceLock;
use std::vec::Vec;

use crate::kifs_v3::deferred::{AssembledDescriptor, visit_stream};
use crate::kifs_v3::image_copy::metadata_key;
use crate::kifs_v3::{
    BLOCK_BYTES, DEFERRED_FILE, InodeRecord, Key, KifsVolumeBuilder, ROOT_INODE, SYMLINK_TARGET, Timestamp,
};
use crate::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;
use wasm_posix_shared::mode::{S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};

/// Writes a `/` image from a list of files, without the root filesystem that
/// the tests load it into. Inodes are numbered in creation order; `/` is 1.
pub(crate) struct ImageBuilder {
    nodes: Vec<Node>,
    archives: BTreeMap<u32, Description>,
    metadata: Vec<u8>,
    /// Every timestamp in the image.
    pub time: Timestamp,
    pub capacity_blocks: u64,
}

struct Node {
    mode: u32,
    owner: (u32, u32),
    links: u32,
    size: u64,
    parent: u64,
    content: Content,
}

enum Content {
    Directory(BTreeMap<Vec<u8>, u64>),
    Bytes(Vec<u8>),
    Symlink(Vec<u8>),
    Deferred(Description),
}

#[derive(Default)]
struct Description {
    reference: u64,
    path: Vec<u8>,
    uri: Vec<u8>,
    payload: Vec<u8>,
    digest: [u8; 32],
}

impl Description {
    fn encode<'k>(
        &self,
        archive: bool,
        key: impl Fn(u32) -> Key<'k>,
        visit: &mut impl FnMut(Key<'k>, &[u8]) -> Result<(), Errno>,
    ) {
        AssembledDescriptor {
            reference: self.reference,
            path: &self.path,
            uri: &self.uri,
            payload: &self.payload,
            digest: self.digest,
        }
        .encode(archive, key, visit)
        .unwrap();
    }
}

impl ImageBuilder {
    pub(crate) const ROOT: u64 = ROOT_INODE;

    pub(crate) fn new() -> Self {
        let mut image = Self {
            nodes: Vec::new(),
            archives: BTreeMap::new(),
            metadata: Vec::new(),
            time: Timestamp { seconds: 0, nanoseconds: 0 },
            capacity_blocks: 4096,
        };
        image.add(S_IFDIR | 0o755, 0, Content::Directory(BTreeMap::new()));
        image.node(Self::ROOT).links = 2;
        image.node(Self::ROOT).parent = Self::ROOT;
        image
    }

    fn add(&mut self, mode: u32, size: u64, content: Content) -> u64 {
        self.nodes.push(Node { mode, owner: (0, 0), links: 0, size, parent: 0, content });
        self.nodes.len() as u64
    }

    fn node(&mut self, inode: u64) -> &mut Node {
        &mut self.nodes[inode as usize - 1]
    }

    pub(crate) fn link(&mut self, parent: u64, name: &[u8], child: u64) {
        let directory = self.node(child).mode & S_IFMT == S_IFDIR;
        self.node(child).links += if directory { 2 } else { 1 };
        if directory {
            self.node(child).parent = parent;
            self.node(parent).links += 1;
        }
        self.node(parent).size += 1;
        let Content::Directory(entries) = &mut self.node(parent).content else { panic!("not a directory") };
        assert!(entries.insert(name.to_vec(), child).is_none());
    }

    fn named(&mut self, parent: u64, name: &[u8], mode: u32, size: u64, content: Content) -> u64 {
        let inode = self.add(mode, size, content);
        self.link(parent, name, inode);
        inode
    }

    pub(crate) fn mkdir(&mut self, parent: u64, name: &[u8], mode: u32) -> u64 {
        self.named(parent, name, S_IFDIR | mode, 0, Content::Directory(BTreeMap::new()))
    }

    pub(crate) fn file(&mut self, parent: u64, name: &[u8], mode: u32, bytes: &[u8]) -> u64 {
        self.named(parent, name, S_IFREG | mode, bytes.len() as u64, Content::Bytes(bytes.to_vec()))
    }

    pub(crate) fn symlink(&mut self, parent: u64, name: &[u8], target: &[u8]) -> u64 {
        self.named(parent, name, S_IFLNK | 0o777, target.len() as u64, Content::Symlink(target.to_vec()))
    }

    /// A file whose bytes are at `uri`.
    pub(crate) fn deferred(&mut self, parent: u64, name: &[u8], mode: u32, size: u64, uri: &[u8], digest: &[u8]) -> u64 {
        let description = Description {
            uri: uri.to_vec(),
            digest: crate::sdef::digest_from(digest).unwrap(),
            ..Description::default()
        };
        self.named(parent, name, S_IFREG | mode, size, Content::Deferred(description))
    }

    /// A file whose bytes are at `path` in an archive.
    pub(crate) fn member(
        &mut self, parent: u64, name: &[u8], mode: u32, size: u64, archive: u32, path: &[u8], digest: &[u8],
    ) -> u64 {
        let description = Description {
            reference: archive.into(),
            path: path.to_vec(),
            digest: crate::sdef::digest_from(digest).unwrap(),
            ..Description::default()
        };
        self.named(parent, name, S_IFREG | mode, size, Content::Deferred(description))
    }

    pub(crate) fn archive(&mut self, id: u32, size: u64, uri: &[u8], digest: &[u8], payload: &[u8]) {
        let description = Description {
            reference: size,
            uri: uri.to_vec(),
            payload: payload.to_vec(),
            digest: crate::sdef::digest_from(digest).unwrap(),
            ..Description::default()
        };
        self.archives.insert(id, description);
    }

    pub(crate) fn owner(&mut self, inode: u64, uid: u32, gid: u32) {
        self.node(inode).owner = (uid, gid);
    }

    pub(crate) fn metadata(&mut self, bytes: &[u8]) {
        self.metadata = bytes.to_vec();
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        let storage = Memory::default();
        let mut volume = KifsVolumeBuilder::new(storage, self.capacity_blocks, [0; 32]).unwrap();
        let numbered = || self.nodes.iter().zip(1u64..);
        for (node, inode) in numbered() {
            let record = InodeRecord {
                mode: node.mode,
                uid: node.owner.0,
                gid: node.owner.1,
                links: node.links,
                size: node.size,
                parent: node.parent,
                device: 0,
                data_blocks: match &node.content {
                    Content::Bytes(bytes) => bytes.len().div_ceil(BLOCK_BYTES) as u64,
                    _ => 0,
                },
                accessed: self.time,
                modified: self.time,
                changed: self.time,
            };
            volume.push_metadata(Key::Inode(inode), &record.encode().unwrap()).unwrap();
        }
        for (node, parent) in numbered() {
            let Content::Directory(entries) = &node.content else { continue };
            for (name, child) in entries {
                volume.push_metadata(Key::Dirent { parent, name }, &child.to_le_bytes()).unwrap();
            }
        }
        for (node, inode) in numbered() {
            let Content::Bytes(bytes) = &node.content else { continue };
            for (part, block) in bytes.chunks(BLOCK_BYTES).zip(0..) {
                let mut whole = [0; BLOCK_BYTES];
                whole[..part.len()].copy_from_slice(part);
                volume.push_block(inode, block, &whole).unwrap();
            }
        }
        let mut push = |key: Key<'_>, bytes: &[u8]| volume.push_metadata(key, bytes);
        if !self.metadata.is_empty() {
            visit_stream(&mut push, metadata_key, &[&self.metadata]).unwrap();
        }
        for (node, inode) in numbered() {
            match &node.content {
                Content::Symlink(target) => {
                    let key = |chunk| Key::Attribute { inode, kind: SYMLINK_TARGET, chunk };
                    visit_stream(&mut push, key, &[target]).unwrap();
                }
                Content::Deferred(file) => {
                    file.encode(false, |chunk| Key::Attribute { inode, kind: DEFERRED_FILE, chunk }, &mut push);
                }
                _ => {}
            }
        }
        for (id, archive) in &self.archives {
            archive.encode(true, |chunk| Key::Archive { id: *id, chunk }, &mut push);
        }
        let next = self.nodes.len() as u64 + 1;
        volume.finish(next).unwrap().into_storage().0
    }
}

/// Storage in memory with one owner.
#[derive(Default)]
struct Memory(Vec<u8>);

impl PositionedStorage for Memory {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let offset = offset as usize;
        bytes.copy_from_slice(self.0.get(offset..offset + bytes.len()).ok_or(Errno::EIO)?);
        Ok(())
    }
    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let (offset, end) = (offset as usize, offset as usize + bytes.len());
        self.0.resize(self.0.len().max(end), 0);
        self.0[offset..end].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }
    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.resize(length as usize, 0);
        Ok(())
    }
}

/// A small `/` image, with every timestamp at 2026-08-30T22:57:41.647Z.
///
/// Tree (inode numbers in creation order, which some tests rely on):
///
/// ```text
/// /hello.txt        2  0644  "hello sffs\n"
/// /dir              3  0755
/// /dir/nested.txt   4  0644  "nested\n"
/// /link             5        -> hello.txt
/// /big.txt          6  0644  45000 bytes, byte i = i % 251
/// ```
pub(crate) fn tiny_image() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let mut image = ImageBuilder::new();
        // It has a sub-second part, and is nowhere near the 1,000 s the rootfs
        // `TestGuard` stamps on its own inodes: one rootfs test checks that a
        // loaded file reports the image's time.
        image.time = Timestamp { seconds: 1_788_130_661, nanoseconds: 647_000_000 };
        image.file(ImageBuilder::ROOT, b"hello.txt", 0o644, b"hello sffs\n");
        let dir = image.mkdir(ImageBuilder::ROOT, b"dir", 0o755);
        image.file(dir, b"nested.txt", 0o644, b"nested\n");
        image.symlink(ImageBuilder::ROOT, b"link", b"hello.txt");
        let big: Vec<u8> = (0..45_000u32).map(|i| (i % 251) as u8).collect();
        image.file(ImageBuilder::ROOT, b"big.txt", 0o644, &big);
        image.finish()
    })
}

/// A [`HostIO`](crate::process::HostIO) that can tell the time and nothing
/// else: the host a kernel-log test needs, because every kernel-log record is
/// stamped from `host_clock_gettime(CLOCK_MONOTONIC)`.
///
/// `monotonic` is what `CLOCK_MONOTONIC` reads (seconds, nanoseconds), or the
/// errno the clock fails with. `host_close` succeeds, because a dying process
/// closes its descriptors; every other host operation is `unimplemented!`,
/// so a test that reaches the host for anything but the clock fails loudly
/// instead of seeing an invented answer.
pub(crate) struct ClockHost {
    pub monotonic: Result<(i64, i64), Errno>,
    pub realtime: Option<Result<(i64, i64), Errno>>,
    /// How many times the clock was read, so a test can tell that a site
    /// consulted the host rather than skipping the timestamp.
    pub clock_reads: usize,
    /// The memory of the one program that a test may have.
    pub memory: Vec<u8>,
}

impl ClockHost {
    pub(crate) fn at(sec: i64, nsec: i64) -> Self {
        ClockHost { monotonic: Ok((sec, nsec)), realtime: None, clock_reads: 0, memory: Vec::new() }
    }
}

impl crate::process::HostIO for ClockHost {
    fn proc_validate_range(&mut self, _: i32, addr: u64, len: usize, _: wasm_posix_shared::ProcessMemoryAccess) -> i32 {
        if addr + len as u64 <= self.memory.len() as u64 { 0 } else { -(Errno::EFAULT as i32) }
    }
    fn proc_write_bytes(&mut self, _: i32, addr: u64, src: &[u8]) -> i32 {
        self.memory[addr as usize..][..src.len()].copy_from_slice(src);
        0
    }
    fn host_clock_gettime(&mut self, clock_id: u32) -> Result<(i64, i64), Errno> {
        self.clock_reads += 1;
        if clock_id == wasm_posix_shared::clock::CLOCK_REALTIME {
            return self.realtime.expect("only a test that sets it reads the real-time clock");
        }
        assert_eq!(clock_id, wasm_posix_shared::clock::CLOCK_MONOTONIC);
        self.monotonic
    }
    // A process that dies closes its standard descriptors; closing is the one
    // other operation a log test has no reason to forbid.
    fn host_close(&mut self, _: i64) -> Result<(), Errno> { Ok(()) }
    fn host_read(&mut self, _: i64, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_write(&mut self, _: i64, _: &[u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_fstat(&mut self, _: i64) -> Result<wasm_posix_shared::WasmStat, Errno> { unimplemented!() }
    fn host_readdir(&mut self, _: i64, _: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno> { unimplemented!() }
    fn host_ftruncate(&mut self, _: i64, _: i64) -> Result<(), Errno> { unimplemented!() }
    fn host_fsync(&mut self, _: i64) -> Result<(), Errno> { unimplemented!() }
    fn host_fchmod(&mut self, _: i64, _: u32) -> Result<bool, Errno> { unimplemented!() }
    fn bind_framebuffer(&mut self, _: i32, _: usize, _: usize, _: u32, _: u32, _: u32, _: u32) { unimplemented!() }
    fn unbind_framebuffer(&mut self, _: i32) { unimplemented!() }
    fn fb_write(&mut self, _: i32, _: usize, _: &[u8]) { unimplemented!() }
    fn host_getrandom(&mut self, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_connect(&mut self, _: i32, _: &[u8], _: u16, _: crate::socket::PeerCred) -> Result<(), Errno> { unimplemented!() }
    fn host_net_connect_status(&mut self, _: i32) -> Result<(), Errno> { unimplemented!() }
    fn host_net_send(&mut self, _: i32, _: &[u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_recv(&mut self, _: i32, _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
    fn host_net_close(&mut self, _: i32, _: bool) -> Result<(), Errno> { unimplemented!() }
    fn host_getaddrinfo(&mut self, _: &[u8], _: &mut [u8]) -> Result<usize, Errno> { unimplemented!() }
}
