//! In-kernel overlay for the image-backed root filesystem `/`.
//!
//! The kernel, not the host, is the filesystem authority for `/`: the portable
//! Rust kernel core owns the tree, its metadata and every mutation, so Node and
//! browser hosts see one implementation. Where `tmpfs.rs` owns the empty
//! scratch mounts, this module owns the rootfs tree — which is **not** empty,
//! so it is an *overlay*:
//!
//! - an **immutable base layer** — dirs, symlinks, and regular-file *metadata*
//!   owned in Rust, built at boot by the kernel parsing the VFS image itself
//!   ([`load_image`], reached through `kernel_rootfs_load_image`). An ordinary
//!   base file's bytes are read on demand from that image (the host serves
//!   positioned reads of it through `host_image_read`); a deferred file's bytes
//!   are resolved by the host from the URI the image recorded and kept and
//!   checked by the kernel (`crate::resolved`). Base bytes are never mutated.
//! - a **mutable overlay layer** — Rust-owned, identical to the tmpfs model:
//!   files created under `/`, and base files copied-on-write on first write.
//! - **whiteouts** hiding deleted base entries.
//!
//! [`export_tree_read`] remains a metadata-only diagnostic dump of the tree.
//! The store is **dormant by default**
//! (`set_enabled`, default off): the host enables it at boot after the image
//! has loaded.
//!
//! # Handle encoding
//! Disjoint negative-handle bands, 1e9 wide, below the tmpfs bands:
//! rootfs file `(-5e9, -4e9]`, rootfs dir `(-6e9, -5e9]`. The read/write cursor
//! lives in the per-OFD `OpenFileDesc::offset` field (like host and tmpfs
//! files), so rootfs is not a shared-cursor backing.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sha2::{Digest, Sha256};
use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};

use crate::block_source::BlockSource;
use crate::kifs_v3::deferred::AssembledDescriptor;
use crate::kifs_v3::redo_journal::MountStorage;
use crate::file_bytes::FileBytes;
use crate::directory_entries::{DirectoryEntries, PreparedDirectoryName};
use crate::metadata_budget::{MetadataReservation, ROOTFS_METADATA};
use wasm_posix_shared::Errno;
use wasm_posix_shared::WasmStat;
use wasm_posix_shared::WasmStatfs;
use wasm_posix_shared::mode::{S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK};

mod image_build;
mod image_check;
mod kifs_image;
mod kifs_install;
mod kifs_import;
mod kifs_mount;
mod metadata_export;
mod mounted;
mod ram_mount;

// Open-file creation flags we honor here (mirrors syscalls.rs / tmpfs.rs).
const O_ACCMODE: u32 = 0o3;
const O_RDONLY: u32 = 0o0;
const O_WRONLY: u32 = 0o1;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const O_DIRECTORY: u32 = 0o200000;
// These slots live inline in two contiguous vectors. Charge their actual
// target layout; directory entries and other separately owned metadata carry
// their own reservations.
const INODE_METADATA_BYTES: usize = core::mem::size_of::<Option<Inode>>();
const FREE_INODE_METADATA_BYTES: usize = core::mem::size_of::<u32>();
type OwnedMetadata = crate::metadata_budget::MetadataBytes<'static>;

fn own_metadata(bytes: &[u8]) -> Result<OwnedMetadata, Errno> {
    OwnedMetadata::copy_from(&ROOTFS_METADATA, bytes)
}

/// Directory entry type codes as reported through getdents64 `d_type`.
const DT_FIFO: u32 = 1;
const DT_DIR: u32 = 4;
const DT_REG: u32 = 8;
const DT_LNK: u32 = 10;
const DT_SOCK: u32 = 12;

/// Dirent `d_type` for an inode.
fn dirent_type(inode: &Inode) -> u8 {
    match inode.kind {
        InodeKind::Dir(_) | InodeKind::ImageDirectory { .. } => DT_DIR as u8,
        InodeKind::Symlink(_) => DT_LNK as u8,
        InodeKind::BaseRegular { .. }
        | InodeKind::Regular(_)
        | InodeKind::VolumeRegular
        | InodeKind::LazyMember { .. } => {
            DT_REG as u8
        }
        InodeKind::Special(type_bits) => {
            if type_bits & S_IFMT == S_IFSOCK {
                DT_SOCK as u8
            } else {
                DT_FIFO as u8
            }
        }
    }
}

/// Disjoint negative-handle bands, below the tmpfs bands (see `tmpfs.rs`).
pub const ROOTFS_FILE_HANDLE_BASE: i64 = 4_000_000_000;
pub const ROOTFS_DIR_HANDLE_BASE: i64 = 5_000_000_000;
use crate::tmpfs::HANDLE_BAND_WIDTH;

/// Sentinel host handle marking an open rootfs *directory* descriptor. Distinct
/// from procfs (-150), devfs (-160), and tmpfs (-170) directory sentinels.
pub const ROOTFS_DIR_SENTINEL: i64 = -180;

/// `st_dev` for the rootfs overlay (one filesystem identity). Distinct from the
/// per-scratch-mount tmpfs devs (`0x7400_0000`+).
pub(crate) const ROOTFS_DEV: u64 = 0x7300_0000;

/// An inode in the rootfs overlay: base (immutable) kinds placed by a loader,
/// plus the mutable overlay kinds (`Regular(FileBytes)` for copied-on-write or
/// created files).
enum InodeKind {
    Dir(DirectoryEntries<'static>),
    /// A directory of the `/` image whose names are not in memory. It has at
    /// least one. See [`RootfsState::read_directory`].
    ImageDirectory { entries: u64 },
    /// A base regular file: immutable content the overlay did not create.
    /// `size` is authoritative metadata from whichever loader placed the node,
    /// and `source` says where the bytes come from — see [`BaseSource`].
    BaseRegular {
        blob_id: u64,
        size: u64,
        source: BaseSource,
    },
    /// A Rust-owned mutable regular file: either created under `/` at runtime or
    /// a base file copied-on-write on first write. Bytes live in kernel memory.
    Regular(FileBytes),
    VolumeRegular,
    /// Symbolic link holding its target path bytes.
    Symlink(OwnedMetadata),
    /// A metadata-only special file (AF_UNIX socket or FIFO). The `S_IF*` type
    /// bits are stored; the communication endpoint lives in the socket registry
    /// or fifo table, keyed by path — mirrors the tmpfs `Special` node.
    Special(u32),
    /// A lazy-archive member: metadata (`size`, mode, etc.) is authoritative
    /// from the loader like `BaseRegular`, but the bytes live in a
    /// not-yet-fetched archive (`archive_id`) at `source_path` within it. The
    /// first read fetches and decodes the archive ([`ensure_archive_member`]).
    LazyMember {
        archive_id: u32,
        source_path: OwnedMetadata,
        size: u64,
    },
}

/// Where a [`InodeKind::BaseRegular`] file's bytes come from.
///
/// The `/` image is the kernel's own artifact: the kernel mounts it and walks
/// it at boot ([`load_image`]), so for an ordinary file in
/// that image the kernel can also *read* it, through the same KIFS cursor, and
/// needs no host byte store at all. That is the whole point of `Image`: a base
/// file's bytes stop being something the host resolves by path on the kernel's
/// behalf and become something the kernel addresses in the artifact it already
/// parsed.
///
/// `Host` is what remains: bytes the image genuinely does not carry. Today that
/// is a URL-backed lazy file — the image records only its real size, and the
/// host owns the transport that fetches it — plus a base file placed by
/// [`insert_base_file`] with host-held bytes. (The RTFS manifest loader that
/// once placed whole host-walked trees this way was removed on 2026-10-02.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseSource {
    /// The bytes are in the `/` image, at KIFS inode `blob_id`. Served by the
    /// kernel's own KIFS reader; no host byte-store call.
    Image,
    /// The bytes are outside the image: fetched through the host by the
    /// deferred URI the image recorded (`ByteReq::Deferred`).
    Host,
}

struct Inode {
    kind: InodeKind,
    base_dense: bool,
    allocated_blocks: u64,
    /// This inode has had a name under `/var/log`: it was opened, linked or
    /// renamed in through one. Only the `/var/log` byte cap reads it, to keep
    /// growing writes elsewhere from paying for a walk of that directory (see
    /// [`RootfsState::var_log_admit`]). It is a hint, never proof: it is not
    /// persisted, it is never cleared when the file leaves the directory, and
    /// the walk it gates still decides membership.
    in_var_log: bool,
    /// The opaque deferred description the loaded image carried for this file,
    /// or empty when it carried none.
    ///
    /// This is RETAINED rather than reconstructed, because the kernel cannot
    /// reconstruct it: for a URL-backed base file the fetch descriptor (URL,
    /// transport, digest) lives entirely in the payload, and the only other
    /// thing identifying such a file is its inode number in the image it came
    /// from — which an export renumbers. Carrying the bytes through is what
    /// lets an exported image say where a deferred file's content is without
    /// the kernel ever parsing what it says. See [`crate::sdef`].
    ///
    /// It lives on the inode rather than in a side table keyed by index so it
    /// dies with the inode; a freed index cannot hand a stale payload to
    /// whatever is allocated there next.
    deferred_payload: OwnedMetadata,
    /// Where this file's bytes are, as an address the kernel relays to whoever
    /// fetches, and what they must hash to. Both retained verbatim from the
    /// image that described the file, for the same reason the payload is: this
    /// inode number does not survive an export's renumbering, so if the address
    /// is not kept beside the file, an exported image loses the only thing that
    /// says where its bytes are.
    ///
    /// Empty / [`crate::sdef::DIGEST_NONE`] when the image declared none.
    deferred_uri: OwnedMetadata,
    deferred_digest: [u8; crate::sdef::DIGEST_LEN],
    /// This file's bytes are NOT in the image, whether or not the image said
    /// where they come from.
    ///
    /// `deferred_payload` cannot answer this. A deferred file may have no fetch
    /// description, and its empty payload then looks like that of a base file
    /// the host WALKED, whose bytes are an ordinary host file and which was
    /// never deferred.
    ///
    /// Those two must not be confused, because the export treats them
    /// oppositely: a walked base file is a stub with nothing to re-emit, and a
    /// deferred file re-emitted as a stub silently becomes a zero-length
    /// ordinary file, which is the loss this flag exists to prevent.
    deferred_base: bool,
    /// Permission bits only (no `S_IFMT`).
    mode: u32,
    uid: u32,
    gid: u32,
    /// Number of directory entries (hard links) referencing this inode.
    nlink: u32,
    /// Live open descriptions (for handle validity / future unlink-while-open).
    open_count: u32,
    /// Shared-mapping references (see [`pin_mapping`]). Like `open_count`, they
    /// keep an unlinked inode alive, but they are counted apart from it on
    /// purpose: the last *descriptor* close is the moment POSIX releases the
    /// description's locks, and a live mapping must not postpone that.
    map_pins: u32,
    group_read_leases: u32,
    /// Bumped by every content mutation (see [`content_generation`]).
    content_gen: u64,
    exec_content_id: Option<core::num::NonZeroU64>,
    ino: u64,
    atime_sec: i64,
    atime_nsec: u32,
    mtime_sec: i64,
    mtime_nsec: u32,
    ctime_sec: i64,
    ctime_nsec: u32,
}

impl Inode {
    fn has_verified_deferred_bytes(&self) -> bool {
        matches!(self.kind, InodeKind::BaseRegular { source: BaseSource::Host, .. })
            && self.deferred_digest != crate::sdef::DIGEST_NONE
    }

    fn new(kind: InodeKind, mode: u32, uid: u32, gid: u32, nlink: u32, ino: u64) -> Self {
        let (sec, nsec) = now();
        Inode {
            kind,
            base_dense: true,
            allocated_blocks: 0,
            in_var_log: false,
            deferred_payload: OwnedMetadata::empty(&ROOTFS_METADATA),
            deferred_uri: OwnedMetadata::empty(&ROOTFS_METADATA),
            deferred_digest: crate::sdef::DIGEST_NONE,
            deferred_base: false,
            mode,
            uid,
            gid,
            nlink,
            open_count: 0,
            map_pins: 0,
            group_read_leases: 0,
            content_gen: 0,
            exec_content_id: None,
            ino,
            atime_sec: sec,
            atime_nsec: nsec,
            mtime_sec: sec,
            mtime_nsec: nsec,
            ctime_sec: sec,
            ctime_nsec: nsec,
        }
    }

    /// `st_size`: bytes for a file, entry count for a directory.
    fn apparent_size(&self) -> u64 {
        match &self.kind {
            InodeKind::Dir(entries) => entries.len() as u64,
            InodeKind::ImageDirectory { entries } => *entries,
            InodeKind::BaseRegular { size, .. } => *size,
            InodeKind::Regular(data) => data.len(),
            InodeKind::VolumeRegular => 0,
            InodeKind::Symlink(target) => target.len() as u64,
            InodeKind::Special(_) => 0,
            InodeKind::LazyMember { size, .. } => *size,
        }
    }

    fn stat(&self) -> WasmStat {
        let type_bits = match self.kind {
            InodeKind::Dir(_) | InodeKind::ImageDirectory { .. } => S_IFDIR,
            InodeKind::BaseRegular { .. }
            | InodeKind::Regular(_)
            | InodeKind::VolumeRegular
            | InodeKind::LazyMember { .. } => {
                S_IFREG
            }
            InodeKind::Symlink(_) => S_IFLNK,
            InodeKind::Special(type_bits) => type_bits,
        };
        let size = self.apparent_size();
        use crate::file_metadata::{REGULAR_IO_SIZE, STREAM_IO_SIZE, filesystem_blocks, memory_blocks};
        let blocks = match &self.kind {
            InodeKind::Regular(data) => memory_blocks(data.stored()),
            InodeKind::BaseRegular { source: BaseSource::Image, .. }
            | InodeKind::VolumeRegular => filesystem_blocks(
                self.allocated_blocks,
                crate::kifs_v3::BLOCK_BYTES as u64,
            ),
            InodeKind::BaseRegular { source: BaseSource::Host, .. }
            | InodeKind::LazyMember { .. } => wasm_posix_shared::STAT_BLOCKS_UNKNOWN,
            // Directory and link contents live in namespace metadata.
            InodeKind::Dir(_) | InodeKind::ImageDirectory { .. }
            | InodeKind::Symlink(_) | InodeKind::Special(_) => 0,
        };
        WasmStat {
            st_dev: ROOTFS_DEV,
            st_ino: self.ino,
            st_mode: type_bits | (self.mode & 0o7777),
            st_nlink: self.nlink,
            st_uid: self.uid,
            st_gid: self.gid,
            st_size: size,
            st_atime_sec: self.atime_sec,
            st_atime_nsec: self.atime_nsec,
            st_mtime_sec: self.mtime_sec,
            st_mtime_nsec: self.mtime_nsec,
            st_ctime_sec: self.ctime_sec,
            st_ctime_nsec: self.ctime_nsec,
            _pad: 0,
            // Image and tmpfs special nodes record only their type bits,
            // not a device number, so there is none to report.
            st_rdev: 0,
            st_blksize: if type_bits == S_IFREG { REGULAR_IO_SIZE } else { STREAM_IO_SIZE },
            st_blocks: blocks,
        }
    }

    fn is_dir(&self) -> bool {
        matches!(self.kind, InodeKind::Dir(_) | InodeKind::ImageDirectory { .. })
    }

    /// Stamp mtime and ctime (a content mutation: write, truncate), and advance
    /// the content generation.
    fn touch_modified(&mut self) {
        self.content_gen = self.content_gen.wrapping_add(1);
        self.exec_content_id = None;
        let (sec, nsec) = now();
        self.mtime_sec = sec;
        self.mtime_nsec = nsec;
        self.ctime_sec = sec;
        self.ctime_nsec = nsec;
    }

    /// Clear set-user-ID, and set-group-ID on a group-executable file, on a
    /// content-modifying operation — the POSIX "a successful write clears
    /// set-user-ID" rule, matching the host path and tmpfs.
    /// Drop set-user-ID and set-group-ID because these bytes arrived without a
    /// digest to check them against.
    ///
    /// The rule: *the setuid bit is not honoured on unverified bytes.* A
    /// deferred setuid-root binary fetched over a URL with its
    /// LENGTH as the only check is bytes of the right size from wherever the
    /// host got them — a substituting host, a poisoned cache, a network
    /// position — executing as root inside the guest.
    ///
    /// Demoted rather than refused, which is what "not honoured" says. The file
    /// still runs; it runs as the calling user. Refusing would make an image
    /// that predates digests unbootable, and the truthful statement is not
    /// "these bytes are wrong" — it is "nothing here can tell you they are
    /// right, so they do not get to be root."
    fn demote_setid_unverified(&mut self) {
        const S_ISUID: u32 = 0o4000;
        const S_ISGID: u32 = 0o2000;
        self.mode &= !(S_ISUID | S_ISGID);
    }

    fn clear_setid_on_modify(&mut self) {
        const S_ISUID: u32 = 0o4000;
        const S_ISGID: u32 = 0o2000;
        const S_IXGRP: u32 = 0o0010;
        self.mode &= !S_ISUID;
        if self.mode & S_IXGRP != 0 {
            self.mode &= !S_ISGID;
        }
    }
}

struct DirIter {
    directory: u32,
    last_name: Option<Vec<u8>>,
    exhausted: bool,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InodeReservationFailure {
    Arena,
    Reclamation,
}

struct RootfsState {
    kifs: Option<kifs_mount::MountedKifs>,
    inodes: Vec<Option<Inode>>,
    free_inodes: Vec<u32>,
    arena_metadata: MetadataReservation<'static>,
    #[cfg(test)]
    fail_inode_reservation: Option<InodeReservationFailure>,
    /// Tests lower [`VAR_LOG_BYTE_LIMIT`] to exercise the cap without
    /// writing 64 MiB.
    #[cfg(test)]
    var_log_byte_limit: u64,
    /// Walks of the `/var/log` subtree, so tests can see which writes pay one.
    #[cfg(test)]
    var_log_walks: core::cell::Cell<u32>,
    /// Sizings a cap check made of the written file, so tests can see which
    /// writes did any cap work at all.
    #[cfg(test)]
    var_log_sizings: core::cell::Cell<u32>,
    /// Root ("/") inode index, created on first use.
    root: Option<u32>,
    dir_iters: Vec<Option<DirIter>>,
    free_dir_iters: Vec<u32>,
    /// Inode numbers for overlay-created inodes; base inos come from the
    /// loader. Starts high to avoid colliding with typical manifest inos.
    next_ino: u64,
    /// Lazy-archive registry, populated by the loader from the image's archive
    /// declarations: `archive_id -> ArchiveEntry`. Consumed by the
    /// byte-serving path ([`ensure_archive_member`]); cleared by `reset()` like
    /// the rest of the store, so a failed load never leaves stale entries.
    archives: BTreeMap<u32, ArchiveEntry>,
    /// Set by [`set_export_timestamp`]; overrides every emitted inode's times.
    export_timestamp_ms: Option<u64>,
    /// The capacity a builder asked the next exported image to have, if any.
    ///
    /// A product declares this (`expectedMaxByteLength`) and its publication
    /// gate checks the artifact against it. Without it the export sizes to its
    /// own tree, so the image has no runtime growth room and meets no declared
    /// capacity.
    image_capacity_bytes: Option<u64>,
    /// Image metadata for the next export, as opaque bytes. The kernel neither
    /// writes nor reads what is in here — `version`, `kernelAbi`, `createdBy`
    /// are the builder's statements about its own artifact — but the section
    /// has to be in the container, and the container is the kernel's to write.
    image_metadata: Option<OwnedMetadata>,
    /// Where the `/` VFS image's KIFS filesystem lives inside the container,
    /// and the superblock geometry [`load_image`] already validated. `None`
    /// until an image is loaded, and cleared by `reset()` with the rest of the
    /// store, so a failed load never leaves a geometry pointing at a tree that
    /// is not there.
    ///
    /// Held because the image is the byte store for every `BaseSource::Image`
    /// file, for the life of the session — not just for the boot walk.
    image: Option<ImageGeometry>,
    /// The names in the image, for the directories not in memory.
    image_tree: Option<Box<kifs_image::ImageTree>>,
    /// Drop unchanged directories once the metadata budget has less than this
    /// left. See [`make_room`].
    low_room: usize,
    /// The mounted disk is a builder's: see [`image_build`].
    building: bool,
    /// Set-id files that a disk made of the image must not trust. The check of
    /// the image found them; a loaded tree has their mode changed already.
    unproven_setid: crate::IoBuffer<u64>,
    verified_reads: crate::verified_read_cache::VerifiedReadCache,
    archive_verified_reads: crate::verified_read_cache::VerifiedReadCache,
    archive_readers: Vec<(u32, crate::zip_stream::MemberReader)>,
    archive_directories: Vec<(u32, crate::zip_stream::Directory)>,
    /// Counts reads of decoded members, to order them by last use.
    decoded_member_clock: u64,
    /// Tests set a limit small enough to exercise.
    #[cfg(test)]
    decoded_member_limit: Option<usize>,
}

/// Where the loaded `/` image keeps its files. Enough to read any of them
/// later without parsing the image's headers again.
#[derive(Debug, Clone, Copy)]
struct ImageGeometry {
    /// Length of the whole image, as the host declared it at load.
    image_len: u64,
    /// This load of the image, in the page cache.
    pages: crate::page_cache::Source,
    root: crate::kifs_v3::KifsVolumeRoot,
}

/// Registry entry for one lazy archive: manifest-authoritative `size`, plus
/// the members decoded from it.
///
/// `size` comes from the image's archive declaration and is always present.
/// `members` caches inflated members for the byte-serving path
/// ([`ensure_archive_member`]), within the limit all archives share
/// ([`RootfsState::decoded_member_limit`]). The packed archive itself is
/// never copied here: the resolver's scratch store holds it.
struct ArchiveEntry {
    /// The archive's own fetch description, retained from the image that
    /// declared it so an export can re-emit it. Empty when the image carried
    /// none.
    payload: OwnedMetadata,
    /// Where the archive is, and what its `size` fetched bytes must hash to.
    /// Retained for the same reason the payload is, and read — not merely
    /// carried — by the fetch path: the URI is what the kernel hands the host
    /// as the address, and the digest is what it checks the arriving bytes
    /// against before any of them are cached.
    uri: OwnedMetadata,
    digest: [u8; crate::sdef::DIGEST_LEN],
    size: u64,
    members: BTreeMap<Vec<u8>, DecodedArchiveMember>,
    _metadata: MetadataReservation<'static>,
}

#[derive(Clone)]
struct DecodedArchiveMember {
    bytes: Arc<Vec<u8>>,
    identity: Option<VerifiedArchiveMember>,
    /// [`RootfsState::decoded_member_clock`] at the last read.
    last_used: u64,
}

/// The exact input to an archive decoder, independent of its URI and mount.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct VerifiedArchiveMember {
    archive_digest: [u8; crate::sdef::DIGEST_LEN],
    method: u16,
    data_offset: u64,
    packed_size: u64,
    decoded_size: u64,
}

impl VerifiedArchiveMember {
    fn new(
        archive_digest: [u8; crate::sdef::DIGEST_LEN],
        method: u16,
        data_offset: u64,
        packed_size: u64,
        decoded_size: u64,
    ) -> Option<Self> {
        (archive_digest != crate::sdef::DIGEST_NONE).then_some(Self {
            archive_digest, method, data_offset, packed_size, decoded_size,
        })
    }

    pub(crate) fn cache_key(self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"kandelo:decoded-archive-member:v1\0");
        digest.update(self.archive_digest);
        digest.update(self.method.to_le_bytes());
        digest.update(self.data_offset.to_le_bytes());
        digest.update(self.packed_size.to_le_bytes());
        digest.update(self.decoded_size.to_le_bytes());
        digest.finalize().into()
    }
}

impl ArchiveEntry {
    fn new(size: u64, uri: &[u8], digest: [u8; crate::sdef::DIGEST_LEN], payload: &[u8]) -> Result<Self, Errno> {
        let metadata = ROOTFS_METADATA.reserve(4096)?;
        let uri = own_metadata(uri)?;
        let payload = own_metadata(payload)?;
        Ok(Self { payload, uri, digest, size, members: BTreeMap::new(), _metadata: metadata })
    }
}

impl RootfsState {
    fn new() -> Self {
        RootfsState {
            kifs: None,
            inodes: Vec::new(),
            free_inodes: Vec::new(),
            arena_metadata: ROOTFS_METADATA.empty(),
            #[cfg(test)]
            fail_inode_reservation: None,
            #[cfg(test)]
            var_log_byte_limit: VAR_LOG_BYTE_LIMIT,
            #[cfg(test)]
            var_log_walks: core::cell::Cell::new(0),
            #[cfg(test)]
            var_log_sizings: core::cell::Cell::new(0),
            root: None,
            dir_iters: Vec::new(),
            free_dir_iters: Vec::new(),
            next_ino: 1,
            archives: BTreeMap::new(),
            export_timestamp_ms: None,
            image: None,
            image_tree: None,
            low_room: usize::MAX,
            building: false,
            unproven_setid: crate::IoBuffer::new(),
            image_capacity_bytes: None,
            image_metadata: None,
            verified_reads: crate::verified_read_cache::VerifiedReadCache::new(),
            archive_verified_reads: crate::verified_read_cache::VerifiedReadCache::new(),
            archive_readers: Vec::new(),
            archive_directories: Vec::new(),
            decoded_member_clock: 0,
            #[cfg(test)]
            decoded_member_limit: None,
        }
    }

    /// Most bytes of decoded archive members to keep, over all archives.
    ///
    /// WHY a limit: the members are copies the kernel can decode again, but
    /// they share its memory with everything programs write. Without one, a
    /// machine that ran several large programs from archives filled its
    /// memory with programs it no longer ran, and the next read failed.
    ///
    /// WHY a quarter of the memory (twice the I/O limit, which the host sets
    /// to an eighth): a compiler and linker run again for every file they
    /// build, and decoding them each time took two to three times as long.
    /// A quarter holds the programs and libraries one compiler uses.
    fn decoded_member_limit(&self) -> usize {
        #[cfg(test)]
        if let Some(limit) = self.decoded_member_limit { return limit; }
        crate::io_buffer::IO_MEMORY.usage().1.saturating_mul(2)
    }

    /// Drop decoded members, least recently read first, until another of
    /// `size` bytes fits the limit. False if it cannot fit.
    fn make_decoded_member_room(&mut self, size: usize) -> bool {
        let Some(allowed) = self.decoded_member_limit().checked_sub(size) else { return false };
        let count = self.archives.values().map(|archive| archive.members.len()).sum();
        let mut members = Vec::new();
        if members.try_reserve_exact(count).is_err() { return false; }
        members.extend(self.archives.values().flat_map(|archive| archive.members.values())
            .map(|member| (member.last_used, member.bytes.len())));
        members.sort_unstable();
        let mut held: usize = members.iter().map(|(_, length)| length).sum();
        let mut dropped = None;
        for (last_used, length) in members {
            if held <= allowed { break; }
            held -= length;
            dropped = Some(last_used);
        }
        if let Some(dropped) = dropped {
            for archive in self.archives.values_mut() {
                archive.members.retain(|_, member| member.last_used > dropped);
            }
        }
        true
    }

    /// The cached decoding of an archive member, marked as just read.
    fn decoded_member(&mut self, archive_id: u32, path: &[u8]) -> Option<DecodedArchiveMember> {
        let member = self.archives.get_mut(&archive_id)?.members.get_mut(path)?;
        self.decoded_member_clock += 1;
        member.last_used = self.decoded_member_clock;
        Some(member.clone())
    }

    fn bump_next_ino(&mut self, seen: u64) {
        if seen >= self.next_ino {
            self.next_ino = seen + 1;
        }
    }

    /// Allocate a fresh inode number for an overlay-created file (base inos come
    /// from the loaded image or manifest; `bump_next_ino` keeps this ahead of
    /// them).
    fn alloc_ino(&mut self) -> u64 {
        let ino = self.next_ino;
        self.next_ino += 1;
        ino
    }

    fn reserve_inode_slots(&mut self, additional: usize) -> Result<(), Errno> {
        let appended = additional.saturating_sub(self.free_inodes.len());
        let required = self.inodes.len().checked_add(appended).ok_or(Errno::ENOMEM)?;
        if required != 0 && u32::try_from(required - 1).is_err() {
            return Err(Errno::ENOMEM);
        }
        self.note_room();
        // Twice as many, or an eighth more where that does not fit.
        let grown = |capacity: usize, part: usize| if required > capacity {
            required.max(capacity.saturating_add(capacity / part)).max(4)
        } else { capacity };
        let grown = |part| (grown(self.inodes.capacity(), part), grown(self.free_inodes.capacity(), part));
        let (mut inode_capacity, mut free_capacity) = grown(1);
        let charge = |inodes: usize, free: usize| inodes.checked_mul(INODE_METADATA_BYTES)
            .and_then(|bytes| free.checked_mul(FREE_INODE_METADATA_BYTES).and_then(|free| bytes.checked_add(free)))
            .ok_or(Errno::ENOMEM);
        let previous = self.arena_metadata.bytes();
        if self.arena_metadata.resize(charge(inode_capacity, free_capacity)?).is_err() {
            (inode_capacity, free_capacity) = grown(8);
            self.arena_metadata.resize(charge(inode_capacity, free_capacity)?)?;
        }
        let temporary_bytes = charge(
            if inode_capacity > self.inodes.capacity() { self.inodes.capacity() } else { 0 },
            if free_capacity > self.free_inodes.capacity() { self.free_inodes.capacity() } else { 0 },
        )?;
        let temporary = match ROOTFS_METADATA.reserve_temporary(temporary_bytes) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.arena_metadata.resize(previous).expect("arena reservation rollback failed");
                return Err(error);
            }
        };
        let result = (|| {
            #[cfg(test)]
            if inode_capacity > self.inodes.capacity()
                && self.fail_inode_reservation == Some(InodeReservationFailure::Arena)
            { return Err(Errno::ENOMEM); }
            self.inodes.try_reserve_exact(inode_capacity.saturating_sub(self.inodes.len())).map_err(|_| Errno::ENOMEM)?;
            #[cfg(test)]
            if free_capacity > self.free_inodes.capacity()
                && self.fail_inode_reservation == Some(InodeReservationFailure::Reclamation)
            { return Err(Errno::ENOMEM); }
            self.free_inodes.try_reserve_exact(free_capacity.saturating_sub(self.free_inodes.len()))
                .map_err(|_| Errno::ENOMEM)
        })();
        self.arena_metadata.resize(charge(self.inodes.capacity(), self.free_inodes.capacity())?)?;
        drop(temporary);
        result
    }

    /// Ask for [`make_room`] when the metadata budget runs low.
    fn note_room(&mut self) {
        let (used, limit) = ROOTFS_METADATA.usage();
        let room = limit.saturating_sub(used);
        if room > limit / 2 { self.low_room = usize::MAX; }
        if room < self.low_room.min(limit / 4) { NEEDS_ROOM.store(true, Ordering::Relaxed); }
    }

    fn stamp_namespace_timestamps(&mut self, timestamps: &[(u32, NamespaceTimestamp)]) {
        let (sec, nsec) = now();
        for &(index, stamp) in timestamps {
            if let Some(inode) = self.get_mut(index) {
                if matches!(stamp, NamespaceTimestamp::Modified) {
                    inode.mtime_sec = sec;
                    inode.mtime_nsec = nsec;
                }
                inode.ctime_sec = sec;
                inode.ctime_nsec = nsec;
            }
        }
    }

    fn link_unpublished_inode(&mut self, parent: u32, name: &[u8], child: u32) -> Result<(), Errno> {
        let result = match self.get_mut(parent).map(|inode| &mut inode.kind) {
            Some(InodeKind::Dir(entries)) => entries.try_insert(name, child).map(|_| ()),
            _ => Err(Errno::ENOTDIR),
        };
        if result.is_ok() {
            self.stamp_namespace_timestamps(&[(parent, NamespaceTimestamp::Modified)]);
        } else {
            self.inodes[child as usize] = None;
            self.free_inodes.push(child);
        }
        result
    }

    fn insert_inode(&mut self, inode: Inode) -> Result<u32, Errno> {
        self.reserve_inode_slots(1)?;
        Ok(self.insert_prepared_inode(inode))
    }

    fn insert_prepared_inode(&mut self, inode: Inode) -> u32 {
        assert!(self.free_inodes.capacity() >= self.inodes.len());
        if let Some(idx) = self.free_inodes.pop() {
            self.inodes[idx as usize] = Some(inode);
            idx
        } else {
            assert!(self.inodes.len() < self.inodes.capacity());
            assert!(self.free_inodes.capacity() > self.inodes.len());
            let idx = self.inodes.len() as u32;
            self.inodes.push(Some(inode));
            idx
        }
    }

    fn release_unreferenced_inode(&mut self, index: u32) -> Result<(), Errno> {
        mounted::release_inode(self, index)
    }

    fn invalidate_verified_uri(&mut self, uri: &[u8]) {
        // The bytes are refused (`ByteReq::DiscardDeferred` follows, and the
        // resolver forgets them). Rejection is rare, so everything cached of any
        // file goes: the archives of a mounted disk are not in `self.archives`.
        self.verified_reads.clear();
        self.archive_verified_reads.clear();
        self.archive_readers.clear();
        self.archive_directories.clear();
        for archive in self.archives.values_mut().filter(|archive| archive.uri == uri) {
            archive.members.clear();
        }
    }

    fn get(&self, idx: u32) -> Option<&Inode> {
        self.inodes.get(idx as usize).and_then(|slot| slot.as_ref())
    }

    fn get_mut(&mut self, idx: u32) -> Option<&mut Inode> {
        self.inodes
            .get_mut(idx as usize)
            .and_then(|slot| slot.as_mut())
    }

    /// Walk `components` from the root, returning the target inode index. Every
    /// intermediate component must be an existing directory.
    fn walk(&mut self, mut cur: u32, components: &[&[u8]]) -> Result<u32, Errno> {
        for comp in components {
            cur = self.child(cur, comp)?.ok_or(Errno::ENOENT)?;
        }
        Ok(cur)
    }

    fn child(&mut self, directory: u32, name: &[u8]) -> Result<Option<u32>, Errno> {
        Ok(match &self.get(directory).ok_or(Errno::ENOENT)?.kind {
            InodeKind::Dir(entries) => entries.get(name),
            _ => self.names(directory)?.get(name),
        }.copied())
    }

    /// Read a directory of the `/` image into memory, when something looks in
    /// it. An image can have more files than memory has room for, and a
    /// computer looks at few of them. [`make_room`] drops it again.
    ///
    /// A failure changes nothing. An in-thread call may be refused here and
    /// run again on the kernel Worker, so a call reads the directories it
    /// needs before it changes anything.
    fn read_directory(&mut self, index: u32) -> Result<(), Errno> {
        match self.get(index).ok_or(Errno::ENOENT)?.kind {
            InodeKind::ImageDirectory { .. } => kifs_image::read_directory(self, index),
            _ => Ok(()),
        }
    }

    /// Read every directory that is still only in the image.
    fn read_every_directory(&mut self) -> Result<(), Errno> {
        // What is read adds directories, mostly at the end.
        let mut more = self.image_tree.is_some();
        while core::mem::take(&mut more) {
            let mut index = 0;
            while index < self.inodes.len() {
                if matches!(&self.inodes[index], Some(inode) if matches!(inode.kind, InodeKind::ImageDirectory { .. })) {
                    self.read_directory(index as u32)?;
                    more = true;
                }
                index += 1;
            }
        }
        Ok(())
    }

    /// The names in the directory at `index`.
    fn names(&mut self, index: u32) -> Result<&mut DirectoryEntries<'static>, Errno> {
        self.read_directory(index)?;
        match &mut self.get_mut(index).ok_or(Errno::ENOENT)?.kind {
            InodeKind::Dir(entries) => Ok(entries),
            _ => Err(Errno::ENOTDIR),
        }
    }

    /// Resolve a path to (parent_dir_idx, final_component, target_if_present).
    /// The root itself is returned as `(root, None, Some(root))`. Mirrors the
    /// tmpfs resolver.
    fn resolve<'a>(
        &mut self,
        rel: &'a [&'a [u8]],
    ) -> Result<(u32, Option<&'a [u8]>, Option<u32>), Errno> {
        let root = self.mount_root()?;
        if rel.is_empty() {
            return Ok((root, None, Some(root)));
        }
        let (parent_comps, last) = rel.split_at(rel.len() - 1);
        let parent = self.walk(root, parent_comps)?;
        let last = last[0];
        let target = self.child(parent, last)?;
        Ok((parent, Some(last), target))
    }

    /// Free an inode if it has no remaining names and no open descriptions
    /// (POSIX unlink-while-open). Base and overlay inodes alike: a base file's
    /// bytes live in the host, so dropping the inode just forgets the mapping.
    fn maybe_free(&mut self, idx: u32) {
        let drop_it = self
            .get(idx)
            .map(|inode| inode.nlink == 0 && inode.open_count == 0 && inode.map_pins == 0)
            .unwrap_or(false);
        if drop_it {
            if let Some(key) = self.get(idx).map(|inode| inode.ino) {
                self.verified_reads.invalidate(key);
                crate::psync::retire_file(ROOTFS_DEV, key, 0);
                if let Some(tree) = &mut self.image_tree {
                    tree.forget(key);
                }
            }
            self.inodes[idx as usize] = None;
            self.free_inodes.push(idx);
        }
    }

    /// Recompute a directory's link count from scratch: 2 (self + `.`) plus one
    /// per child subdirectory (each child dir's `..`). Robust against any move,
    /// replace, or removal.
    fn recompute_dir_nlink(&mut self, dir_idx: u32) {
        let child_dirs = match self.get(dir_idx) {
            Some(inode) => match &inode.kind {
                InodeKind::Dir(entries) => entries
                    .values()
                    .filter(|&&child| self.get(child).is_some_and(|i| i.is_dir()))
                    .count(),
                _ => return,
            },
            None => return,
        };
        if let Some(inode) = self.get_mut(dir_idx) {
            inode.nlink = 2 + child_dirs as u32;
        }
    }
}

/// Walk to a rootfs inode index for a metadata update. The final component is
/// not followed (the kernel already resolved symlinks per the syscall's FOLLOW
/// policy before calling), so lchown-style callers land on the link itself.
fn walk_to_inode(path: &[u8]) -> Result<u32, Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        state.walk(root, &comps)
    })
}

struct RootfsGlobal {
    locked: AtomicBool,
    state: UnsafeCell<Option<RootfsState>>,
}

struct UnlockOnDrop<'a>(&'a AtomicBool);

impl Drop for UnlockOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl RootfsGlobal {
    const fn new() -> Self {
        RootfsGlobal {
            locked: AtomicBool::new(false),
            state: UnsafeCell::new(None),
        }
    }

    fn with<R>(&'static self, f: impl FnOnce(&mut RootfsState) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        let _unlock = UnlockOnDrop(&self.locked);
        // SAFETY: `locked` serializes every access; Kandelo enters one kernel
        // instance at a time, exactly like tmpfs and the other global stores.
        let slot = unsafe { &mut *self.state.get() };
        f(slot.get_or_insert_with(RootfsState::new))
    }
}

// SAFETY: identical invariant to tmpfs's TmpfsGlobal — the spinlock is the sole
// gate and no reference escapes the closure.
unsafe impl Sync for RootfsGlobal {}

static ROOTFS: RootfsGlobal = RootfsGlobal::new();

#[derive(Clone, Copy)]
struct InodeMetadata {
    mode: u32,
    uid: u32,
    gid: u32,
    atime_sec: i64,
    atime_nsec: u32,
    mtime_sec: i64,
    mtime_nsec: u32,
    ctime_sec: i64,
    ctime_nsec: u32,
}

impl InodeMetadata {
    fn from_inode(inode: &Inode) -> Self {
        Self {
            mode: inode.mode,
            uid: inode.uid,
            gid: inode.gid,
            atime_sec: inode.atime_sec,
            atime_nsec: inode.atime_nsec,
            mtime_sec: inode.mtime_sec,
            mtime_nsec: inode.mtime_nsec,
            ctime_sec: inode.ctime_sec,
            ctime_nsec: inode.ctime_nsec,
        }
    }

    fn apply(self, inode: &mut Inode) {
        inode.mode = self.mode;
        inode.uid = self.uid;
        inode.gid = self.gid;
        inode.atime_sec = self.atime_sec;
        inode.atime_nsec = self.atime_nsec;
        inode.mtime_sec = self.mtime_sec;
        inode.mtime_nsec = self.mtime_nsec;
        inode.ctime_sec = self.ctime_sec;
        inode.ctime_nsec = self.ctime_nsec;
    }

    fn touch_changed(&mut self) {
        let (sec, nsec) = now();
        self.ctime_sec = sec;
        self.ctime_nsec = nsec;
    }
}

#[derive(Clone, Copy)]
enum NamespaceTimestamp {
    Modified,
    Changed,
}

pub fn image_length() -> Option<u64> {
    ROOTFS.with(|state| state.image.map(|geometry| geometry.image_len))
}

/// Write the kernel log's boot and mount records for the `/` image that was
/// just loaded, `entries` being what the loader counted.
///
/// The kernel's boot identity is written here, beside the rootfs identity,
/// because the kernel has no boot step of its own: it runs only when the host
/// calls an export, and loading `/` is the first call that carries something
/// worth recording. A machine started with no `/` image therefore gets no
/// boot record, which is a gap in the log and not something to paper over with
/// a record written at some unrelated call.
///
/// Both records are stamped with the host clock; without one neither is
/// written. Nothing is written when no image is loaded.
pub fn record_root_image_loaded<H: crate::process::HostIO + ?Sized>(host: &mut H, entries: usize) {
    use crate::kmsg::{klog, KlogSite};
    let Some(image_len) = image_length() else { return };
    let declared_abi = ROOTFS.with(|state| {
        state.image_metadata.as_deref().and_then(|bytes| crate::image_policy::declared_kernel_abi(bytes))
    });
    let width = if core::mem::size_of::<usize>() == 8 { "wasm64" } else { "wasm32" };
    klog(
        host,
        KlogSite::BootIdentity,
        format_args!(
            "kernel ABI {}, {width}; memory budgets: rootfs metadata {} B, I/O {} B",
            wasm_posix_shared::ABI_VERSION,
            metadata_budget_usage().1,
            io_budget_usage().1,
        ),
    );
    match declared_abi {
        Some(abi) => klog(
            host,
            KlogSite::RootImageMounted,
            format_args!("rootfs: mounted VFS image of {image_len} bytes, {entries} entries, built for kernel ABI {abi}"),
        ),
        None => klog(
            host,
            KlogSite::RootImageMounted,
            format_args!("rootfs: mounted VFS image of {image_len} bytes, {entries} entries, declares no kernel ABI"),
        ),
    };
}

pub fn sync_persistence() -> Result<(), Errno> {
    mounted::sync()
}

/// Write back what a mounted KIFS volume keeps in memory for a while. An older
/// journal has each change when the change returns.
pub fn write_back_volume() -> Result<(), Errno> {
    if mounted::has_positioned_namespace() { mounted::sync() } else { Ok(()) }
}

/// Registry of *foreign* mount prefixes: the canonical mount points of every
/// other filesystem still mounted under `/` after the host hands `/` to the
/// overlay (for example `/var/lib/kandelo-tests/runner` session-seed trees and extra
/// host mounts). As the sole `/` authority the overlay would
/// otherwise greedily claim these sibling paths and shadow the real mount, so
/// `owns_path` returns false for any path at or under a registered prefix and
/// the syscall falls through to that mount.
///
/// Populated once by the host at overlay-configure time via
/// `mount_host_directories`. tmpfs scratch mounts are excluded separately by
/// `tmpfs::owns_path`, so the overlay never claims a path under either. A
/// prefix that is exactly `/tmp` also takes `/tmp` from the tmpfs
/// (`tmpfs::claims_path`); see [`is_foreign_mount_point`].
struct ForeignMounts {
    locked: AtomicBool,
    prefixes: UnsafeCell<Vec<Vec<u8>>>,
}

impl ForeignMounts {
    const fn new() -> Self {
        ForeignMounts {
            locked: AtomicBool::new(false),
            prefixes: UnsafeCell::new(Vec::new()),
        }
    }

    fn with<R>(&'static self, f: impl FnOnce(&mut Vec<Vec<u8>>) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        let _unlock = UnlockOnDrop(&self.locked);
        // SAFETY: same invariant as RootfsGlobal — the spinlock is the sole gate
        // and no reference escapes the closure.
        let slot = unsafe { &mut *self.prefixes.get() };
        f(slot)
    }
}

// SAFETY: identical invariant to RootfsGlobal / TmpfsGlobal.
unsafe impl Sync for ForeignMounts {}

static FOREIGN_MOUNTS: ForeignMounts = ForeignMounts::new();

/// Register the set of foreign mount prefixes (see [`ForeignMounts`]) for a
/// test. `buf` is a NUL-separated list of canonical absolute mount points.
/// Replaces any previously registered set. Entries
/// that are empty, non-absolute, or exactly `/` are ignored (`/` is the
/// overlay's own root, never foreign); trailing slashes are trimmed and
/// duplicates dropped. Returns the number of prefixes registered.
///
/// Registering also makes each prefix *reachable*: see
/// [`ensure_foreign_mount_parents`]. The two belong together because a mount
/// point the overlay refuses to claim but cannot be walked to is not a mount —
/// it is an `ENOENT` the guest sees instead of the mounted filesystem.
#[cfg(test)]
pub fn set_foreign_prefixes(buf: &[u8]) -> usize {
    revoke_stat_routes();
    let mut prefixes: Vec<Vec<u8>> = Vec::new();
    for part in buf.split(|&b| b == 0) {
        if part.first() != Some(&b'/') {
            continue;
        }
        let mut p = part.to_vec();
        while p.len() > 1 && p.last() == Some(&b'/') {
            p.pop();
        }
        if p == b"/" {
            continue;
        }
        if !prefixes.iter().any(|e| e == &p) {
            prefixes.push(p);
        }
    }
    let count = prefixes.len();
    FOREIGN_MOUNTS.with(|slot| *slot = prefixes);
    ensure_foreign_mount_parents();
    count
}

/// Mount the host's directories: `buf` as for [`set_foreign_mount_roots`].
///
/// The kernel then serves nothing at or below their mount points. A mount
/// point must be a canonical absolute path, given once, that the guest can
/// reach: not below a scratch mount that hides it. Otherwise nothing changes
/// and this fails with `EINVAL`.
pub fn mount_host_directories(buf: &[u8]) -> Result<usize, Errno> {
    let mut mount_points: Vec<&[u8]> = Vec::new();
    let mut rest = buf;
    while !rest.is_empty() {
        let (_, path) = rest.split_at_checked(8).ok_or(Errno::EINVAL)?;
        let end = path.iter().position(|&byte| byte == 0).ok_or(Errno::EINVAL)?;
        let (path, next) = (&path[..end], &path[end + 1..]);
        rest = next;
        let canonical = path == b"/"
            || path.strip_prefix(b"/").is_some_and(|names| {
                names.split(|&byte| byte == b'/').all(|name| !matches!(name, b"" | b"." | b".."))
            });
        if !canonical || mount_points.contains(&path) {
            return Err(Errno::EINVAL);
        }
        mount_points.push(path);
    }
    if mount_points.iter().any(|path| crate::tmpfs::hides(path, |point| mount_points.contains(&point))) {
        return Err(Errno::EINVAL);
    }
    let count = set_foreign_mount_roots(buf);
    // The kernel's own root is no mount in it. A host that serves `/` itself
    // starts without an image.
    let prefixes = mount_points.iter().filter(|path| **path != b"/").map(|path| path.to_vec()).collect();
    FOREIGN_MOUNTS.with(|slot| *slot = prefixes);
    Ok(count)
}

/// Registry of host directory anchors: the canonical guest path of a host
/// directory, and the handle the host issued for it.
///
/// Separate from [`ForeignMounts`], which answers another question: *which
/// paths are host-owned* rather than *which host directory anchors a path*.
/// [`mount_host_directories`] sets both.
struct MountRoots {
    locked: AtomicBool,
    roots: UnsafeCell<Vec<(Vec<u8>, i64)>>,
}

impl MountRoots {
    const fn new() -> Self {
        MountRoots {
            locked: AtomicBool::new(false),
            roots: UnsafeCell::new(Vec::new()),
        }
    }

    fn with<R>(&'static self, f: impl FnOnce(&mut Vec<(Vec<u8>, i64)>) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        let _unlock = UnlockOnDrop(&self.locked);
        // SAFETY: identical invariant to RootfsGlobal / ForeignMounts — the
        // spinlock is the sole gate and no reference escapes the closure.
        let slot = unsafe { &mut *self.roots.get() };
        f(slot)
    }
}

// SAFETY: identical invariant to RootfsGlobal / ForeignMounts.
unsafe impl Sync for MountRoots {}

static MOUNT_ROOTS: MountRoots = MountRoots::new();

/// Sentinel for "the host published no root handle for `/`". A real handle is a
/// host-issued positive value, and the kernel's own synthetic handles are
/// negative and banded, so `i64::MIN` cannot collide with either.
const NO_HOST_ROOT: i64 = i64::MIN;

/// Root handle for a host that serves `/` itself. See `set_foreign_mount_roots`.
static HOST_ROOT_HANDLE: AtomicI64 = AtomicI64::new(NO_HOST_ROOT);

/// Register the host directory handles that anchor host filesystem access.
///
/// This is the anchor of the handle-only host contract. Every host file
/// operation starts from one of these handles and steps one path component at a
/// time through `host_openat`, so the host never receives a guest path, a mount
/// prefix, a `..`, or a symlink chain.
///
/// `buf` is a sequence of self-describing records, each an 8-byte little-endian
/// `i64` root handle followed by the directory's canonical guest path and a NUL
/// terminator. Records carry their prefix rather than relying on position,
/// so that no ordering is part of the contract.
///
/// A record for `/` names a host that serves the root itself rather than
/// sibling mounts beneath an overlay-owned `/`. It anchors every host path that
/// no longer-prefixed record claims.
///
/// Replaces any previously registered set. Returns the number of anchors
/// registered.
pub fn set_foreign_mount_roots(buf: &[u8]) -> usize {
    revoke_stat_routes();
    HOST_ROOT_HANDLE.store(NO_HOST_ROOT, Ordering::SeqCst);
    let mut roots: Vec<(Vec<u8>, i64)> = Vec::new();
    let mut host_root = false;
    let mut rest = buf;
    while rest.len() > 8 {
        let mut handle_bytes = [0u8; 8];
        handle_bytes.copy_from_slice(&rest[..8]);
        let handle = i64::from_le_bytes(handle_bytes);
        let body = &rest[8..];
        let Some(nul) = body.iter().position(|&b| b == 0) else {
            // An unterminated final record is a malformed payload, not a
            // shorter list. Stop rather than guess at its extent.
            break;
        };
        let mut prefix = body[..nul].to_vec();
        while prefix.len() > 1 && prefix.last() == Some(&b'/') {
            prefix.pop();
        }
        rest = &body[nul + 1..];
        if prefix.first() != Some(&b'/') {
            continue;
        }
        if prefix == b"/" {
            HOST_ROOT_HANDLE.store(handle, Ordering::SeqCst);
            host_root = true;
        } else if !roots.iter().any(|(p, _)| p == &prefix) {
            roots.push((prefix, handle));
        }
    }
    let count = roots.len() + usize::from(host_root);
    MOUNT_ROOTS.with(|slot| *slot = roots);
    count
}

/// The directory handle anchoring host paths that no mount root claims, for a
/// host that serves `/` directly rather than delegating it to the in-kernel
/// overlay.
pub(crate) fn host_root_handle() -> Option<i64> {
    match HOST_ROOT_HANDLE.load(Ordering::SeqCst) {
        NO_HOST_ROOT => None,
        handle => Some(handle),
    }
}

/// The host directory handle anchoring `path`, together with the byte length of
/// that anchor's prefix, so a caller can split `path` into (anchor,
/// components-below-the-anchor) without re-deriving the match.
///
/// Longest prefix wins, so a mount nested inside another resolves to the inner
/// mount's root. `None` means no published anchor claims this path; the caller
/// then falls back to [`host_root_handle`], and failing that answers `ENOSYS` —
/// the truthful boundary rather than a fallback to name resolution.
pub(crate) fn foreign_mount_root(path: &[u8]) -> Option<(i64, usize)> {
    MOUNT_ROOTS.with(|roots| {
        let mut best: Option<(i64, usize)> = None;
        for (p, handle) in roots.iter() {
            let p = p.as_slice();
            let matches = path == p
                || (path.len() > p.len() && path.starts_with(p) && path[p.len()] == b'/');
            if !matches {
                continue;
            }
            if best.is_none_or(|(_, len)| p.len() > len) {
                best = Some((*handle, p.len()));
            }
        }
        best
    })
}

/// Synthesise the directories leading down to every registered foreign mount
/// point, so the kernel's per-component search-permission checks can reach a
/// mount point the `/` image itself has no path to.
///
/// A foreign mount at `/usr/local/lib/kandelo` needs `/usr`, `/usr/local` and
/// `/usr/local/lib` to exist even though the mounted backend owns the final
/// component. The mount point itself is deliberately NOT created: it belongs to
/// the foreign filesystem, which the overlay does not claim
/// (see [`path_under_foreign`]).
///
/// This is the kernel half of what the TypeScript hosts used to do to their own
/// copy of the image (`ensureMountParentDirectories`). It belongs here: the
/// namespace is the kernel's, the kernel is the one enforcing the search
/// permissions, and doing it here gives every host — Node, browser, and native
/// wasmtime — the same behaviour instead of three chances to forget it. It also
/// applies to *every* registered prefix rather than only the host's "extra"
/// mounts, because reachability is a property of the mount, not of which host
/// list a mount arrived on.
///
/// It hangs off [`ForeignMounts`] and NOT off [`MountRoots`], deliberately.
/// Those registries answer different questions — *which paths are host-owned*
/// versus *which host directory anchors a path* — and reachability is the first
/// question: it is about the shape of the kernel's own namespace, not about
/// where a mount's bytes come from. A mount point still has to be walkable when
/// no handle was ever published for it. Driving it from the handle registry
/// would also impose exactly the publication order `MountRoots` documents itself
/// as avoiding, since the ancestors have to exist before any host path below
/// them resolves.
///
/// Each prefix is walked by [`mkdir_parents`], which owns the per-component
/// rules (create a missing component, descend through an existing directory or
/// a symlink to one, and stop rather than paper over anything else).
///
/// Returns the number of directories created.
pub fn ensure_foreign_mount_parents() -> usize {
    let prefixes: Vec<Vec<u8>> = FOREIGN_MOUNTS.with(|slot| slot.clone());
    prefixes
        .iter()
        .map(|prefix| mkdir_parents(prefix, 0o755, 0, 0))
        .sum()
}

/// Create the missing ancestor directories of `path`, so `path` itself becomes
/// creatable. `path`'s final component is never created — it is the thing the
/// caller is about to make, or, for a foreign mount point, the thing another
/// filesystem owns.
///
/// Per component, from the shallowest:
///
/// * missing — create a directory with `mode`/`uid`/`gid`;
/// * an existing directory — descend into it;
/// * an existing symlink — follow it within the overlay and descend if it
///   resolves to a directory (a `/usr/local -> /opt/local` image is a normal
///   shape, and a host `stat`-based check would follow it too);
/// * anything else — stop. A regular file where a directory must go is a real
///   conflict; inventing a directory over it would hide it, and the caller's
///   own operation then fails visibly at the missing component, which is the
///   truthful result.
///
/// Returns the number of directories created. It is deliberately infallible:
/// every stopping condition leaves the caller's next operation to report the
/// real error against the real path, rather than this helper guessing which
/// errno the caller wanted.
pub fn mkdir_parents(path: &[u8], mode: u32, uid: u32, gid: u32) -> usize {
    mkdir_ancestor_chain(path, mode, uid, gid).0
}

pub fn mkdir_parents_checked(path: &[u8], mode: u32, uid: u32, gid: u32) -> Result<usize, Errno> {
    let (created, result) = mkdir_ancestor_chain(path, mode, uid, gid);
    result.map(|()| created)
}

fn mkdir_ancestor_chain(path: &[u8], mode: u32, uid: u32, gid: u32) -> (usize, Result<(), Errno>) {
    let mut created = 0usize;
    let result = (|| {
        let mut components = path.split(|&byte| byte == b'/').filter(|component| !component.is_empty()).peekable();
        let mut base = crate::IoBuffer::new();
        while let Some(component) = components.next() {
            if components.peek().is_none() { break; }
            let length = base.len().checked_add(1).and_then(|length| length.checked_add(component.len())).ok_or(Errno::ENOMEM)?;
            let mut candidate = crate::IoBuffer::try_with_capacity(length)?;
            candidate.extend_from_slice(&base);
            candidate.push(b'/');
            candidate.extend_from_slice(component);
            match lstat(&candidate) {
                Err(Errno::ENOENT) => {
                    mkdir(&candidate, mode, uid, gid)?;
                    created += 1;
                    base = candidate;
                }
                Err(error) => return Err(error),
                Ok(metadata) if metadata.st_mode & S_IFMT == S_IFDIR => base = candidate,
                Ok(metadata) if metadata.st_mode & S_IFMT == S_IFLNK => {
                    let resolved = resolve_read_symlinks(&candidate)?;
                    if lstat(&resolved)?.st_mode & S_IFMT != S_IFDIR { return Err(Errno::ENOTDIR); }
                    base = crate::IoBuffer::copy_from(&resolved)?;
                }
                Ok(_) => return Err(Errno::ENOTDIR),
            }
        }
        Ok(())
    })();
    (created, result)
}

pub(crate) fn has_foreign_mounts() -> bool {
    FOREIGN_MOUNTS.with(|prefixes| !prefixes.is_empty())
}

/// Names of foreign mounts directly below a canonical directory.
pub(crate) fn foreign_mount_children(directory: &[u8]) -> Vec<Vec<u8>> {
    FOREIGN_MOUNTS.with(|prefixes| {
        prefixes
            .iter()
            .filter_map(|prefix| {
                let slash = prefix.iter().rposition(|&byte| byte == b'/')?;
                (directory == &prefix[..slash.max(1)]).then(|| prefix[slash + 1..].to_vec())
            })
            .collect()
    })
}

/// Whether `path` lies at or under a registered foreign mount prefix. The match
/// respects path-component boundaries, so a foreign mount at `/var/lib/kandelo-tests/runner`
/// matches `/var/lib/kandelo-tests/runner` and `/var/lib/kandelo-tests/runner/...` but not
/// `/var/lib/kandelo-tests/runner-extra` or a sibling `/run/other`.
fn path_under_foreign(path: &[u8]) -> bool {
    FOREIGN_MOUNTS.with(|prefixes| {
        prefixes.iter().any(|p| {
            let p = p.as_slice();
            path == p
                || (path.len() > p.len() && path.starts_with(p) && path[p.len()] == b'/')
        })
    })
}

/// Whether a KIFS volume is mounted at `/`.
pub fn is_kifs_root() -> bool {
    ROOTFS.with(|state| state.kifs.is_some())
}

/// Whether an open rootfs file's bytes are in kernel memory or read through
/// the page cache, with no other effect if the cache lacks some.
///
/// Not a deferred file or archive member: reading one can start a download,
/// and a failed read drops what was cached of it. Once the kernel holds its
/// whole contents it is an ordinary in-memory file.
#[cfg(feature = "direct-entry")]
pub fn reads_through_page_cache(handle: i64) -> bool {
    let Ok(index) = file_handle_to_inode(handle) else { return false };
    ROOTFS.with(|state| {
        state.get(index).is_some_and(|inode| match &inode.kind {
            InodeKind::Regular(_) | InodeKind::VolumeRegular => true,
            InodeKind::BaseRegular { source: BaseSource::Image, .. } => {
                inode.deferred_digest == crate::sdef::DIGEST_NONE
            }
            _ => false,
        })
    })
}

/// Whether closing any descriptor of an open rootfs file now needs no host
/// storage. The last close of an unlinked file on a KIFS volume reclaims its
/// blocks, and a failure there is kept for `fsync` to report.
#[cfg(feature = "direct-entry")]
pub fn closes_without_storage(handle: i64) -> bool {
    let Ok(index) = file_handle_to_inode(handle) else { return false };
    ROOTFS.with(|state| {
        state.kifs.is_none() || state.get(index).is_some_and(|inode| inode.nlink != 0)
    })
}

/// Whether the host registered a foreign mount at exactly `mount_point`. The
/// tmpfs asks this of its own mount points: a host mount at one that allows
/// it replaces the scratch mount there.
pub(crate) fn is_foreign_mount_point(mount_point: &[u8]) -> bool {
    FOREIGN_MOUNTS.with(|prefixes| prefixes.iter().any(|p| p.as_slice() == mount_point))
}

/// Split a canonical absolute path into non-empty components.
fn split_components(path: &[u8]) -> Vec<&[u8]> {
    path.split(|&b| b == b'/').filter(|c| !c.is_empty()).collect()
}

/// Master switch for in-kernel rootfs authority over `/`. Defaults OFF; the
/// host enables it at boot (`kernel_set_rootfs_enabled`) once the image has
/// loaded, so a kernel with no image never claims `/`.
static ROOTFS_ENABLED: AtomicBool = AtomicBool::new(false);

// Updated at mount/reset so stat requests can check support without borrowing
// the namespace. A backend supplies the generations used by its certificates.
static STAT_CERTIFICATION_SUPPORTED: AtomicBool = AtomicBool::new(false);

pub fn supports_stat_certification() -> bool {
    STAT_CERTIFICATION_SUPPORTED.load(Ordering::Acquire)
}

/// Enable or disable in-kernel rootfs authority. Returns the previous value.
pub fn set_enabled(enabled: bool) -> bool {
    revoke_stat_routes();
    ROOTFS_ENABLED.swap(enabled, Ordering::SeqCst)
}

/// Whether in-kernel rootfs authority is currently active.
pub fn is_enabled() -> bool {
    ROOTFS_ENABLED.load(Ordering::SeqCst)
}

/// Whether the overlay's `/` mount was configured `nosuid`. Defaults OFF: a
/// normal boot mounts `/` set-ID-honoring, so a setuid/setgid binary staged in
/// the overlay (for example `/usr/bin/login`, `su`, `passwd`) elevates through
/// exec exactly as it does on the host `/` mount. The host publishes the mount's
/// real flag at overlay-configure time via `set_nosuid`; `statfs` then reports
/// `ST_NOSUID` so the exec-target set-ID proposal drops the bits on a `nosuid`
/// mount and honors them otherwise. Cleared by `reset()`.
static ROOTFS_NOSUID: AtomicBool = AtomicBool::new(false);

/// Publish whether the overlay's `/` mount is `nosuid`. Returns the previous
/// value. The host calls this once at boot, after loading the image (which
/// resets it) and before enabling rootfs authority.
pub fn set_nosuid(nosuid: bool) -> bool {
    ROOTFS_NOSUID.swap(nosuid, Ordering::SeqCst)
}

/// Whether the overlay's `/` mount is currently `nosuid`.
pub fn is_nosuid() -> bool {
    ROOTFS_NOSUID.load(Ordering::SeqCst)
}

static ROOTFS_NOW_SEC: AtomicI64 = AtomicI64::new(0);
static ROOTFS_NOW_NSEC: AtomicU32 = AtomicU32::new(0);

/// Publish the current wall-clock time for subsequent metadata stamps (the core
/// stays host-free; the syscall layer reads the host clock once per mutating op).
pub fn set_now(sec: i64, nsec: u32) {
    ROOTFS_NOW_SEC.store(sec, Ordering::Relaxed);
    ROOTFS_NOW_NSEC.store(nsec, Ordering::Relaxed);
}

fn now() -> (i64, u32) {
    (
        ROOTFS_NOW_SEC.load(Ordering::Relaxed),
        ROOTFS_NOW_NSEC.load(Ordering::Relaxed),
    )
}

/// Whether a canonical path belongs to the rootfs overlay: an absolute path
/// that is owned neither by the tmpfs scratch mounts nor by a registered foreign
/// mount (a sibling filesystem still mounted under `/`, see [`ForeignMounts`]).
/// Pure predicate; does not consider whether rootfs authority is enabled.
/// Synthetic namespaces (procfs, devfs, pty, `/dev/fd`, synthetic regulars) are
/// matched *before* rootfs in `namespace_lstat_raw`, exactly where the host `/`
/// fall-through sits today, so they never reach this predicate in dispatch.
pub fn owns_path(path: &[u8]) -> bool {
    path.first() == Some(&b'/')
        && !crate::tmpfs::owns_path(path)
        && !crate::devfs::owns_path(path)
        && !crate::sysfs::is_namespace_path(path)
        && !path_under_foreign(path)
}

/// Whether the in-kernel rootfs currently claims authority over a path: rootfs
/// is enabled AND the path is a rootfs path.
pub fn claims_path(path: &[u8]) -> bool {
    is_enabled() && owns_path(path)
}

/// Whether a host handle names an open rootfs regular file.
pub fn is_rootfs_file_handle(handle: i64) -> bool {
    handle <= -ROOTFS_FILE_HANDLE_BASE && handle > -ROOTFS_DIR_HANDLE_BASE
}

/// Whether a host handle names an open rootfs directory stream.
pub fn is_rootfs_dir_handle(handle: i64) -> bool {
    handle <= -ROOTFS_DIR_HANDLE_BASE
        && handle > -(ROOTFS_DIR_HANDLE_BASE + HANDLE_BAND_WIDTH)
}

fn file_handle_to_inode(handle: i64) -> Result<u32, Errno> {
    if !is_rootfs_file_handle(handle) {
        return Err(Errno::EBADF);
    }
    u32::try_from(-handle - ROOTFS_FILE_HANDLE_BASE).map_err(|_| Errno::EBADF)
}

fn inode_to_file_handle(idx: u32) -> i64 {
    -(ROOTFS_FILE_HANDLE_BASE + idx as i64)
}

fn dir_handle_to_iter(handle: i64) -> Result<u32, Errno> {
    if !is_rootfs_dir_handle(handle) {
        return Err(Errno::EBADF);
    }
    u32::try_from(-handle - ROOTFS_DIR_HANDLE_BASE).map_err(|_| Errno::EBADF)
}

fn iter_to_dir_handle(idx: u32) -> i64 {
    -(ROOTFS_DIR_HANDLE_BASE + idx as i64)
}

// ---------------------------------------------------------------------------
// Base-tree builder (populated at boot by the image loader; used directly by
// unit tests). Parents must be inserted before their children (every loader
// walks parent-first). Each insert refuses to clobber an existing entry.
// ---------------------------------------------------------------------------

/// Clear the whole overlay (drops every inode and open stream). Used before
/// repopulating from a fresh image or manifest and by tests for isolation.
pub fn reset() {
    STAT_CERTIFICATION_SUPPORTED.store(false, Ordering::Release);
    crate::syscalls::reset_stat_results();
    revoke_stat_routes();
    clear_fifo_registry();
    ROOTFS.with(|state| *state = RootfsState::new());
    NEEDS_ROOM.store(false, Ordering::Relaxed);
    crate::page_cache::clear();
    // The host mounts its directories before it loads an image.
    #[cfg(test)]
    FOREIGN_MOUNTS.with(|slot| slot.clear());
    ROOTFS_NOSUID.store(false, Ordering::SeqCst);
    // An in-progress image export addresses the store it was built from, so a
    // reset must drop it rather than let the next chunk serve a tree that is
    // no longer there.
    reset_image_export();
}

/// The metadata budget is low and the image has directories to read again.
static NEEDS_ROOM: AtomicBool = AtomicBool::new(false);

/// Whether the next call must [`make_room`] first.
#[inline]
pub fn needs_room() -> bool { NEEDS_ROOM.load(Ordering::Relaxed) }

/// Drop the directories of the `/` image that nothing changed from memory, if
/// the metadata budget is low, so a program can visit more files than fit.
///
/// Between two system calls only: a call keeps the inode indices it found.
#[inline]
pub fn make_room() {
    if needs_room() { drop_unchanged_directories(); }
}

#[cold]
#[inline(never)]
fn drop_unchanged_directories() {
    NEEDS_ROOM.store(false, Ordering::Relaxed);
    ROOTFS.with(|state| {
        if state.image_tree.is_some() {
            // WHY no error: this is not what the caller asked for. Whatever is
            // wrong is reported when something reads a directory.
            let _ = kifs_image::drop_unchanged(state);
        }
        // This visits every file in memory. When most must stay, wait until an
        // eighth of the budget, or half of what is left, is used again.
        let (used, limit) = ROOTFS_METADATA.usage();
        let room = limit.saturating_sub(used);
        state.low_room = room - room.min(limit / 4) / 2;
    });
}

pub fn set_metadata_budget_bytes(limit: usize) -> Result<(), Errno> {
    ROOTFS_METADATA.set_limit(limit)
}

pub fn metadata_budget_usage() -> (usize, usize) {
    ROOTFS_METADATA.usage()
}

pub fn set_io_budget_bytes(limit: usize) -> Result<(), Errno> {
    let reserve = crate::io_buffer::WRITEBACK_BYTES;
    if limit <= reserve { return Err(Errno::EINVAL); }
    crate::io_buffer::IO_MEMORY.set_limit(limit - reserve)?;
    // The host sets this budget to an eighth of the kernel's memory.
    crate::kernel_memory::set_limit(limit as u64 * 8);
    Ok(())
}

pub fn io_budget_usage() -> (usize, usize) {
    let (used, limit) = crate::io_buffer::IO_MEMORY.usage();
    let (writeback_used, writeback_limit) = crate::io_buffer::WRITEBACK_MEMORY.usage();
    (used + writeback_used, limit + writeback_limit)
}

type NamespaceEntries<'a> = crate::directory_entries::DirectoryBookmark<'a>;

/// Walks what is in memory: it passes over directories of the image that have
/// not been read.
struct NamespaceCursor<'a> {
    state: &'a RootfsState,
    entries: Option<crate::directory_entries::DirectoryIter<'a>>,
    ancestors: crate::io_buffer::IoBuffer<(NamespaceEntries<'a>, usize)>,
    prefix_len: usize,
    path: crate::io_buffer::IoBuffer<u8>,
    directories: usize,
}

impl<'a> NamespaceCursor<'a> {
    fn new(state: &'a RootfsState) -> Result<Self, Errno> {
        Self::new_in(state, &crate::io_buffer::IO_MEMORY)
    }

    fn new_in(state: &'a RootfsState, budget: &'static crate::metadata_budget::MetadataBudget) -> Result<Self, Errno> {
        let entries = match state.root {
            Some(root) => match &state.get(root).ok_or(Errno::EIO)?.kind {
                InodeKind::Dir(entries) => Some(entries.iter()),
                InodeKind::ImageDirectory { .. } => None,
                _ => return Err(Errno::EIO),
            },
            None => None,
        };
        Ok(Self {
            state, entries, ancestors: crate::io_buffer::IoBuffer::new_in(budget), prefix_len: 0,
            path: crate::io_buffer::IoBuffer::new_in(budget), directories: 1,
        })
    }

    fn next(&mut self) -> Result<Option<(u32, &[u8], &Inode)>, Errno> {
        loop {
            let Some(entries) = self.entries.as_mut() else { return Ok(None) };
            if let Some((name, &index)) = entries.peek_next() {
                let inode = self.state.get(index).ok_or(Errno::EIO)?;
                if matches!(inode.kind, InodeKind::Dir(_)) {
                    if self.directories >= self.state.inodes.len() {
                        return Err(Errno::EIO);
                    }
                    let length = self.ancestors.len().checked_add(1).ok_or(Errno::ENOMEM)?;
                    if length > self.ancestors.capacity() {
                        let capacity = length.max(self.ancestors.capacity().saturating_mul(2));
                        self.ancestors.reserve_with(capacity, |ancestors| {
                            ancestors.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)
                        })?;
                    }
                }
                let length = self.prefix_len.checked_add(name.len())
                    .and_then(|length| length.checked_add(1)).ok_or(Errno::ENOMEM)?;
                if length > self.path.capacity() {
                    let capacity = length.max(self.path.capacity().saturating_mul(2));
                    self.path.reserve_with(capacity, |path| {
                        path.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)
                    })?;
                }
                self.path.truncate(self.prefix_len);
                self.path.push(b'/');
                self.path.extend_from_slice(name);
                entries.next();
                if let InodeKind::Dir(children) = &inode.kind {
                    self.directories += 1;
                    let parent = core::mem::replace(entries, children.iter());
                    self.ancestors.push((parent.bookmark(), self.prefix_len));
                    self.prefix_len = self.path.len();
                }
                return Ok(Some((index, &self.path, inode)));
            }
            match self.ancestors.pop() {
                Some((entries, prefix_len)) => {
                    self.entries = Some(entries.resume());
                    self.prefix_len = prefix_len;
                }
                None => self.entries = None,
            }
        }
    }
}

fn for_each_fifo_path(
    mut visit: impl FnMut(u32, &[u8], WasmStat) -> Result<(), Errno>,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        if !state.inodes.iter().flatten().any(|inode| matches!(inode.kind, InodeKind::Special(S_IFIFO))) {
            return Ok(());
        }
        let mut cursor = NamespaceCursor::new(state)?;
        while let Some((index, path, inode)) = cursor.next()? {
            if matches!(inode.kind, InodeKind::Special(S_IFIFO)) {
                visit(index, path, inode.stat())?;
            }
        }
        Ok(())
    })
}

fn clear_fifo_registry() {
    let registry = unsafe { crate::fifo::global_fifo_table() };
    let pipes = unsafe { crate::pipe::global_pipe_table() };
    registry.retain(|_, index| {
        let owned = pipes.get(index).and_then(|pipe| pipe.fifo_metadata())
            .is_some_and(|metadata| metadata.st_dev == ROOTFS_DEV);
        if owned {
            pipes.remove_fifo_name(index);
        }
        !owned
    });
}

struct RestoredFifo {
    index: Option<usize>,
    aliases: u32,
    metadata: WasmStat,
    newly_created: bool,
}

impl crate::prepared_map::MapMemory for RestoredFifo {
    fn heap_bytes(&self) -> Result<usize, Errno> { Ok(0) }
}

fn rootfs_fifo_path_visible(path: &[u8], metadata: WasmStat) -> Result<bool, Errno> {
    if crate::tmpfs::claims_path(path) { return Ok(false); }
    let Some(index) = unsafe { crate::fifo::global_fifo_table() }.lookup(path) else { return Ok(true) };
    let prior = unsafe { crate::pipe::global_pipe_table() }.get(index)
        .and_then(crate::pipe::PipeBuffer::fifo_metadata).ok_or(Errno::EIO)?;
    Ok(prior.st_dev == metadata.st_dev && prior.st_ino == metadata.st_ino)
}

struct PreparedFifoRegistry {
    records: crate::prepared_map::PreparedMap<u32, RestoredFifo>,
    staged: crate::io_buffer::IoBuffer<(usize, crate::pipe::PipeBuffer)>,
    names: crate::fifo::FifoTable,
}

impl PreparedFifoRegistry {
    fn prepare(
        mut walk: impl FnMut(&mut dyn FnMut(u32, &[u8], WasmStat) -> Result<(), Errno>) -> Result<(), Errno>,
    ) -> Result<Self, Errno> {
        use crate::io_buffer::{IoBuffer, IO_MEMORY};
        use crate::prepared_map::{PreparedEntry, PreparedMap};
        let mut records: PreparedMap<u32, RestoredFifo> = PreparedMap::new();
        walk(&mut |inode, path, metadata| {
            if !rootfs_fifo_path_visible(path, metadata)? { return Ok(()); }
            let existing = unsafe { crate::fifo::global_fifo_table() }.lookup(path);
            if !records.contains_key(&inode) {
                let reservation = PreparedEntry::<u32, RestoredFifo>::reserve_in(&IO_MEMORY, 0)?;
                let value = RestoredFifo { index: existing, aliases: 0, metadata, newly_created: false };
                records.insert_prepared(PreparedEntry::new_reserved_in(&IO_MEMORY, inode, value, reservation)?);
            }
            let record = records.get_mut(&inode).ok_or(Errno::EIO)?;
            if let Some(index) = existing {
                if record.index.is_some_and(|prior| prior != index) { return Err(Errno::EIO); }
                record.index = Some(index);
            } else {
                record.aliases = record.aliases.checked_add(1).ok_or(Errno::EMLINK)?;
            }
            Ok(())
        })?;
        let count = records.values().filter(|record| record.index.is_none()).count();
        for record in records.values() {
            if let Some(index) = record.index {
                let pipe = unsafe { crate::pipe::global_pipe_table() }.get(index).ok_or(Errno::EIO)?;
                pipe.fifo_name_count().checked_add(record.aliases).ok_or(Errno::EMLINK)?;
            }
        }
        let indices = unsafe { crate::pipe::global_pipe_table() }.prepare_slots(count)?;
        let mut staged = IoBuffer::new();
        staged.reserve_with(count, |values| {
            values.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)
        })?;
        records.for_each_mut(|record| {
            if record.index.is_none() {
                let index = indices[staged.len()];
                let mut pipe = crate::pipe::PipeBuffer::new_fifo(crate::pipe::DEFAULT_PIPE_CAPACITY, record.metadata);
                for _ in 1..record.aliases { pipe.add_fifo_name(); }
                pipe.update_fifo_metadata(record.metadata);
                staged.push((index, pipe));
                record.index = Some(index);
                record.newly_created = true;
            }
        });
        let mut names = crate::fifo::FifoTable::new();
        walk(&mut |inode, path, metadata| {
            if !rootfs_fifo_path_visible(path, metadata)? { return Ok(()); }
            if unsafe { crate::fifo::global_fifo_table() }.lookup(path).is_none() {
                let index = records.get(&inode).and_then(|record| record.index).ok_or(Errno::EIO)?;
                let prepared = names.prepare_registration(path, index)?;
                assert!(names.publish_registration(prepared));
            }
            Ok(())
        })?;
        Ok(Self { records, staged, names })
    }

    fn publish(self) {
        for record in self.records.values() {
            let index = record.index.expect("prepared FIFO index missing");
            if !record.newly_created {
                let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(index)
                    .expect("prepared FIFO backing missing");
                for _ in 0..record.aliases { pipe.add_fifo_name(); }
                pipe.update_fifo_metadata(record.metadata);
            }
        }
        for (index, pipe) in self.staged {
            unsafe { crate::pipe::global_pipe_table() }.publish_prepared(index, pipe);
        }
        self.names.publish_into(unsafe { crate::fifo::global_fifo_table() });
    }
}

fn restore_fifo_registry() -> Result<(), Errno> {
    let prepared = PreparedFifoRegistry::prepare(|visit| for_each_fifo_path(visit))?;
    prepared.publish();
    Ok(())
}

/// Split an absolute path into (parent components, final component). Returns
/// `None` for the root itself.
fn parent_and_last(path: &[u8]) -> Option<(Vec<&[u8]>, &[u8])> {
    let comps = split_components(path);
    if comps.is_empty() {
        return None;
    }
    let last = comps[comps.len() - 1];
    let parent = comps[..comps.len() - 1].to_vec();
    Some((parent, last))
}

fn link_into_parent(
    state: &mut RootfsState,
    parent_comps: &[&[u8]],
    last: &[u8],
    child: u32,
) -> Result<(), Errno> {
    let root = state.mount_root()?;
    let parent = state.walk(root, parent_comps)?;
    let names = state.names(parent)?;
    if names.contains_key(last) {
        return Err(Errno::EEXIST);
    }
    names.try_insert(last, child)?;
    Ok(())
}

/// Insert a base directory. For `/` this sets the root's metadata (creating the
/// root if needed) rather than adding a child.
pub fn insert_base_dir(
    path: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        state.bump_next_ino(ino);
        let Some((parent_comps, last)) = parent_and_last(path) else {
            // Root: create-or-update its metadata.
            let root = state.mount_root()?;
            if let Some(inode) = state.get_mut(root) {
                inode.mode = mode & 0o7777;
                inode.uid = uid;
                inode.gid = gid;
                inode.ino = ino;
            }
            return Ok(());
        };
        let child = state.insert_inode(Inode::new(
            InodeKind::Dir(DirectoryEntries::new()),
            mode & 0o7777,
            uid,
            gid,
            2,
            ino,
        ))?;
        let comps: Vec<&[u8]> = parent_comps.iter().map(|c| &**c).collect();
        match link_into_parent(state, &comps, last, child) {
            Ok(()) => {
                // Bump the parent's link count for the new subdirectory's `..`.
                let root = state.mount_root()?;
                if let Ok(parent) = state.walk(root, &comps) {
                    if let Some(p) = state.get_mut(parent) {
                        p.nlink += 1;
                    }
                }
                Ok(())
            }
            Err(e) => {
                // Roll back the orphaned inode.
                state.inodes[child as usize] = None;
                state.free_inodes.push(child);
                Err(e)
            }
        }
    })
}

/// Insert a base regular file whose bytes are served from the host byte store
/// (`blob_id`, `size` authoritative from the manifest).
pub fn insert_base_file(
    path: &[u8],
    blob_id: u64,
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
) -> Result<(), Errno> {
    insert_base_file_from(path, blob_id, size, mode, uid, gid, ino, BaseSource::Host)
}

/// Attach the deferred description `path`'s bytes came with, so an export can
/// re-emit it under whatever inode number it assigns.
///
/// Separate from [`insert_base_file`] because only SOME base files have one: a
/// URL-backed lazy file does, a base tree the host walked does not. Calling it
/// with an empty payload is a no-op rather than an error, so a loader need not
/// branch on whether the image declared a section.
pub fn mark_deferred_base(path: &[u8]) -> Result<(), Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        let inode = state.get_mut(idx).ok_or(Errno::ENOENT)?;
        inode.deferred_base = true;
        Ok(())
    })
}

pub fn set_deferred_payload(path: &[u8], payload: &[u8]) -> Result<(), Errno> {
    if payload.is_empty() {
        return Ok(());
    }
    if payload.len() > crate::sdef::MAX_PAYLOAD_LEN as usize {
        return Err(Errno::EINVAL);
    }
    if ROOTFS.with(|state| state.building) {
        return image_build::describe(path, None, Some(payload));
    }
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        let inode = state.get_mut(idx).ok_or(Errno::ENOENT)?;
        inode.deferred_payload = own_metadata(payload)?;
        Ok(())
    })
}

/// Attach the address and expected digest `path`'s bytes came with.
///
/// Unlike [`set_deferred_payload`], an empty URI is NOT a no-op: it is the
/// truthful record that the image named no address, and a caller that stores
/// nothing leaves whatever was there before. This one always writes what it was
/// given, because it is also how a description is corrected.
pub fn set_deferred_source(path: &[u8], uri: &[u8], digest: &[u8]) -> Result<(), Errno> {
    if uri.len() > crate::sdef::MAX_URI_LEN as usize {
        return Err(Errno::EINVAL);
    }
    let digest = crate::sdef::digest_from(digest)?;
    if ROOTFS.with(|state| state.building) {
        return image_build::describe(path, Some((uri, digest)), None);
    }
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        let inode = state.inodes.get_mut(idx as usize).and_then(Option::as_mut).ok_or(Errno::ENOENT)?;
        inode.deferred_uri = own_metadata(uri)?;
        if inode.deferred_digest != digest {
            inode.exec_content_id = None;
            if let Some(kifs) = &mut state.kifs {
                kifs.retire_exec_content_id(inode.ino);
            }
        }
        inode.deferred_digest = digest;
        Ok(())
    })
}

/// Where `path`'s deferred bytes are and what they must hash to, as the image
/// described them. `(uri, digest)`; an ordinary file yields an empty URI and
/// [`crate::sdef::DIGEST_NONE`], the same as a deferred file the image
/// described no address for.
pub fn deferred_source(
    path: &[u8],
) -> Result<(Vec<u8>, [u8; crate::sdef::DIGEST_LEN]), Errno> {
    if mounted::has_positioned_namespace() {
        let file = image_build::look(path)?.2;
        let none = (Vec::new(), crate::sdef::DIGEST_NONE);
        return Ok(file.map_or(none, |file| (file.uri().to_vec(), file.digest)));
    }
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        let inode = state.get(idx).ok_or(Errno::ENOENT)?;
        Ok((inode.deferred_uri.to_vec(), inode.deferred_digest))
    })
}

/// Insert a base regular file whose bytes are served by the kernel from the `/`
/// image itself, at KIFS inode `ino`. The image-authoritative counterpart to
/// [`insert_base_file`]: same node, no host byte store behind it.
#[allow(clippy::too_many_arguments)]
pub fn insert_image_file(
    path: &[u8],
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
) -> Result<(), Errno> {
    insert_base_file_from(path, ino, size, mode, uid, gid, ino, BaseSource::Image)
}

#[allow(clippy::too_many_arguments)]
fn insert_base_file_from(
    path: &[u8],
    blob_id: u64,
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
    source: BaseSource,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        state.bump_next_ino(ino);
        let (parent_comps, last) = parent_and_last(path).ok_or(Errno::EINVAL)?;
        let child = state.insert_inode(Inode::new(
            InodeKind::BaseRegular {
                blob_id,
                size,
                source,
            },
            mode & 0o7777,
            uid,
            gid,
            1,
            ino,
        ))?;
        let comps: Vec<&[u8]> = parent_comps.iter().map(|c| &**c).collect();
        if let Err(e) = link_into_parent(state, &comps, last, child) {
            state.inodes[child as usize] = None;
            state.free_inodes.push(child);
            return Err(e);
        }
        Ok(())
    })
}

/// Insert a base symlink holding `target` bytes.
pub fn insert_base_symlink(
    path: &[u8],
    target: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
) -> Result<(), Errno> {
    insert_base_symlink_owned(path, own_metadata(target)?, mode, uid, gid, ino)
}

fn insert_base_symlink_owned(
    path: &[u8],
    target: OwnedMetadata,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        state.bump_next_ino(ino);
        let (parent_comps, last) = parent_and_last(path).ok_or(Errno::EINVAL)?;
        let child = state.insert_inode(Inode::new(
            InodeKind::Symlink(target),
            mode & 0o7777,
            uid,
            gid,
            1,
            ino,
        ))?;
        let comps: Vec<&[u8]> = parent_comps.iter().map(|c| &**c).collect();
        if let Err(e) = link_into_parent(state, &comps, last, child) {
            state.inodes[child as usize] = None;
            state.free_inodes.push(child);
            return Err(e);
        }
        Ok(())
    })
}

pub fn insert_base_special(
    path: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
    type_bits: u32,
) -> Result<(), Errno> {
    if type_bits != S_IFIFO && type_bits != S_IFSOCK {
        return Err(Errno::EINVAL);
    }
    ROOTFS.with(|state| {
        state.bump_next_ino(ino);
        let (parent_comps, last) = parent_and_last(path).ok_or(Errno::EINVAL)?;
        let child = state.insert_inode(Inode::new(
            InodeKind::Special(type_bits),
            mode & 0o7777,
            uid,
            gid,
            1,
            ino,
        ))?;
        if let Err(error) = link_into_parent(state, &parent_comps, last, child) {
            state.inodes[child as usize] = None;
            state.free_inodes.push(child);
            return Err(error);
        }
        Ok(())
    })
}

/// Insert a lazy-archive placeholder file: `size` is authoritative metadata
/// from the loader (like [`insert_base_file`]'s `size`), while the bytes live
/// at `source_path` within archive `archive_id`, not yet fetched. Placed
/// exactly like a base file; its bytes are fetched on first read. An `ino` of
/// 0 takes the next free number, which a builder must use: only the tree knows
/// the numbers its base image already has.
#[allow(clippy::too_many_arguments)]
pub fn insert_lazy_file(
    path: &[u8],
    archive_id: u32,
    source_path: &[u8],
    size: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ino: u64,
    uri: &[u8],
    digest: &[u8],
    payload: &[u8],
) -> Result<(), Errno> {
    // `archive_id == 0` is a file fetched STANDALONE: no archive behind it, so
    // no member path either, and `uri` is the only thing that says where its
    // bytes are. That is the shape 79 files in the shipped shell image
    // have, and the shape a deferred setuid binary takes. It needs this
    // explicit branch because the archive declaration rejects id 0.
    if (archive_id == 0) != source_path.is_empty() {
        return Err(Errno::EINVAL);
    }
    if payload.len() > crate::sdef::MAX_PAYLOAD_LEN as usize {
        return Err(Errno::EINVAL);
    }
    if uri.len() > crate::sdef::MAX_URI_LEN as usize {
        return Err(Errno::EINVAL);
    }
    // An archive member is addressed by its archive; a second address here
    // would be a second author for the same fact. Same rule the section format
    // enforces, applied at the door rather than discovered at encode.
    if archive_id != 0 && !uri.is_empty() {
        return Err(Errno::EINVAL);
    }
    let digest = crate::sdef::digest_from(digest)?;
    if mounted::has_positioned_namespace() {
        // A disk numbers its files itself.
        if ino != 0 {
            return Err(Errno::EINVAL);
        }
        let file = AssembledDescriptor {
            reference: archive_id.into(), path: source_path, uri, payload, digest,
        };
        return image_build::insert_deferred(path, mode, uid, gid, size, &file);
    }
    let owned_path = own_metadata(source_path)?;
    let owned_payload = own_metadata(payload)?;
    let owned_uri = own_metadata(uri)?;
    ROOTFS.with(|state| {
        let ino = if ino == 0 { state.next_ino } else { ino };
        state.bump_next_ino(ino);
        let (parent_comps, last) = parent_and_last(path).ok_or(Errno::EINVAL)?;
        let child = state.insert_inode(Inode::new(
            InodeKind::LazyMember {
                archive_id,
                source_path: owned_path,
                size,
            },
            mode & 0o7777,
            uid,
            gid,
            1,
            ino,
        ))?;
        if let Some(inode) = state.get_mut(child) {
            inode.deferred_payload = owned_payload;
            inode.deferred_uri = owned_uri;
            inode.deferred_digest = digest;
        }
        let comps: Vec<&[u8]> = parent_comps.iter().map(|c| &**c).collect();
        if let Err(e) = link_into_parent(state, &comps, last, child) {
            state.inodes[child as usize] = None;
            state.free_inodes.push(child);
            return Err(e);
        }
        Ok(())
    })
}

/// What a builder needs to know about whether `path`'s bytes are in the image.
///
/// `(deferred, ino, size, archive_id)`. `deferred` is false for an ordinary
/// file, in which case the other fields still describe it — a caller asking
/// "is this resident?" gets its answer without a second call.
///
/// **The fields are the ones something reads, not the ones the old TypeScript
/// registry happened to expose.** Measured across the four recipes that call
/// `getLazyEntry`/`isPathDeferred`: two use the result only as a boolean, one
/// reads `size`, one reads inode identity. `url` is not here because nothing
/// reads it through this path — it lives in the deferred payload, opaque, and
/// building an accessor for it would be a floor nobody stands on.
pub fn lazy_info(path: &[u8]) -> Result<(bool, u64, u64, u32), Errno> {
    if mounted::has_positioned_namespace() {
        let (inode, size, file) = image_build::look(path)?;
        return Ok((file.is_some(), inode, size, file.map_or(0, |file| file.archive)));
    }
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        let inode = state.get(idx).ok_or(Errno::ENOENT)?;
        Ok(match &inode.kind {
            InodeKind::LazyMember {
                archive_id, size, ..
            } => (true, inode.ino, *size, *archive_id),
            // A base file whose bytes the host fetches: deferred, with no
            // archive behind it.
            InodeKind::BaseRegular {
                size,
                source: BaseSource::Host,
                ..
            } => (true, inode.ino, *size, 0),
            InodeKind::BaseRegular { size, .. } => {
                (false, inode.ino, *size, 0)
            }
            InodeKind::Regular(data) => (false, inode.ino, data.len(), 0),
            InodeKind::VolumeRegular => {
                (false, inode.ino, 0, 0)
            }
            _ => (false, inode.ino, 0, 0),
        })
    })
}

/// The `(archive_id, source_path)` of a lazy-file placeholder at `path`: which
/// archive the byte-serving path fetches and which member within it it
/// extracts. Exposed as an accessor for the loader's own tests.
pub fn lazy_member_source(path: &[u8]) -> Result<(u32, Vec<u8>), Errno> {
    if mounted::has_positioned_namespace() {
        let file = image_build::look(path)?.2.filter(|file| file.archive != 0);
        let file = file.ok_or(Errno::EINVAL)?;
        return Ok((file.archive, file.source_path().to_vec()));
    }
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let root = state.mount_root()?;
        let idx = state.walk(root, &comps)?;
        match &state.get(idx).ok_or(Errno::ENOENT)?.kind {
            InodeKind::LazyMember {
                archive_id,
                source_path,
                ..
            } => Ok((*archive_id, source_path.to_vec())),
            _ => Err(Errno::EINVAL),
        }
    })
}

/// Declare a lazy archive's total byte length, so the kernel can bound the
/// whole-archive fetch a member of it will need.
///
/// Idempotent when the length agrees, and `EINVAL` when it does not: one
/// archive with two lengths has no correct reading, and silently keeping either
/// one would decide a fetch bound by declaration order. An already-populated
/// entry keeps its fetched bytes — this declares a length, it does not reset an
/// archive.
pub fn declare_archive(archive_id: u32, bytes: u64) -> Result<(), Errno> {
    if archive_id == 0 {
        return Err(Errno::EINVAL);
    }
    ROOTFS.with(|state| match state.archives.get(&archive_id) {
        // The length agrees, so this is a re-declaration by another member of
        // the same archive, which is the ordinary case: a builder registers
        // members one at a time and each names the archive it belongs to.
        Some(existing) if existing.size == bytes => Ok(()),
        Some(_) => Err(Errno::EINVAL),
        None => {
            state.archives.insert(
                archive_id,
                ArchiveEntry::new(bytes, b"", crate::sdef::DIGEST_NONE, b"")?,
            );
            Ok(())
        }
    })
}

/// The size (in bytes) of archive `archive_id` as the loaded image declared
/// it, or `None` if no such archive was registered.
pub fn archive_size(archive_id: u32) -> Option<u64> {
    ROOTFS.with(|state| state.archives.get(&archive_id).map(|entry| entry.size))
}

/// Mount the kernel's own exchange filesystem when the mounted root has its
/// agent, and report whether it is mounted.
fn mount_exchange_for_image() -> bool {
    let agent = lstat(crate::exchange::activation::AGENT_PATH).is_ok_and(|stat| stat.st_mode & S_IFMT != S_IFDIR);
    crate::exchange::set_mounted(agent);
    agent
}

/// Mount the kernel's own exchange filesystem when the image has its agent,
/// and create its mount point and missing ancestors. Images are not required
/// to ship the mount point: the kernel creates it in the overlay (root owned,
/// 0755), the way an init system creates its runtime mount points at boot. It
/// is a real directory, so `ls /run/kandelo` shows `exchange`. An existing
/// non-directory on the way is a conflicting image: ENOTDIR, and the load
/// fails rather than booting with an unreachable mount.
fn ensure_kernel_mount_points() -> Result<(), Errno> {
    if mount_exchange_for_image() {
        let mount = crate::exchange::MOUNT_PATH;
        for (index, &byte) in mount.iter().enumerate().skip(1) {
            if byte == b'/' {
                ensure_directory(&mount[..index])?;
            }
        }
        ensure_directory(mount)?;
    }
    seed_runtime_directory_layout()?;
    Ok(())
}

/// Preserve image-owned directory permissions beneath the fresh /run mount.
/// Files, sockets and symlinks are boot-lifetime state and are not copied.
/// Composition loads deliberately skip this runtime-only initialization.
fn seed_runtime_directory_layout() -> Result<(), Errno> {
    if !crate::tmpfs::is_enabled() {
        return Ok(());
    }
    let mut pending = alloc::vec![b"/run".to_vec()];
    let mut directories = Vec::new();
    while let Some(directory) = pending.pop() {
        let handle = match opendir(&directory) {
            Err(Errno::ENOENT) if directory == b"/run" => return Ok(()),
            result => result?,
        };
        let result = (|| {
            let mut name = [0u8; 256];
            while let Some((_, _, length)) = readdir(handle, &mut name)? {
                let name = &name[..length];
                if name == b"." || name == b".." { continue; }
                let mut path = directory.clone();
                path.push(b'/');
                path.extend_from_slice(name);
                let stat = lstat(&path)?;
                if stat.st_mode & S_IFMT == S_IFDIR {
                    // A nested kernel mount has its own authoritative layout.
                    // Keep its mount-point entry visible, but do not copy its
                    // authored children or change the mounted filesystem.
                    if crate::tmpfs::mount_prefix(&path) == Some(&b"/run"[..]) {
                        pending.push(path.clone());
                    }
                    directories.push((path, stat.st_mode & 0o7777, stat.st_uid, stat.st_gid));
                }
            }
            Ok::<_, Errno>(())
        })();
        let closed = closedir(handle);
        result?;
        closed?;
    }
    // Parents were collected before their children. Collect first so an
    // unreadable image cannot silently yield an incomplete directory layout.
    for (path, mode, uid, gid) in directories {
        crate::tmpfs::seed_image_directory(b"/run", &path, mode, uid, gid)?;
    }
    Ok(())
}

fn ensure_directory(path: &[u8]) -> Result<(), Errno> {
    match mkdir(path, 0o755, 0, 0) {
        Ok(()) => Ok(()),
        Err(Errno::EEXIST) if lstat(path)?.st_mode & S_IFMT == S_IFDIR => Ok(()),
        Err(Errno::EEXIST) => Err(Errno::ENOTDIR),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// Image-authoritative base-tree load: the kernel parses its own `/` image.
// ---------------------------------------------------------------------------

/// A [`crate::block_source::BlockSource`] backed by the host's raw image window.
///
/// `BlockSource::read_exact_at` takes `&self` because a resident `[u8]` image
/// needs no mutation to serve a block; a host-backed source needs `&mut` on the
/// byte-source closure, so the closure lives behind a `RefCell`. The kernel is
/// single-threaded through this path (the whole tree build runs inside one
/// `kernel_rootfs_load_image` call), so a borrow conflict is a bug rather than
/// contention, and `try_borrow_mut` reports it as `EIO` instead of panicking.
///
/// File content is read through the page cache (`crate::page_cache`), which
/// also lets a process Worker's kernel instance read it. The boot walk is not:
/// it reads each metadata block once.
struct HostImageSource<F> {
    byte_source: core::cell::RefCell<F>,
    len: u64,
    /// The loaded image's name in the page cache, for reads of file content.
    /// `None` while loading, which walks all metadata once.
    pages: Option<crate::page_cache::Source>,
}

impl<F> HostImageSource<F>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    /// The loaded image, through the page cache.
    fn of(image: ImageGeometry, byte_source: F) -> Self {
        Self { byte_source: core::cell::RefCell::new(byte_source), len: image.image_len, pages: Some(image.pages) }
    }

    /// Read from the host's image window, whose extent the caller checked.
    fn read_host(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let mut byte_source = self.byte_source.try_borrow_mut().map_err(|_| Errno::EIO)?;
        let mut done = 0usize;
        while done < dst.len() {
            let at = offset.checked_add(done as u64).ok_or(Errno::EINVAL)?;
            let read = (*byte_source)(ByteReq::Image { offset: at }, &mut dst[done..])?;
            if read == 0 {
                return Err(Errno::EINVAL); // shorter than the declared length
            }
            done = done.checked_add(read).ok_or(Errno::EIO)?;
            if done > dst.len() {
                return Err(Errno::EIO); // host overran the buffer it was lent
            }
        }
        Ok(())
    }
}

impl<F> crate::block_source::BlockSource for HostImageSource<F>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        if dst.is_empty() {
            return Ok(());
        }
        // Two failures are possible here and they are different facts.
        //
        // `EINVAL` means the IMAGE is wrong: the kernel asked past the length
        // the host declared, or the host hit end-of-image inside a range that
        // length said it holds. Both say the container is not the size it
        // claims, which is a malformed image however it arose. Reporting them
        // identically keeps the verdict from depending on which byte the walk
        // happened to reach first.
        //
        // Any other errno means the HOST is wrong, or busy: `ENOSYS` (no image
        // source installed), `EAGAIN` (bytes not ready), `EIO` (transport). Those
        // propagate untouched, because the image may be perfectly good.
        let end = offset.checked_add(dst.len() as u64).ok_or(Errno::EINVAL)?;
        if end > self.len {
            return Err(Errno::EINVAL);
        }
        match self.pages {
            Some(pages) => crate::page_cache::read(pages, self.len, offset, dst, |at, bytes| self.read_host(at, bytes)),
            None => self.read_host(offset, dst),
        }
    }
}

/// Read from inode `ino` of the loaded `/` image. The host's whole part is
/// `ByteReq::Image`: a positioned window onto one file it already holds.
///
/// `EIO` when no image is loaded: only loading one makes a
/// `BaseSource::Image` node, so this is a kernel bug, not a host or image
/// condition.
fn read_image_bytes<F>(
    ino: u64,
    offset: u64,
    dst: &mut [u8],
    byte_source: &mut F,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let image = ROOTFS.with(|state| state.image).ok_or(Errno::EIO)?;
    kifs_image::read_file(&HostImageSource::of(image, byte_source), image.root, ino, offset, dst)
}

fn with_image_file_allocations<F, Output>(
    image: ImageGeometry,
    ino: u64,
    range: core::ops::Range<u64>,
    byte_source: &mut F,
    query: impl FnOnce(&mut dyn FnMut() -> Result<Option<u32>, Errno>) -> Result<Output, Errno>,
) -> Result<Output, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let source = HostImageSource::of(image, byte_source);
    kifs_image::with_file_allocations(&source, image.root, ino, range, query)
}

/// Write the tree as a KIFS v3 volume that is an exact copy, and compare them.
pub fn stage_kifs_v3<S: crate::positioned_storage::PositionedStorage>(
    target: S,
    capacity_blocks: u64,
    identity: [u8; 32],
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<crate::kifs_v3::KifsNamespace<S>, Errno> {
    kifs_import::stage(target, capacity_blocks, identity, &Default::default(), byte_source)
}

pub use image_build::{build_from_image, build_image, open_image};

/// Save the tree as an image: a KIFS v3 volume without an identity of its own.
/// The builders publish this. A running computer passes `resolve` to give the
/// copy addresses that work elsewhere, room to work in, and its own origin.
/// Without it, the copy keeps the addresses and the size that the computer has.
/// Nothing may change the tree meanwhile. Returns the size the image declares.
///
/// Every block is checked as it is copied, and a failed write or flush fails
/// the export. A running computer's copy is not read again: it replaces
/// nothing, and programs wait meanwhile. An image that the builders write from
/// a tree in memory is compared with that tree.
pub fn export_volume(
    target: impl crate::positioned_storage::PositionedStorage,
    resolve: Option<&ExportLazyUrlResolver>,
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<u64, Errno> {
    let _no_fill = crate::page_cache::suspend_fill();
    reclaim_io_read_caches();
    let portable = resolve
        .map(|_| {
            crate::IoBuffer::formatted(format_args!(
                r#"{{"version":1,"kernelAbi":{},"createdBy":"Kandelo live export"}}"#,
                wasm_posix_shared::ABI_VERSION,
            ))
        })
        .transpose()?;
    let mut byte_source = byte_source;
    let edits = export_edits(resolve, portable.as_deref())?;
    let (mounted, building) = ROOTFS.with(|state| (state.kifs.is_some(), state.building));
    if building {
        let capacity = export_usage(&edits, &mut byte_source)?.capacity_blocks;
        image_build::export(target, capacity, edits.time)?;
        return Ok(capacity * crate::kifs_v3::BLOCK_BYTES as u64);
    }
    if mounted {
        return ROOTFS.with(|state| {
            let mount = state.kifs.as_mut().ok_or(Errno::EIO)?;
            let portable = resolve.zip(portable.as_deref()).map(|(resolve, metadata)| {
                crate::kifs_v3::Portable { free_blocks: PORTABLE_IMAGE_HEADROOM_BLOCKS, resolve, metadata }
            });
            let copy = crate::kifs_v3::Copy { portable, ..Default::default() };
            let image = mount.copy_as_image(target, copy)?;
            Ok(image.usage().capacity_blocks * crate::kifs_v3::BLOCK_BYTES as u64)
        });
    }
    let capacity = export_usage(&edits, &mut byte_source)?.capacity_blocks;
    let identity = crate::image_reader::IMAGE_IDENTITY;
    if resolve.is_some() {
        kifs_import::write(target, capacity, identity, &edits, &mut byte_source)?;
    } else {
        kifs_import::stage(target, capacity, identity, &edits, byte_source)?;
    }
    Ok(capacity * crate::kifs_v3::BLOCK_BYTES as u64)
}

/// What the image will hold, and the size it will declare. That is the size
/// asked for. A tree that does not fit gets the size it needs and little more.
fn export_usage(
    edits: &kifs_import::Edits<'_>,
    byte_source: &mut impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<crate::kifs_v3::Usage, Errno> {
    let built = ROOTFS.with(|state| state.building.then(|| state.built_usage()));
    let mut usage = match built {
        Some(usage) => usage?,
        None => kifs_import::usage(edits, byte_source)?,
    };
    let needed = usage.allocated_blocks();
    usage.capacity_blocks = if edits.resolve.is_some() {
        needed + PORTABLE_IMAGE_HEADROOM_BLOCKS
    } else {
        let asked = ROOTFS.with(|state| state.image_capacity_bytes).unwrap_or(0);
        let asked = asked.div_ceil(crate::kifs_v3::BLOCK_BYTES as u64);
        if asked >= needed { asked } else { needed + 64 }
    };
    Ok(usage)
}

fn export_edits<'a>(
    resolve: Option<&'a ExportLazyUrlResolver>,
    metadata: Option<&'a [u8]>,
) -> Result<kifs_import::Edits<'a>, Errno> {
    let time = ROOTFS.with(|state| state.export_timestamp_ms);
    let time = time.map(|ms| {
        Ok(crate::kifs_v3::Timestamp {
            seconds: i64::try_from(ms / 1000).map_err(|_| Errno::EOVERFLOW)?,
            nanoseconds: (ms % 1000) as u32 * 1_000_000,
        })
    });
    Ok(kifs_import::Edits { time: time.transpose()?, resolve, metadata, drop_unused_archives: true })
}

/// Make a new computer's disk of the checked `/` image. `volume` is empty, or
/// already holds the bytes of a KIFS v3 image and nothing else.
///
/// [`check_image`] checked the tree and the image's promises about it. This
/// writes the computer's identity and size and starts an empty journal. File
/// contents are not read: each block is checked when a program reads it. Mount
/// the disk next.
pub fn install_image(
    volume: impl crate::positioned_storage::PositionedStorage,
    journal: impl crate::positioned_storage::PositionedStorage,
    identity: [u8; 32],
    byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), Errno> {
    let (geometry, unproven_setid) = ROOTFS.with(|state| {
        let geometry = state.image.ok_or(Errno::ENODEV)?;
        Ok((geometry, crate::IoBuffer::copy_from(&state.unproven_setid)?))
    })?;
    kifs_install::install(volume, journal, geometry, &unproven_setid, identity, byte_source)
}

/// How large the mounted disk is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DiskSize {
    /// Its file, with blocks that nothing uses any more.
    pub file: u64,
    /// A copy of it.
    pub live: u64,
}

pub fn disk_size() -> Result<DiskSize, Errno> {
    ROOTFS.with(|state| {
        let mount = state.kifs.as_ref().ok_or(Errno::ENODEV)?;
        mount.namespace.size()
    })
}

pub fn kifs_compaction_needed() -> Result<bool, Errno> {
    ROOTFS.with(|state| {
        let mount = state.kifs.as_ref().ok_or(Errno::ENODEV)?;
        mount.needs_compaction()
    })
}

pub fn prepare_kifs_handoff(
    target: Box<dyn crate::positioned_storage::PositionedStorage + Send>, identity: [u8; 32],
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let mount = state.kifs.as_mut().ok_or(Errno::ENODEV)?;
        if mount.is_journaled() {
            return Err(Errno::ENOTSUP);
        }
        let _no_fill = crate::page_cache::suspend_fill();
        mount.namespace.prepare_handoff(MountStorage::direct(target), identity)
    })
}

pub fn activate_kifs_handoff(active: Box<dyn crate::positioned_storage::PositionedStorage + Send>) -> Result<(), Errno> {
    revoke_stat_routes();
    ROOTFS.with(|state| {
        let mount = state.kifs.as_mut().ok_or(Errno::ENODEV)?;
        if mount.is_journaled() {
            return Err(Errno::ENOTSUP);
        }
        mount.namespace.activate_handoff(MountStorage::direct(cached(active)))
    })
}

pub fn cancel_kifs_handoff() -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let mount = state.kifs.as_mut().ok_or(Errno::ENODEV)?;
        if mount.is_journaled() {
            return Err(Errno::ENOTSUP);
        }
        mount.namespace.cancel_handoff();
        Ok(())
    })
}

/// Mount an explicitly selected standalone KIFS volume through the guest VFS.
pub fn mount_kifs_v3(
    storage: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
    identity: [u8; 32],
) -> Result<(), Errno> {
    install_mounted_kifs(kifs_mount::MountedKifs::open(cached(storage), identity)?)
}

/// Mount a KIFS volume and its separately owned journal.
/// The caller holds the exclusive lease to both handles. Initialization is
/// explicit so a missing journal is an error on reopen.
pub fn mount_kifs_v3_journaled(
    storage: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
    journal: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
    identity: [u8; 32],
    initialize: bool,
) -> Result<(), Errno> {
    install_mounted_kifs(kifs_mount::MountedKifs::open_journaled(
        cached(storage), journal, identity, initialize,
    )?)
}

/// Read a mounted volume through the page cache. Its journal is not: a mount
/// reads that only while it opens.
fn cached(
    storage: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
) -> Box<dyn crate::positioned_storage::PositionedStorage + Send> {
    Box::new(crate::page_cache::CachedStorage::new(storage))
}

/// Build a verified successor pair on distinct empty storage handles.
/// `publish` must synchronously publish the checkpoint binding as the new
/// durable authority. Its error fences mutations until reopen. The caller
/// owns retirement of the prior pair after successful publication.
pub fn rotate_kifs_v3_journal(
    checkpoint: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
    journal: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
    identity: [u8; 32],
    publish: impl FnOnce([u8; 32]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        let mount = state.kifs.as_mut().ok_or(Errno::ENODEV)?;
        let _no_fill = crate::page_cache::suspend_fill();
        mount.rotate_journal(cached(checkpoint), journal, identity, &state.inodes, publish)
    })?;
    revoke_stat_routes();
    Ok(())
}

fn install_mounted_kifs(mounted: kifs_mount::MountedKifs) -> Result<(), Errno> {
    reset();
    ROOTFS.with(|state| {
        state.kifs = Some(mounted);
        STAT_CERTIFICATION_SUPPORTED.store(
            state.mounted_filesystem().supports_stat_certification(),
            Ordering::Release,
        );
    });
    mount_exchange_for_image();
    // 2026-12-03: A saved generation can bypass the image loader on
    // reopen. Restore the authored /run directory permissions into the fresh
    // tmpfs before starting guest processes.
    let result = seed_runtime_directory_layout();
    if result.is_err() { reset(); }
    result
}


/// Check the `/` image that a new saved computer starts from, as
/// [`load_image`] does, without loading its tree: [`install_image`] makes the
/// disk of it, and the disk has the tree.
pub fn check_image<F>(image_len: u64, byte_source: F) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    reset();
    let source = HostImageSource { byte_source: core::cell::RefCell::new(byte_source), len: image_len, pages: None };
    let image = image_check::check(&source, |found| {
        if let image_check::Found::Metadata(bytes) = found {
            // The log names the kernel the image was built for.
            let metadata = own_metadata(bytes)?;
            ROOTFS.with(|state| state.image_metadata = Some(metadata));
        }
        Ok(())
    });
    let image = image.inspect_err(|_| reset())?;
    let entries = image.entries;
    kifs_image::adopt(image_len, crate::page_cache::Source::new(), image);
    Ok(entries)
}

/// Make the `/` image, a KIFS v3 volume, the base layer. This checks all of it,
/// read through [`ByteReq::Image`], and keeps `image`, the same bytes, to read
/// each directory from when something first looks in it. The host does not
/// resolve names; it is a positioned byte window over one image it already
/// holds.
///
/// `image_len` is the length of the whole image. Returns the number of names
/// in it. A malformed image is refused with `EINVAL` or `EIO`, one in a
/// format before v3 with `EOPNOTSUPP`, and one built for another kernel with
/// `EPROTO`. The store is empty then: a partial tree is never left behind.
pub fn load_image<F>(
    image_len: u64,
    byte_source: F,
    image: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let result = load_image_for_composition(image_len, byte_source, image).and_then(|count| {
        ensure_kernel_mount_points()?;
        Ok(count)
    });
    if result.is_err() { reset(); }
    result
}

pub fn load_image_for_composition<F>(
    image_len: u64,
    byte_source: F,
    image: Box<dyn crate::positioned_storage::PositionedStorage + Send>,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    reset();
    let source = HostImageSource { byte_source: core::cell::RefCell::new(byte_source), len: image_len, pages: None };
    let result = kifs_image::load(&source, image).and_then(|count| {
        restore_fifo_registry()?;
        Ok(count)
    });
    if result.is_err() {
        reset();
    }
    result
}

// ---------------------------------------------------------------------------
// Read-path operations.
// ---------------------------------------------------------------------------

/// lstat a canonical rootfs path. The final component is not followed (the
/// caller resolved symlinks per the syscall's FOLLOW policy already).
pub fn lstat(path: &[u8]) -> Result<WasmStat, Errno> {
    ROOTFS.with(|state| state.mounted_filesystem().lstat(path))
}

/// Where a path walk stands in the root filesystem: the directory it
/// reached. Valid only for the path walk that produced it, which holds the
/// kernel lock throughout, so no rename or removal can intervene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootfsCursor {
    Memory(u32),
    Kifs(u64),
}

/// lstat a canonical rootfs path, and return where the walk stands. When
/// `parent` is the cursor for the path's parent, this is one directory
/// lookup instead of a walk from the root.
pub fn lstat_from(path: &[u8], parent: Option<RootfsCursor>) -> Result<(WasmStat, RootfsCursor), Errno> {
    ROOTFS.with(|state| state.mounted_filesystem().lstat_from(path, parent))
}

/// readlink a rootfs symlink.
pub fn readlink(path: &[u8], buf: &mut [u8]) -> Result<usize, Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| state.mounted_filesystem().readlink(&comps, buf))
}

/// Whether a canonical rootfs path names an existing directory.
pub fn is_dir(path: &[u8]) -> bool {
    lstat(path)
        .map(|st| st.st_mode & S_IFMT == S_IFDIR)
        .unwrap_or(false)
}

/// Open (optionally creating/truncating) a rootfs regular file. Returns the
/// encoded host handle; `open_count` is incremented here and released via
/// [`release_handle`]. Copy-on-write of a base file's *bytes* is deferred to the
/// first [`write`]; `O_TRUNC` needs no base bytes (it discards them), so it
/// converts a base file to an empty overlay file directly. Directories go
/// through [`opendir`].
pub fn open(path: &[u8], flags: u32, mode: u32, uid: u32, gid: u32) -> Result<i64, Errno> {
    let path_entry = if flags & (O_CREAT | O_TRUNC) != 0 { crate::vfs_events::Entry::capture(path, lstat) } else { None };
    let result = open_mutation(path, flags, mode, uid, gid)?;
    if let Some(entry) = path_entry {
        let changed = flags & O_TRUNC != 0 && flags & O_ACCMODE != O_RDONLY;
        let identity = file_handle_to_inode(result).ok().and_then(|index| ROOTFS.with(|state| {
            state.get(index).map(|inode| rootfs_file_id(inode.ino))
        }));
        if let Some(identity) = identity { entry.committed_as(Some(identity), changed); }
        else { entry.committed(changed); }
    }
    Ok(result)
}

fn open_mutation(path: &[u8], flags: u32, mode: u32, uid: u32, gid: u32) -> Result<i64, Errno> {
    let handle = open_unmarked(path, flags, mode, uid, gid)?;
    if path_is_under_var_log(path) {
        if let Ok(index) = file_handle_to_inode(handle) {
            ROOTFS.with(|state| {
                if let Some(inode) = state.get_mut(index) { inode.in_var_log = true; }
            });
        }
    }
    Ok(handle)
}

fn open_unmarked(path: &[u8], flags: u32, mode: u32, uid: u32, gid: u32) -> Result<i64, Errno> {
    let handle = mounted::open(path, flags, mode, uid, gid)?;
    if flags & O_TRUNC != 0 && flags & O_ACCMODE != O_RDONLY {
        crate::kernel_file_mapping::notify_truncated(crate::ofd::FileType::Regular, handle, 0);
    }
    Ok(handle)
}

/// One raw-byte transport request dispatched through a single `byte_source`
/// closure. One closure rather than one per request kind: two closures each
/// capturing `&mut host` cannot both be live at one call site (borrow-checker
/// E0524), so the kernel captures `&mut host` exactly once and matches on this
/// enum to route to `HostIO::fetch_deferred` or `HostIO::image_read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByteReq {
    /// Bytes of a deferred object, addressed by the URI its image recorded.
    ///
    /// One variant for what used to be two — a base file's blob and a lazy
    /// archive's raw bytes. They were never two things to the host: both are
    /// "fetch bytes for this resource at this offset", and they were split only
    /// because the kernel addressed them by two different id namespaces. Naming
    /// the resource by URI removes the namespaces and the distinction with
    /// them, along with the `kind` discriminator the host import carried.
    ///
    /// The URI is the image's own words, carried through unread. Whoever
    /// fetches decides whether it may be fetched.
    Deferred { uri: Vec<u8>, offset: u64, size: u64 },
    /// Forget transport bytes rejected by native length or digest validation.
    /// This does not start a fetch; only a later explicit read may fetch again.
    DiscardDeferred { uri: Vec<u8> },
    /// A positioned read of the VFS image's own container bytes at `offset`.
    ///
    /// This is how the kernel parses its own `/` image ([`load_image`]) instead
    /// of being handed a host-walked manifest. It is a distinct variant rather
    /// than a reserved `blob_id` sentinel on purpose: `blob_id` means "the
    /// file's inode number" everywhere else, and making one opaque id mean two
    /// things would widen what every reader of it must understand while looking
    /// like no change. There is exactly one image per kernel, so the variant
    /// carries no id at all.
    Image { offset: u64 },
}

/// Bytes for a deferred resource, refusing one the image gave no address for.
///
/// The refusal lives HERE rather than in the host shim because this is the
/// layer that knows an image described a file and said nothing about where its
/// bytes are. Asking the host to fetch an empty string would turn that into a
/// transport error about a blank address, which describes the wrong thing.
///
/// `EIO`, never `EAGAIN`: the kernel parks and retries on `EAGAIN`, so a file
/// with no address would hang its reader forever instead of failing.
fn fetch_at<F>(
    byte_source: &mut F,
    uri: &[u8],
    size: u64,
    offset: u64,
    buf: &mut [u8],
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    if uri.is_empty() {
        return Err(Errno::EIO);
    }
    byte_source(
        ByteReq::Deferred {
            uri: uri.to_vec(),
            offset,
            size,
        },
        buf,
    )
}

impl RootfsState {
    fn archive_read_plan(&mut self, id: u32) -> Result<VerifiedFileRead, Errno> {
        let (size, digest, uri) = self.mounted_filesystem().archive(id)?;
        Ok(VerifiedFileRead { key: u64::from(id), size, digest,
            source: VerifiedSource::Deferred(uri), archive_source: true })
    }
}

struct ArchiveByteSource<'a, F> {
    plan: VerifiedFileRead,
    byte_source: core::cell::RefCell<&'a mut F>,
}

impl<F> crate::block_source::BlockSource for ArchiveByteSource<'_, F>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    fn len(&self) -> u64 { self.plan.size }

    fn read_exact_at(&self, offset: u64, target: &mut [u8]) -> Result<(), Errno> {
        let plan = &self.plan;
        if offset.checked_add(target.len() as u64).is_none_or(|end| end > plan.size) {
            return Err(Errno::EINVAL);
        }
        let mut byte_source = self.byte_source.try_borrow_mut().map_err(|_| Errno::EIO)?;
        let count = read_verified_plan(plan, offset, target, &mut **byte_source)?;
        if count != target.len() { return Err(Errno::EIO); }
        Ok(())
    }
}

fn streamed_archive_entry<S: crate::block_source::BlockSource>(
    archive: u32,
    size: u64,
    path: &[u8],
    source: &S,
) -> Result<crate::zip::ZipEntry, Errno> {
    let cached = ROOTFS.with(|state| {
        state.archive_directories.iter().position(|(id, _)| *id == archive)
            .map(|index| state.archive_directories.remove(index).1)
    });
    let directory = match cached {
        Some(directory) => directory,
        None => crate::zip_stream::Directory::read(source, size)?,
    };
    let entry = directory.find_member(source, path);
    if entry.as_ref().is_err_and(|error| *error != Errno::ENOENT) { return entry; }
    let needed = directory.retained_bytes();
    if needed > crate::zip_stream::DIRECTORY_CACHE_BYTES { return Err(Errno::ENOMEM); }
    ROOTFS.with(|state| {
        while state.archive_directories.len() >= 64 || needed + state.archive_directories.iter()
            .map(|(_, directory)| directory.retained_bytes()).sum::<usize>() > crate::zip_stream::DIRECTORY_CACHE_BYTES
        {
            state.archive_directories.remove(0);
        }
        state.archive_directories.try_reserve_exact(1).map_err(|_| Errno::ENOMEM)?;
        state.archive_directories.push((archive, directory));
        Ok::<_, Errno>(())
    })?;
    entry
}

fn read_streamed_archive_member<F>(
    archive: u32,
    path: &[u8],
    expected_size: u64,
    offset: u64,
    target: &mut [u8],
    byte_source: &mut F,
    identity: Option<&mut Option<VerifiedArchiveMember>>,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let (plan, cached) = ROOTFS.with(|state| {
        let plan = state.archive_read_plan(archive)?;
        let capacity = 2usize.saturating_sub(state.archive_readers.len());
        state.archive_readers.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM)?;
        let cached = state.archive_readers.iter().position(|(id, reader)| *id == archive && reader.entry.name == path)
            .map(|index| state.archive_readers.remove(index).1);
        Ok((plan, cached))
    })?;
    let zstd_file = matches!(&plan.source, VerifiedSource::Deferred(uri) if uri.ends_with(b".zst"));
    let size = plan.size;
    let source = ArchiveByteSource { plan, byte_source: core::cell::RefCell::new(byte_source) };
    let mut reader = match cached {
        Some(reader) => reader,
        None if zstd_file => {
            if size == 0 { return Err(Errno::EINVAL); }
            // Even a zero-length probe must verify the same compressed
            // object before accepting it as an archive member.
            source.read_exact_at(0, &mut [0])?;
            crate::zip_stream::MemberReader::from_zstd_file(path, size, expected_size)?
        }
        None => {
            let entry = streamed_archive_entry(archive, size, path, &source)?;
            crate::zip_stream::MemberReader::new(&source, size, entry)?
        }
    };
    if reader.entry.uncompressed_size as u64 != expected_size { return Err(Errno::EIO); }
    let count = reader.read_at(&source, offset, target)?;
    if let Some(identity) = identity {
        *identity = VerifiedArchiveMember::new(
            source.plan.digest, reader.entry.method, reader.data_start(),
            u64::from(reader.entry.compressed_size), expected_size,
        );
    }
    ROOTFS.with(|state| {
        if state.archive_readers.len() == 2 { state.archive_readers.remove(0); }
        state.archive_readers.push((archive, reader));
    });
    Ok(count)
}

/// Give up every decoded member. False if there were none.
pub(crate) fn drop_decoded_members() -> bool {
    ROOTFS.with(|state| {
        state.archives.values_mut().fold(false, |dropped, archive| {
            let some = !archive.members.is_empty();
            archive.members.clear();
            dropped || some
        })
    })
}

/// What [`drop_decoded_members`] would free, but for members being read.
pub(crate) fn decoded_member_bytes() -> u64 {
    ROOTFS.with(|state| {
        state.archives.values()
            .flat_map(|archive| archive.members.values())
            .map(|member| member.bytes.len() as u64)
            .sum()
    })
}

/// Decode a whole member of an archive the resolver holds, through the same
/// positioned reader persistent roots use. The buffer is allocated at the
/// member's exact size: growing it as bytes arrive would leave up to half of
/// it unused and the abandoned smaller buffers behind it as holes.
///
/// `ENOMEM` means the kernel heap cannot hold the member even without the
/// other decoded members, which are given up first.
fn decode_archive_member<F>(
    archive_id: u32,
    source_path: &[u8],
    size: u64,
    byte_source: &mut F,
) -> Result<(Vec<u8>, Option<VerifiedArchiveMember>), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let length = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
    let mut data = Vec::new();
    if crate::file_bytes::reserve(&mut data, length).is_err() {
        drop_decoded_members();
        crate::file_bytes::reserve(&mut data, length).map_err(|_| Errno::ENOMEM)?;
    }
    data.resize(length, 0);
    let mut identity = None;
    let count = read_streamed_archive_member(
        archive_id, source_path, size, 0, &mut data, byte_source, Some(&mut identity),
    )?;
    if count != length { return Err(Errno::EIO); }
    // The whole member is decoded, so its reader's window serves nothing.
    ROOTFS.with(|state| {
        state.archive_readers.retain(|(id, reader)| *id != archive_id || reader.entry.name != source_path);
    });
    Ok((data, identity))
}

/// A lazy-archive member's bytes for a read on an ephemeral root, decoded once
/// and cached. `None` if it does not fit the cache or the kernel heap; the
/// caller then reads the window it needs with [`read_streamed_archive_member`],
/// as persistent roots always do. Decoding runs outside the store lock, and
/// nothing from a refused archive is cached.
fn ensure_archive_member<F>(
    archive_id: u32,
    source_path: &[u8],
    expected_size: u64,
    byte_source: &mut F,
) -> Result<Option<DecodedArchiveMember>, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    if let Some(member) = ROOTFS.with(|state| state.decoded_member(archive_id, source_path)) {
        if member.bytes.len() as u64 != expected_size { return Err(Errno::EIO); }
        return Ok(Some(member));
    }
    // Wait for the archive and find the member in it before giving up any
    // other member for this one.
    read_streamed_archive_member(archive_id, source_path, expected_size, 0, &mut [], byte_source, None)?;
    let size = usize::try_from(expected_size).unwrap_or(usize::MAX);
    if !ROOTFS.with(|state| state.make_decoded_member_room(size)) { return Ok(None); }
    let (bytes, identity) = match decode_archive_member(archive_id, source_path, expected_size, byte_source) {
        Ok(decoded) => decoded,
        Err(Errno::ENOMEM) => return Ok(None),
        Err(error) => return Err(error),
    };
    ROOTFS.with(|state| {
        state.decoded_member_clock += 1;
        let member = DecodedArchiveMember {
            bytes: Arc::new(bytes), identity, last_used: state.decoded_member_clock,
        };
        let archive = state.archives.get_mut(&archive_id).ok_or(Errno::ENOENT)?;
        archive.members.insert(source_path.to_vec(), member.clone());
        Ok(Some(member))
    })
}

/// Materialize a base file's or lazy-archive member's bytes into a Rust-owned
/// overlay buffer (copy-on-write) if it has not been materialized yet. The
/// `byte_source` call (host byte read, or archive fetch + decode) runs
/// outside the store lock. A no-op for an already-overlay (`Regular`) file.
fn ensure_materialized<F>(idx: u32, byte_source: &mut F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    enum Base {
        None,
        BaseRegular(u64),
        ImageRegular(u64, u64),
        LazyMember(u32, Vec<u8>, u64),
    }
    // Read under the same lock as the kind, so the address and digest cannot
    // belong to a different inode than the bytes about to be fetched for it.
    let (uri, expected) = ROOTFS
        .with(|state| {
            state
                .get(idx)
                .map(|inode| (inode.deferred_uri.to_vec(), inode.deferred_digest))
        })
        .unwrap_or_default();
    let base = ROOTFS.with(|state| match state.get(idx) {
        Some(inode) => match &inode.kind {
            InodeKind::BaseRegular {
                blob_id,
                size,
                source,
            } => match source {
                BaseSource::Image => Ok(Base::ImageRegular(*blob_id, *size)),
                BaseSource::Host => Ok(Base::BaseRegular(*size)),
            },
            InodeKind::Regular(_) | InodeKind::VolumeRegular => Ok(Base::None),
            InodeKind::Dir(_) | InodeKind::ImageDirectory { .. } => Err(Errno::EISDIR),
            InodeKind::Symlink(_) => Err(Errno::EINVAL),
            InodeKind::Special(_) => Err(Errno::EINVAL),
            InodeKind::LazyMember {
                archive_id,
                source_path,
                size,
            } => Ok(Base::LazyMember(*archive_id, source_path.to_vec(), *size)),
        },
        None => Err(Errno::EBADF),
    })?;
    match base {
        Base::None => Ok(()),
        Base::BaseRegular(size) => {
            let mut data = Vec::new();
            grow_file_bytes(&mut data, usize::try_from(size).map_err(|_| Errno::ENOMEM)?, Errno::ENOMEM)?;
            let mut filled = 0usize;
            while filled < data.len() {
                let n = fetch_at(byte_source, &uri, size, filled as u64, &mut data[filled..])?;
                if n == 0 {
                    break; // short read: trust the manifest size but never spin
                }
                filled += n;
            }
            data.truncate(filled);
            // The bytes a standalone deferred file's URI served. Checked here,
            // before they become this inode's contents, for the same reason the
            // archive's are: accepting them stores them, and a stored wrong
            // answer is indistinguishable from a right one afterwards.
            if filled as u64 != size || !arrival_matches(&uri, size, &expected) {
                return Err(refuse_arrival(uri, size, byte_source));
            }
            let data = FileBytes::try_from(data)?;
            ROOTFS.with(|state| {
                if let Some(inode) = state.get_mut(idx) {
                    // Re-check: only convert if still a base file (no
                    // reentrancy in the single-threaded kernel, but keep the
                    // store the source of truth).
                    if matches!(inode.kind, InodeKind::BaseRegular { .. }) {
                        inode.kind = InodeKind::Regular(data);
                    }
                }
            });
            Ok(())
        }
        Base::ImageRegular(ino, size) => {
            let mut data = Vec::new();
            grow_file_bytes(&mut data, usize::try_from(size).map_err(|_| Errno::ENOMEM)?, Errno::ENOMEM)?;
            let mut filled = 0usize;
            while filled < data.len() {
                let n = read_image_bytes(ino, filled as u64, &mut data[filled..], byte_source)?;
                if n == 0 {
                    break; // short read: trust the image's size but never spin
                }
                filled += n;
            }
            data.truncate(filled);
            let data = FileBytes::try_from(data)?;
            ROOTFS.with(|state| {
                if let Some(inode) = state.get_mut(idx) {
                    if matches!(inode.kind, InodeKind::BaseRegular { .. }) {
                        inode.kind = InodeKind::Regular(data);
                    }
                }
            });
            Ok(())
        }
        Base::LazyMember(archive_id, source_path, size) => {
            // The archive's digest was checked as it arrived, and decoding a
            // verified archive is deterministic, so the member is not hashed
            // again: that would be a whole-member SHA-256 inside this read.
            let data = match take_archive_member(archive_id, &source_path) {
                Some(data) if data.len() as u64 == size => data,
                Some(_) => return Err(Errno::EIO),
                None => {
                    // Wait for the archive before allocating for its member.
                    read_streamed_archive_member(archive_id, &source_path, size, 0, &mut [], byte_source, None)?;
                    decode_archive_member(archive_id, &source_path, size, byte_source)?.0
                }
            };
            let data = FileBytes::try_from(data)?;
            ROOTFS.with(|state| {
                if let Some(inode) = state.get_mut(idx) {
                    // Re-check: only convert if still a lazy member.
                    if matches!(inode.kind, InodeKind::LazyMember { .. }) {
                        inode.kind = InodeKind::Regular(data);
                    }
                }
            });
            Ok(())
        }
    }
}

/// Move a decoded member, if cached, out of its archive's member cache, to
/// become an inode's own bytes.
///
/// WHY a move and not a copy: once the inode holds the bytes, the cached
/// copy serves nothing the inode does not, so keeping both doubled the
/// kernel memory a materialized member costs (two 34.6 MB copies for a
/// grouped static ScummVM image, since retired). A member still shared
/// elsewhere (never the case in the single-threaded kernel, but not assumed)
/// is decoded again instead.
fn take_archive_member(archive_id: u32, source_path: &[u8]) -> Option<Vec<u8>> {
    let member = ROOTFS.with(|state| state.archives.get_mut(&archive_id)?.members.remove(source_path))?;
    Arc::try_unwrap(member.bytes).ok()
}

/// The most regular-file content (apparent size) that may sit under `/var/log`.
///
/// `/var/log` is durable: it is served by the rootfs journal, so what it holds
/// spends the saved computer's storage quota rather than RAM. Daemons that
/// write there (the dinit service logs, the syslog daemon) rotate only what
/// they own, so the directory needs a bound of its own, and a chatty service
/// must not be able to quietly consume the user's disk. A write that would pass
/// the bound fails with `ENOSPC` -- the error a daemon can react to -- instead
/// of being dropped while the daemon believes it logged.
///
/// This is policy over the live tree, not journal state: nothing is recorded
/// for it, so recovery, checkpoints and exports are unchanged, and the figure
/// is always recomputed from what is actually under the directory.
pub const VAR_LOG_BYTE_LIMIT: u64 = 64 * 1024 * 1024;

#[cfg(test)]
fn set_var_log_byte_limit(limit: u64) {
    ROOTFS.with(|state| state.var_log_byte_limit = limit);
}

impl RootfsState {
    /// Whether the `/var/log` cap could govern `idx` at all: one inode lookup.
    /// Every cap check asks this first, so a write to a file that has never
    /// had a name under `/var/log` does nothing else for the cap.
    fn var_log_governs(&self, idx: u32) -> bool {
        self.get(idx).is_some_and(|inode| inode.in_var_log)
    }

    /// Current size of `idx`, for a cap check that has passed
    /// [`Self::var_log_governs`].
    fn var_log_file_size(&self, idx: u32) -> Result<u64, Errno> {
        #[cfg(test)]
        self.var_log_sizings.set(self.var_log_sizings.get() + 1);
        Ok(self.get(idx).ok_or(Errno::EBADF)?.apparent_size())
    }

    fn var_log_byte_limit(&self) -> u64 {
        #[cfg(test)]
        return self.var_log_byte_limit;
        #[cfg(not(test))]
        VAR_LOG_BYTE_LIMIT
    }

    /// Regular-file bytes under `/var/log`, and whether `target` is one of the
    /// files counted. `None` when the image has no `/var/log` directory
    /// (absent, or something other than a directory): there is nothing to bound.
    ///
    /// Sizes are the files' apparent sizes, so a hole counts as claimed room;
    /// a file hard-linked twice beneath the directory counts twice, which only
    /// errs toward the cap. A file renamed out of the directory stops counting
    /// (it is no longer a log); one renamed in is counted from then on, and is
    /// not itself refused.
    fn var_log_usage(&mut self, target: u32) -> Result<Option<(u64, bool)>, Errno> {
        #[cfg(test)]
        self.var_log_walks.set(self.var_log_walks.get() + 1);
        let Some(root) = self.root else { return Ok(None) };
        let dir = match self.walk(root, &[b"var", b"log"]) {
            Err(Errno::ENOENT | Errno::ENOTDIR) => return Ok(None),
            dir => dir?,
        };
        if !self.get(dir).is_some_and(Inode::is_dir) {
            return Ok(None);
        }
        let mut stack: Vec<u32> = Vec::new();
        stack.try_reserve(8).map_err(|_| Errno::ENOMEM)?;
        stack.push(dir);
        let (mut used, mut member, mut directories) = (0u64, false, 0usize);
        while let Some(index) = stack.pop() {
            self.read_directory(index)?;
            let inode = self.get(index).ok_or(Errno::EIO)?;
            match &inode.kind {
                InodeKind::Dir(entries) => {
                    // A directory has one name, so the walk is a tree; the
                    // bound only keeps a corrupt namespace from spinning here.
                    directories += 1;
                    if directories > self.inodes.len() {
                        return Err(Errno::EIO);
                    }
                    stack.try_reserve(entries.len()).map_err(|_| Errno::ENOMEM)?;
                    stack.extend(entries.values().copied());
                }
                InodeKind::Regular(_)
                | InodeKind::BaseRegular { .. }
                | InodeKind::VolumeRegular
                | InodeKind::LazyMember { .. } => {
                    used = used.saturating_add(inode.apparent_size());
                    member |= index == target;
                }
                InodeKind::ImageDirectory { .. } | InodeKind::Symlink(_) | InodeKind::Special(_) => {}
            }
        }
        Ok(Some((used, member)))
    }

    /// How far file `target`, now `old_size` bytes, may grow toward `end`
    /// under the `/var/log` cap. Returns `end` when the cap does not apply
    /// (an overwrite, or a file outside `/var/log`), a smaller end when only
    /// part of the growth fits, and `ENOSPC` when none of it does.
    fn var_log_admit(&mut self, target: u32, old_size: u64, end: u64, offset: u64) -> Result<u64, Errno> {
        if end <= old_size {
            return Ok(end);
        }
        // Callers have already passed `var_log_governs`; it is repeated here so
        // the walk can never run for a file the hint excludes.
        if !self.var_log_governs(target) {
            return Ok(end);
        }
        let Some((used, true)) = self.var_log_usage(target)? else { return Ok(end) };
        let allowed_end = old_size.saturating_add(self.var_log_byte_limit().saturating_sub(used));
        if offset >= allowed_end {
            return Err(Errno::ENOSPC);
        }
        Ok(end.min(allowed_end))
    }
}

/// Whether canonical absolute `path` names something beneath `/var/log`.
fn path_is_under_var_log(path: &[u8]) -> bool {
    let components = split_components(path);
    components.len() > 2 && components[0] == b"var" && components[1] == b"log"
}

/// Note that what `path` now names gained a name under `/var/log`, so the cap
/// governs its growth. Called after the namespace change that gave it one:
/// an `open` through the directory, or a `link` or `rename` into it. A moved
/// directory marks the files beneath it.
fn mark_var_log_names(path: &[u8]) {
    let mut components = split_components(path);
    // Anything that lands at `/var/log` or beneath it, and also a rename or
    // link whose target IS `/var` or `/var/log`: moving a tree onto an emptied
    // `/var/log` (or a tree holding `log` onto `/var`) puts every file in it
    // under the cap without any name passing through a path longer than that.
    match components.as_slice() {
        [first] if *first == b"var" => components.push(b"log"),
        [first, second, ..] if *first == b"var" && *second == b"log" => {}
        _ => return,
    }
    ROOTFS.with(|state| {
        let Some(root) = state.root else { return };
        let Ok(start) = state.walk(root, &components) else { return };
        let mut stack: Vec<u32> = Vec::new();
        // Best effort, like the push inside the walk below: an abort here
        // would make a marking failure fatal, which is exactly what the
        // contract in this function says it must not be.
        if stack.try_reserve(1).is_err() {
            return;
        }
        stack.push(start);
        while let Some(index) = stack.pop() {
            let Some(inode) = state.get_mut(index) else { continue };
            if let InodeKind::Dir(entries) = &inode.kind {
                // Best effort under allocation failure: a file left unmarked is
                // simply not capped, which is how it stood before the move.
                if stack.try_reserve(entries.len()).is_err() {
                    return;
                }
                let children: Vec<u32> = entries.values().copied().collect();
                stack.extend(children);
            } else {
                // A directory of the image not read yet passes this on.
                inode.in_var_log = true;
            }
        }
    });
}

/// `buf`, cut short where `/var/log` is full; see [`RootfsState::var_log_admit`].
fn var_log_clamp_write<'a>(idx: u32, offset: u64, buf: &'a [u8]) -> Result<&'a [u8], Errno> {
    let Some(end) = offset.checked_add(buf.len() as u64).filter(|_| !buf.is_empty()) else {
        // Empty, or an overflowing range the writers below report as EFBIG.
        return Ok(buf);
    };
    ROOTFS.with(|state| {
        // The hint comes first, before the file is even sized: a write to a
        // file the cap cannot govern leaves here after one inode lookup.
        if !state.var_log_governs(idx) {
            return Ok(buf);
        }
        let old_size = state.var_log_file_size(idx)?;
        let admitted = state.var_log_admit(idx, old_size, end, offset)?;
        Ok(&buf[..(admitted - offset) as usize])
    })
}

/// Write `buf` at `offset`, copying a base file into the overlay first, then
/// growing (zero-filling any gap) as needed.
pub fn write<F>(handle: i64, offset: i64, buf: &[u8], byte_source: F) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let result = write_mutation(handle, offset, buf, byte_source)?;
    if result > 0 { publish_handle_change(handle); }
    Ok(result)
}

fn write_mutation<F>(handle: i64, offset: i64, buf: &[u8], byte_source: F) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let idx = file_handle_to_inode(handle)?;
    reject_group_read_lease_write(idx)?;
    if offset < 0 {
        return Err(Errno::EINVAL);
    }
    mounted::write(idx, offset, buf, byte_source)
}

/// Give a buffer for the bytes of a file that `/`'s image holds `new_len`
/// zeros, or report `err` when kernel memory cannot hold them.
///
/// The filesystem lives in the kernel's linear memory, which has a fixed
/// ceiling (`kernelMaxPages` on the host). A plain `Vec::resize` past that
/// ceiling aborts the kernel and takes every process in the machine with it;
/// a full filesystem must instead fail the one call that filled it, as it does
/// on any other system.
fn grow_file_bytes(data: &mut Vec<u8>, new_len: usize, err: Errno) -> Result<(), Errno> {
    if new_len > data.len() {
        crate::file_bytes::reserve(data, new_len).map_err(|_| err)?;
    }
    data.resize(new_len, 0);
    Ok(())
}

/// Truncate an open rootfs regular file to `length`, zero-filling any growth.
/// Truncating to 0 needs no base bytes (a `LazyMember` truncated to 0 needs no
/// archive fetch either); a non-zero truncate copies the base file or lazy-
/// archive member into the overlay first. The caller enforces access mode and
/// RLIMIT_FSIZE.
pub fn truncate_handle<F>(handle: i64, length: i64, byte_source: F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let result = truncate_handle_mutation(handle, length, byte_source)?;
    publish_handle_change(handle);
    Ok(result)
}

fn truncate_handle_mutation<F>(handle: i64, length: i64, byte_source: F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    truncate_handle_inner(handle, length, byte_source)?;
    crate::kernel_file_mapping::notify_truncated(crate::ofd::FileType::Regular, handle, length as u64);
    Ok(())
}

fn truncate_handle_inner<F>(handle: i64, length: i64, byte_source: F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let idx = file_handle_to_inode(handle)?;
    reject_group_read_lease_write(idx)?;
    mounted::truncate(idx, length, byte_source)
}

enum VerifiedSource {
    Image(u64),
    Deferred(Vec<u8>),
    Archive(u32, Vec<u8>),
}

struct VerifiedFileRead {
    key: u64,
    size: u64,
    digest: [u8; 32],
    source: VerifiedSource,
    archive_source: bool,
}

impl RootfsState {
    fn read_cache(&mut self, plan: &VerifiedFileRead) -> &mut crate::verified_read_cache::VerifiedReadCache {
        if plan.archive_source { &mut self.archive_verified_reads } else { &mut self.verified_reads }
    }
}

fn positioned_reads_enabled() -> bool {
    mounted::has_positioned_namespace()
}

fn verified_file_read(index: u32) -> Result<Option<VerifiedFileRead>, Errno> {
    ROOTFS.with(|state| {
        let inode = state.get(index).ok_or(Errno::EBADF)?;
        let source = match &inode.kind {
            InodeKind::BaseRegular { blob_id, source: BaseSource::Image, .. } => {
                VerifiedSource::Image(*blob_id)
            }
            InodeKind::BaseRegular { source: BaseSource::Host, .. } => {
                VerifiedSource::Deferred(inode.deferred_uri.to_vec())
            }
            InodeKind::LazyMember { archive_id, source_path, .. } => {
                VerifiedSource::Archive(*archive_id, source_path.to_vec())
            }
            _ => return Ok(None),
        };
        Ok(Some(VerifiedFileRead {
            key: inode.ino,
            size: inode.stat().st_size,
            digest: inode.deferred_digest,
            source,
            archive_source: false,
        }))
    })
}

fn prepare_verified_source<F>(plan: &VerifiedFileRead, byte_source: &mut F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    if let VerifiedSource::Archive(archive, path) = &plan.source {
        read_streamed_archive_member(*archive, path, plan.size, 0, &mut [], byte_source, None)?;
    }
    Ok(())
}

fn read_verified_source<F>(
    plan: &VerifiedFileRead,
    offset: u64,
    target: &mut [u8],
    byte_source: &mut F,
) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let mut done = 0;
    while done < target.len() {
        let position = offset.checked_add(done as u64).ok_or(Errno::EOVERFLOW)?;
        let destination = &mut target[done..];
        let count = match &plan.source {
            VerifiedSource::Image(inode) => {
                read_image_bytes(*inode, position, destination, &mut *byte_source)?
            }
            VerifiedSource::Deferred(uri) => {
                fetch_at(&mut *byte_source, uri, plan.size, position, destination)?
            }
            VerifiedSource::Archive(archive, path) => {
                read_streamed_archive_member(*archive, path, plan.size, position, destination, byte_source, None)?
            }
        };
        if count == 0 || count > destination.len() {
            return Err(Errno::EIO);
        }
        done += count;
    }
    Ok(())
}

/// The address that `plan`'s bytes come from, if they are not in the image.
fn download_of(plan: &VerifiedFileRead) -> Option<Vec<u8>> {
    match &plan.source {
        VerifiedSource::Deferred(uri) => Some(uri.clone()),
        VerifiedSource::Archive(id, _) => ROOTFS.with(|state| {
            match state.archive_read_plan(*id).ok()?.source {
                VerifiedSource::Deferred(uri) => Some(uri),
                _ => None,
            }
        }),
        VerifiedSource::Image(_) => None,
    }
}

/// Somebody opened the file of `handle` anew. If its download failed before,
/// the next read tries again; reads of files opened earlier share that.
pub fn renew_download(handle: i64) {
    if !crate::resolved::any_failed() {
        return;
    }
    if let Some(uri) = file_handle_to_inode(handle).ok()
        .and_then(|index| verified_file_read(index).ok().flatten())
        .and_then(|plan| download_of(&plan))
    {
        crate::resolved::renew(&uri);
    }
}

/// [`renew_download`] for whoever reads the file `path` without an open file.
pub fn renew_download_at(path: &[u8]) -> Result<(), Errno> {
    if crate::resolved::any_failed() {
        let handle = open(path, O_RDONLY, 0, 0, 0)?;
        renew_download(handle);
        release_handle(handle);
    }
    Ok(())
}

fn invalidate_verified_read<F>(plan: &VerifiedFileRead, byte_source: &mut F)
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    ROOTFS.with(|state| state.read_cache(plan).invalidate(plan.key));
    let archive_id = match &plan.source {
        VerifiedSource::Archive(id, _) => Some(*id),
        _ if plan.archive_source => Some(plan.key as u32),
        _ => None,
    };
    if let Some(id) = archive_id {
        ROOTFS.with(|state| {
            state.archive_verified_reads.invalidate(id as u64);
            state.archive_readers.retain(|(cached, _)| *cached != id);
            state.archive_directories.retain(|(cached, _)| *cached != id);
        });
    }
    if let Some(uri) = download_of(plan) {
        ROOTFS.with(|state| state.invalidate_verified_uri(&uri));
        let _ = byte_source(ByteReq::DiscardDeferred { uri }, &mut []);
    }
}

fn reclaim_io_read_caches() {
    ROOTFS.with(|state| {
        state.verified_reads.clear();
        state.archive_verified_reads.clear();
    });
    crate::page_cache::clear();
}

fn allocate_verified_chunk(plan: &VerifiedFileRead, length: usize) -> Result<crate::io_buffer::IoBuffer<u8>, Errno> {
    let result = ROOTFS.with(|state| state.read_cache(plan).allocate_chunk(length));
    if matches!(result, Err(Errno::ENOMEM)) {
        reclaim_io_read_caches();
        return ROOTFS.with(|state| state.read_cache(plan).allocate_chunk(length));
    }
    result
}

/// Whether the last completed transfer of `uri` delivered the bytes an image
/// declared. The resolver hashed the bytes once, in background steps after
/// they arrived (`crate::resolved`), so this compares two digests and hashes
/// nothing. An undeclared digest accepts, as `sdef::digest_accepts` does.
fn arrival_matches(uri: &[u8], size: u64, declared: &[u8; crate::sdef::DIGEST_LEN]) -> bool {
    *declared == crate::sdef::DIGEST_NONE
        || crate::resolved::arrival(uri)
            .is_some_and(|arrival| arrival.length == size && arrival.digest == *declared)
}

/// Accept a downloaded file's or archive's bytes only if what arrived is what
/// the image declared. Without a completed transfer this reads one byte, which
/// starts the download or returns `EAGAIN` while it is in flight. The host
/// records the digest before it serves any byte, so bytes served without a
/// record were never hashed and are refused. Archive members are decoded from
/// an accepted archive, and image files are covered by the image's own block
/// checks, so neither is hashed here.
fn accept_arrival<F>(plan: &VerifiedFileRead, byte_source: &mut F) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let VerifiedSource::Deferred(uri) = &plan.source else {
        return Ok(());
    };
    if plan.digest == crate::sdef::DIGEST_NONE || plan.size == 0 {
        return Ok(());
    }
    if crate::resolved::arrival(uri).is_none() {
        read_verified_source(plan, 0, &mut [0; 1], byte_source)?;
    }
    if !arrival_matches(uri, plan.size, &plan.digest) {
        let reloaded = crate::resolved::reloaded(uri);
        invalidate_verified_read(plan, byte_source);
        if !reloaded {
            // See `refuse_arrival`: wait for the resolution that bypasses
            // host caches.
            read_verified_source(plan, 0, &mut [0; 1], byte_source)?;
        }
        return Err(Errno::EIO);
    }
    Ok(())
}

/// Refuse the bytes `uri` delivered: drop them everywhere they were kept and
/// tell the resolver, then return the error for the reader.
///
/// WHY: a host cache can still hold an earlier build of the resource under
/// the same URI (a deployment that serves unversioned URIs with a long cache
/// lifetime does this). A result that may have come from such a cache is
/// resolved again bypassing host caches (`crate::resolved::forget`), and the
/// reader waits for that resolution (`EAGAIN`) instead of failing. A refused
/// result that already bypassed them is the source's own answer: `EIO`.
fn refuse_arrival<F>(uri: Vec<u8>, size: u64, byte_source: &mut F) -> Errno
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let reloaded = crate::resolved::reloaded(&uri);
    ROOTFS.with(|state| state.invalidate_verified_uri(&uri));
    let _ = byte_source(ByteReq::DiscardDeferred { uri: uri.clone() }, &mut []);
    if reloaded {
        return Errno::EIO;
    }
    fetch_at(byte_source, &uri, size, 0, &mut [0; 1]).err().unwrap_or(Errno::EIO)
}

fn read_verified_file<F>(
    index: u32,
    offset: u64,
    target: &mut [u8],
    byte_source: &mut F,
) -> Result<Option<usize>, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let Some(plan) = verified_file_read(index)? else {
        return Ok(None);
    };
    read_verified_plan(&plan, offset, target, byte_source).map(Some)
}

fn read_verified_plan<F>(
    plan: &VerifiedFileRead,
    offset: u64,
    target: &mut [u8],
    byte_source: &mut F,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    if offset >= plan.size || target.is_empty() {
        return Ok(0);
    }
    let length = target.len().min(usize::try_from(plan.size - offset).unwrap_or(usize::MAX));
    prepare_verified_source(plan, byte_source)?;
    accept_arrival(plan, byte_source)?;
    let mut done = 0;
    while done < length {
        let position = offset + done as u64;
        if let Some(count) = ROOTFS.with(|state| {
            state.read_cache(plan).copy_at(plan.key, plan.digest, plan.size, position, &mut target[done..length])
        }) {
            if count == 0 {
                return Err(Errno::EIO);
            }
            done += count;
            continue;
        }
        let chunk = usize::try_from(position / crate::verified_read_cache::CHUNK_BYTES as u64)
            .map_err(|_| Errno::EIO)?;
        let start = chunk as u64 * crate::verified_read_cache::CHUNK_BYTES as u64;
        let count = (plan.size - start).min(crate::verified_read_cache::CHUNK_BYTES as u64) as usize;
        let mut bytes = match allocate_verified_chunk(plan, count) {
            Ok(bytes) => bytes,
            // No memory for a cached chunk: read the window directly.
            Err(Errno::ENOMEM) => {
                read_verified_source(plan, position, &mut target[done..length], byte_source)?;
                return Ok(length);
            }
            Err(error) => return Err(error),
        };
        if let Err(error) = read_verified_source(plan, start, &mut bytes, byte_source) {
            if error != Errno::EAGAIN {
                invalidate_verified_read(plan, byte_source);
            }
            return Err(error);
        }
        ROOTFS.with(|state| {
            state.read_cache(plan).install_chunk(plan.key, plan.digest, plan.size, chunk, bytes)
        })?;
    }
    Ok(done)
}

/// Read up to `buf.len()` bytes at `offset` from an open rootfs file. An
/// ordinary base file's bytes come from the image via `ByteReq::Image`; a
/// URL-backed deferred file's via `ByteReq::Deferred`; a lazy-archive
/// member's from [`ensure_archive_member`] (decoded and cached) or, when it does
/// not fit there, from [`read_streamed_archive_member`]; the store computes the EOF clamp and releases its lock *before*
/// the host callback so no host boundary call runs under the spinlock.
/// Returns the number of bytes read (0 at EOF).
pub fn read<F>(
    handle: i64,
    offset: i64,
    buf: &mut [u8],
    byte_source: F,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    read_file_bytes(handle, offset, buf, false, byte_source, None)
}

pub(crate) fn read_for_exec<F>(
    handle: i64,
    offset: i64,
    buf: &mut [u8],
    byte_source: F,
    identity: Option<&mut Option<VerifiedArchiveMember>>,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    // A program is read once, whole, and then runs from its compiled module.
    let _no_fill = crate::page_cache::suspend_fill();
    read_file_bytes(handle, offset, buf, false, byte_source, identity)
}

fn read_file_bytes<F>(
    handle: i64,
    offset: i64,
    buf: &mut [u8],
    stream_archives: bool,
    mut byte_source: F,
    identity: Option<&mut Option<VerifiedArchiveMember>>,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let idx = file_handle_to_inode(handle)?;
    if offset < 0 {
        return Err(Errno::EINVAL);
    }
    if (stream_archives || positioned_reads_enabled()) && declares_digest(idx) {
        if let Some(count) = read_verified_file(idx, offset as u64, buf, &mut byte_source)? {
            return Ok(count);
        }
    }
    if declares_digest(idx) {
        ensure_materialized(idx, &mut byte_source)?;
    }
    // An overlay (Regular) file is copied under the lock; a base file yields
    // its (blob_id, size), and a lazy member its (archive_id, source_path,
    // size), so the host/archive byte fetch runs after the lock is released.
    enum Plan {
        Done(usize),
        /// A standalone deferred file: the URI its image recorded, and its
        /// real size. No blob id, because the id was only ever a name the host
        /// had to translate back into this.
        Deferred(Vec<u8>, u64),
        Image(u64, u64),
        Lazy(u32, Vec<u8>, u64),
    }
    let plan = ROOTFS.with(|state| {
        let inode = state.get(idx).ok_or(Errno::EBADF)?;
        let number = inode.ino;
        match &inode.kind {
            InodeKind::Regular(data) => {
                Ok(Plan::Done(data.read(offset as u64, buf)))
            }
            InodeKind::VolumeRegular => state.mounted_filesystem()
                .read_positioned_file(number, offset as u64, buf).map(Plan::Done),
            InodeKind::BaseRegular {
                blob_id,
                size,
                source,
            } => match source {
                BaseSource::Image => Ok(Plan::Image(*blob_id, *size)),
                BaseSource::Host => Ok(Plan::Deferred(inode.deferred_uri.to_vec(), *size)),
            },
            InodeKind::Dir(_) | InodeKind::ImageDirectory { .. } => Err(Errno::EISDIR),
            InodeKind::Symlink(_) => Err(Errno::EINVAL),
            InodeKind::Special(_) => Err(Errno::EINVAL),
            InodeKind::LazyMember {
                archive_id,
                source_path,
                size,
            } => Ok(Plan::Lazy(*archive_id, source_path.to_vec(), *size)),
        }
    })?;
    match plan {
        Plan::Done(n) => Ok(n),
        Plan::Deferred(uri, size) => {
            let start = offset as u64;
            if start >= size {
                return Ok(0);
            }
            let n = core::cmp::min(buf.len() as u64, size - start) as usize;
            fetch_at(&mut byte_source, &uri, size, start, &mut buf[..n])
        }
        Plan::Image(ino, size) => {
            let start = offset as u64;
            if start >= size {
                return Ok(0);
            }
            let n = core::cmp::min(buf.len() as u64, size - start) as usize;
            read_image_bytes(ino, start, &mut buf[..n], &mut byte_source)
        }
        Plan::Lazy(archive_id, source_path, size) => {
            let start = offset as u64;
            if start >= size {
                return Ok(0);
            }
            let member = if stream_archives || positioned_reads_enabled() {
                ROOTFS.with(|state| state.decoded_member(archive_id, &source_path))
            } else {
                ensure_archive_member(archive_id, &source_path, size, &mut byte_source)?
            };
            let Some(member) = member else {
                let length = (buf.len() as u64).min(size - start) as usize;
                return read_streamed_archive_member(
                    archive_id, &source_path, size, start, &mut buf[..length], &mut byte_source, identity,
                );
            };
            let bytes = &member.bytes;
            // Defensive: clamp to the member's actual decoded length too, in
            // case it ever disagrees with the manifest-declared `size`.
            let avail = core::cmp::min(size, bytes.len() as u64);
            if start >= avail {
                return Ok(0);
            }
            let start_us = start as usize;
            let n = core::cmp::min(buf.len() as u64, avail - start) as usize;
            buf[..n].copy_from_slice(&bytes[start_us..start_us + n]);
            if let Some(identity) = identity {
                *identity = member.identity;
            }
            Ok(n)
        }
    }
}

/// Make `[offset, offset + len)` of an open rootfs file readable without
/// waiting: fetch a URL-backed file's window, decode a lazy-archive member, or
/// materialize a file whose image declared a digest. An `EAGAIN` from the byte
/// source (the bytes are still in flight) is returned as-is, so the caller's
/// syscall parks and retries through the ordinary blocking path.
///
/// WHY: `mmap` of a file populates the mapping only after the kernel has
/// committed the interval, from a context that cannot park. Fetching first,
/// while the syscall can still be retried, is what keeps a mapping of a lazy
/// file from being populated with zeros where the bytes had not arrived yet.
/// An image file or an overlay copy is already readable and costs nothing
/// here.
pub fn prefetch_range<F>(
    handle: i64,
    offset: i64,
    len: usize,
    mut byte_source: F,
) -> Result<(), Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let idx = file_handle_to_inode(handle)?;
    if offset < 0 {
        return Err(Errno::EINVAL);
    }
    if declares_digest(idx) {
        if positioned_reads_enabled() {
            if let Some(plan) = verified_file_read(idx)? {
                if offset as u64 >= plan.size || len == 0 { return Ok(()); }
                // Read one byte of the window, which waits for any download
                // and accepts it, so populating the mapping later cannot park.
                read_verified_plan(&plan, offset as u64, &mut [0; 1], &mut byte_source)?;
                return Ok(());
            }
        }
        return ensure_materialized(idx, &mut byte_source);
    }
    enum Plan {
        Ready,
        Deferred(Vec<u8>, u64),
        Lazy(u32, Vec<u8>, u64),
    }
    let plan = ROOTFS.with(|state| {
        let inode = state.get(idx).ok_or(Errno::EBADF)?;
        Ok::<Plan, Errno>(match &inode.kind {
            InodeKind::BaseRegular {
                size,
                source: BaseSource::Host,
                ..
            } => Plan::Deferred(inode.deferred_uri.to_vec(), *size),
            InodeKind::LazyMember {
                archive_id,
                source_path,
                size,
            } => Plan::Lazy(*archive_id, source_path.to_vec(), *size),
            _ => Plan::Ready,
        })
    })?;
    match plan {
        Plan::Ready => Ok(()),
        Plan::Lazy(archive_id, source_path, size) => {
            if positioned_reads_enabled() {
                return read_streamed_archive_member(archive_id, &source_path, size, 0, &mut [], &mut byte_source, None).map(|_| ());
            }
            ensure_archive_member(archive_id, &source_path, size, &mut byte_source).map(|_| ())
        }
        Plan::Deferred(uri, size) => {
            let start = offset as u64;
            let end = start.saturating_add(len as u64).min(size);
            let mut scratch = alloc::vec![0u8; 64 * 1024];
            let mut at = start;
            while at < end {
                let want = core::cmp::min(scratch.len() as u64, end - at) as usize;
                let got = fetch_at(&mut byte_source, &uri, size, at, &mut scratch[..want])?;
                if got == 0 {
                    return Err(Errno::EIO);
                }
                at += got as u64;
            }
            Ok(())
        }
    }
}

/// Whether the image declared a digest for `idx`'s bytes.
///
/// Deliberately ONLY that. It began life also asking whether the bytes were
/// still unmaterialized, which reads like a second necessary half and is not
/// one: [`ensure_materialized`] already answers "this is an overlay file, there
/// is nothing to fetch" and returns without re-fetching or re-hashing. Asking
/// it here too was a second author for one judgement, and deleting the second
/// half changes no observable behaviour, because the function it was
/// second-guessing has already made the same call.
fn declares_digest(idx: u32) -> bool {
    ROOTFS.with(|state| match state.get(idx) {
        Some(inode) => inode.deferred_digest != crate::sdef::DIGEST_NONE,
        None => false,
    })
}

/// Current size of an open rootfs file (for `SEEK_END`).
pub fn size(handle: i64) -> Result<i64, Errno> {
    let idx = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| state.mounted_filesystem().size(idx))
}

/// POSIX `SYMLOOP_MAX`: the maximum number of symlink hops the host-facing read
/// resolver follows before yielding `ELOOP`.
const SYMLOOP_MAX: usize = 40;

/// Resolve a host-facing overlay read path, following a symlinked final
/// component within the overlay up to [`SYMLOOP_MAX`] hops — exactly like a
/// normal `open()` *without* `O_NOFOLLOW`. Returns the canonical absolute path
/// of the first non-symlink target.
///
/// Guest opens do NOT use this. The namespace resolver already follows symlinks
/// before calling [`open`], so [`open`] intentionally refuses a symlinked final
/// component with `ELOOP` (`O_NOFOLLOW` semantics — see [`open`]). But
/// host-initiated reads ([`read_file_at`] → `kernel_rootfs_read_file`, used to
/// materialize exec targets such as `/bin/sh` → `/bin/dash`) pass a RAW path
/// with no pre-resolution, so they would hit that spurious `ELOOP`. This helper
/// closes that host-side gap while leaving the guest `O_NOFOLLOW` path intact.
///
/// A relative link target resolves against the symlink's parent directory; an
/// absolute target restarts at the mount root; `.`/`..` components collapse.
pub fn resolve_read_symlinks(path: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut comps: Vec<Vec<u8>> = split_components(path).iter().map(|c| c.to_vec()).collect();
    for _ in 0..SYMLOOP_MAX {
        let refs: Vec<&[u8]> = comps.iter().map(|component| component.as_slice()).collect();
        let link_target = ROOTFS.with(|state| state.mounted_filesystem().symlink_target(&refs))?;
        let Some(target) = link_target else {
            // First non-symlink target: rebuild its canonical absolute path.
            let mut out = Vec::new();
            for c in &comps {
                out.push(b'/');
                out.extend_from_slice(c);
            }
            if out.is_empty() {
                out.push(b'/');
            }
            return Ok(out);
        };
        // Rewrite the working path to the link target: an absolute target
        // restarts at the mount root, a relative one resolves against the
        // symlink's parent dir; `.` is dropped and `..` pops a component.
        let mut next: Vec<Vec<u8>> = if target.first() == Some(&b'/') {
            Vec::new()
        } else {
            comps[..comps.len().saturating_sub(1)].to_vec()
        };
        for part in target.split(|&b| b == b'/') {
            match part {
                b"" | b"." => {}
                b".." => {
                    next.pop();
                }
                _ => next.push(part.to_vec()),
            }
        }
        comps = next;
    }
    Err(Errno::ELOOP)
}

/// Read up to `buf.len()` bytes at `offset` from the rootfs file named by
/// `path` (open `O_RDONLY` + [`read`] + [`release_handle`]).
///
/// Host-facing convenience: the kernel owns `/`, so when the host needs a file's
/// current bytes (for example to read a config file a guest may have changed)
/// it reads them through the overlay with this. Copy-on-written bytes come
/// straight from the overlay; an unmodified base file's bytes come from
/// `byte_source` exactly as a guest read would fetch them.
///
/// A symlinked path is followed within the overlay ([`resolve_read_symlinks`],
/// bounded by [`SYMLOOP_MAX`]) so a host-initiated read of `/bin/sh` →
/// `/bin/dash` serves dash's bytes instead of failing `ELOOP` — the guest open
/// path pre-resolves symlinks, but this host-facing raw-path reader must not.
pub fn read_file_at<F>(
    path: &[u8],
    offset: i64,
    buf: &mut [u8],
    byte_source: F,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    let resolved = resolve_read_symlinks(path)?;
    let handle = open(&resolved, O_RDONLY, 0, 0, 0)?;
    // Inspection can walk an entire image, including many lazy archives.
    // Keep archive reads bounded even when the inspected image has no journal.
    let result = read_file_bytes(handle, offset, buf, true, byte_source, None);
    release_handle(handle);
    result
}

/// Write `buf` at `offset` to the rootfs file named by `path`, creating it if
/// absent. When `truncate` is set the file is first emptied and its mode set to
/// `mode` ("replace this whole file", as `machine_request` does);
/// otherwise an existing file's mode is preserved and the bytes land at
/// `offset` (chunked continuation). An unmodified base file is copied into the
/// overlay first (via `byte_source`) so a partial write keeps the untouched bytes.
///
/// Host-facing convenience so host-side `/` writes land in the authoritative
/// overlay and are visible to live guests.
///
/// A symlinked path is followed ([`resolve_read_symlinks`], bounded by
/// [`SYMLOOP_MAX`]) for the same reason [`read_file_at`] follows one, and the
/// omission here was a real defect: `open` refuses a symlinked final component
/// with `ELOOP` because the GUEST's namespace resolver pre-resolves, and a
/// host-facing raw-path writer does not. So writing `/bin/bash` when it is a
/// symlink failed `ELOOP` while READING it succeeded.
///
/// It surfaced building the shell package, where the composer materialises
/// bash over a path the rootfs carries as a symlink. Following the link means
/// the bytes land in the file the name refers to, which is what every other
/// writer of a symlinked path does.
pub fn write_file_at<F>(
    path: &[u8],
    offset: i64,
    buf: &[u8],
    mode: u32,
    truncate: bool,
    byte_source: F,
) -> Result<usize, Errno>
where
    F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
{
    // Resolved BEFORE the open, and the mode is applied to the resolved path
    // too: a truncating replace of `/bin/bash` must set the mode of the file
    // the link names, not of the link.
    //
    // A path that does not RESOLVE is one this call may be about to create, so
    // the raw path stands in. That keeps creation working without weakening
    // anything: `open` below reports the real error for a missing parent, and
    // an `ENOENT` here cannot hide a symlink, because resolving a symlink is
    // the only way this returns a different path at all.
    let resolved = match resolve_read_symlinks(path) {
        Ok(resolved) => resolved,
        Err(Errno::ENOENT) => path.to_vec(),
        Err(e) => return Err(e),
    };
    let flags = O_WRONLY | O_CREAT | if truncate { O_TRUNC } else { 0 };
    let handle = open(&resolved, flags, mode & 0o7777, 0, 0)?;
    let result = write(handle, offset, buf, byte_source);
    release_handle(handle);
    // open(O_CREAT) preserves an existing file's mode, so a truncating replace
    // sets it explicitly — create and replace then behave alike.
    if truncate {
        chmod(&resolved, mode & 0o7777)?;
    }
    if result.is_ok() { crate::fs_changes::publish(1, &resolved); }
    result
}

/// Give the directory at `path` an owner and a mode, making it and the
/// directories above it if they are missing. Those above belong to root.
pub fn prepare_directory(path: &[u8], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    let resolved = match resolve_read_symlinks(path) {
        Ok(resolved) => resolved,
        Err(Errno::ENOENT) => path.to_vec(),
        Err(error) => return Err(error),
    };
    match lstat(&resolved) {
        Ok(stat) if stat.st_mode & S_IFMT != S_IFDIR => return Err(Errno::ENOTDIR),
        Ok(_) => {}
        Err(Errno::ENOENT) => {
            mkdir_parents_checked(&resolved, 0o755, 0, 0)?;
            mkdir(&resolved, mode & 0o7777, uid, gid)?;
        }
        Err(error) => return Err(error),
    }
    chown(&resolved, uid, gid, false)?;
    chmod(&resolved, mode & 0o7777)
}

/// fstat an open rootfs file handle.
pub fn fstat(handle: i64) -> Result<WasmStat, Errno> {
    let idx = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| state.mounted_filesystem().fstat(idx))
}

/// Add an owning reference (fork/dup inheriting a rootfs fd). Returns whether the
/// handle was recognized.
pub fn add_ref_handle(handle: i64) -> bool {
    let Ok(idx) = file_handle_to_inode(handle) else {
        return false;
    };
    ROOTFS.with(|state| {
        if let Some(inode) = state.get_mut(idx) {
            inode.open_count += 1;
            true
        } else {
            false
        }
    })
}

/// Drop one owning reference (close/exec-cloexec). Frees the inode if it was the
/// last reference and the file had already been unlinked (POSIX unlink-while-
/// open). Returns `true` when this drop released the final open reference.
pub fn release_handle(handle: i64) -> bool {
    release_handle_checked(handle).0
}

/// Regular close reports reclamation errors after dropping the descriptor
/// and its locks. Process exit and mapping teardown can observe them at sync.
pub(crate) fn release_handle_checked(handle: i64) -> (bool, Result<(), Errno>) {
    let Ok(idx) = file_handle_to_inode(handle) else {
        return (false, Ok(()));
    };
    ROOTFS.with(|state| {
        let Some(inode) = state.get_mut(idx) else {
            return (false, Ok(()));
        };
        inode.open_count = inode.open_count.saturating_sub(1);
        let was_last = inode.open_count == 0;
        if let InodeKind::Regular(data) = &mut inode.kind && was_last {
            data.trim();
        }
        (was_last, state.release_unreferenced_inode(idx))
    })
}

/// Take a shared-mapping reference on the file behind `handle`.
///
/// POSIX: `mmap` adds a reference to the file that a later `close` of the
/// descriptor does not remove, so the inode must outlive every descriptor and
/// every name while a mapping of it exists.
pub(crate) fn acquire_group_read_lease(handle: i64) -> Result<(), Errno> {
    let index = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| {
        let inode = state.get_mut(index).ok_or(Errno::EBADF)?;
        // The lease freezes this exact inode, including journal-backed files:
        // write, truncate and writable shared admission all reject it until
        // the final lease retires. Existing mappings cannot be frozen this
        // way, so refuse admission rather than detach their live bytes.
        // This does not enable writable persistent shared mappings.
        if !matches!(inode.kind, InodeKind::BaseRegular { .. } | InodeKind::Regular(_) | InodeKind::LazyMember { .. } | InodeKind::VolumeRegular)
            || inode.group_read_leases == 0 && inode.map_pins != 1 {
            return Err(Errno::EOPNOTSUPP);
        }
        inode.group_read_leases = inode.group_read_leases.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        Ok(())
    })
}
pub(crate) fn release_group_read_lease(handle: i64) {
    let index = file_handle_to_inode(handle).expect("rootfs read lease handle");
    ROOTFS.with(|state| {
        let inode = state.get_mut(index).expect("pinned rootfs read lease inode");
        inode.group_read_leases = inode.group_read_leases.checked_sub(1).expect("rootfs read lease balance");
    });
}
pub(crate) fn has_group_read_lease(handle: i64) -> bool {
    file_handle_to_inode(handle).ok().is_some_and(|index|
        ROOTFS.with(|state| state.get(index).is_some_and(|inode| inode.group_read_leases != 0)))
}
fn reject_group_read_lease_write(index: u32) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        if state.get(index).ok_or(Errno::EBADF)?.group_read_leases != 0 { Err(Errno::EOPNOTSUPP) } else { Ok(()) }
    })
}
pub fn pin_mapping(handle: i64) -> Result<(), Errno> {
    let idx = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| {
        let inode = state.get_mut(idx).ok_or(Errno::EBADF)?;
        if inode.is_dir() {
            return Err(Errno::EBADF);
        }
        inode.map_pins = inode.map_pins.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        Ok(())
    })
}

/// Drop a reference [`pin_mapping`] took, freeing an inode that has no name,
/// descriptor or other mapping left. False when `handle` names no inode
/// holding a pin: the caller's bookkeeping is broken and nothing changes.
pub fn unpin_mapping(handle: i64) -> bool {
    let Ok(idx) = file_handle_to_inode(handle) else {
        return false;
    };
    ROOTFS.with(|state| {
        let Some(inode) = state.get_mut(idx) else { return false };
        if inode.map_pins == 0 {
            return false;
        }
        inode.map_pins -= 1;
        let _ = state.release_unreferenced_inode(idx);
        true
    })
}

/// A counter that changes on every write, truncation or `O_TRUNC` open of the
/// file behind `handle`. The shared-mapping layer compares it to learn that
/// descriptor I/O changed a mapped file.
pub fn content_generation(handle: i64) -> Result<u64, Errno> {
    let idx = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| Ok(state.get(idx).ok_or(Errno::EBADF)?.content_gen))
}

pub(crate) fn exec_content_id(handle: i64) -> Option<core::num::NonZeroU64> {
    let index = file_handle_to_inode(handle).ok()?;
    ROOTFS.with(|state| {
        let inode = state.inodes.get_mut(index as usize)?.as_mut()?;
        if let Some(kifs) = &mut state.kifs {
            return kifs.exec_content_id(inode);
        }
        // A verified lazy file keeps its version when it becomes resident. A
        // length-only deferred read cannot attest stable bytes. A file in a
        // lazy archive is as stable as the archive, whose digest is checked
        // before anything is read from it.
        let stable = match &inode.kind {
            InodeKind::Regular(_) | InodeKind::VolumeRegular
            | InodeKind::BaseRegular { source: BaseSource::Image, .. } => true,
            InodeKind::LazyMember { archive_id, .. } => state.archives.get(archive_id)
                .is_some_and(|archive| archive.digest != crate::sdef::DIGEST_NONE),
            _ => inode.has_verified_deferred_bytes(),
        };
        if !stable {
            return None;
        }
        if inode.exec_content_id.is_none() {
            inode.exec_content_id = crate::exec_target::allocate_exec_content_id();
        }
        inode.exec_content_id
    })
}

/// Whether a rootfs handle still names a live backing (trust-boundary check).
pub fn handle_is_live(handle: i64) -> bool {
    if let Ok(idx) = file_handle_to_inode(handle) {
        return ROOTFS.with(|state| state.get(idx).is_some());
    }
    if let Ok(idx) = dir_handle_to_iter(handle) {
        return ROOTFS.with(|state| {
            state
                .dir_iters
                .get(idx as usize)
                .map(|slot| slot.is_some())
                .unwrap_or(false)
        });
    }
    false
}

/// A directory OFD holds one inode pin per owning process. Iteration uses
/// the OFD's own shared cookie, independently of the legacy opendir stream.
pub(crate) fn open_directory_handle(path: &crate::ofd::OfdPath) -> Result<i64, Errno> {
    mounted::open_directory_handle(path)
}

pub(crate) fn directory_handle_path(handle: i64) -> Result<crate::ofd::OfdPath, Errno> {
    let index = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| state.mounted_filesystem().directory_handle_path(index))
}

/// `getdents64` of an open directory. `resume` belongs to its open description.
pub(crate) fn getdents_for_handle(
    handle: i64,
    buf: &mut [u8],
    offset: i64,
    mount_entries: &[(&[u8], u8, u64)],
    resume: &mut crate::ofd::DirectoryResume,
) -> Result<(usize, i64, bool), Errno> {
    let index = file_handle_to_inode(handle)?;
    ROOTFS.with(|state| state.mounted_filesystem().getdents_for_handle(index, buf, offset, mount_entries, resume))
}

pub(crate) fn owns_inode_description(handle: i64, directory: bool) -> bool {
    let Ok(index) = file_handle_to_inode(handle) else { return false };
    ROOTFS.with(|state| state.get(index).is_some_and(|inode| inode.open_count != 0 && inode.is_dir() == directory))
}

/// Pin the directory inode until its last open description reference is dropped.
pub(crate) fn retain_directory(path: &[u8]) -> Result<(i64, WasmStat), Errno> {
    let index = walk_to_inode(path)?;
    ROOTFS.with(|state| {
        let inode = state.get_mut(index).ok_or(Errno::ENOENT)?;
        if !inode.is_dir() {
            return Err(Errno::ENOTDIR);
        }
        inode.open_count = inode.open_count.checked_add(1).ok_or(Errno::EOVERFLOW)?;
        Ok((inode_to_file_handle(index), inode.stat()))
    })
}

// Directory descriptions retain the dev/inode observed when opened. Validate
// that identity even if the pathname was renamed and replaced before binding.
pub(crate) fn watch_directory(
    path: &[u8],
    handle: i64,
    id: crate::lock::FileId,
) -> Result<crate::vfs_events::WatchedDirectory, Errno> {
    use crate::vfs_events::WatchedDirectory;
    if is_rootfs_file_handle(handle) {
        let stat = fstat(handle)?;
        return (stat.st_mode & S_IFMT == S_IFDIR && crate::vfs_events::identity(stat) == id)
            .then_some(WatchedDirectory::Positioned)
            .ok_or(Errno::ENOENT);
    }
    let at_path = walk_to_inode(path).ok();
    ROOTFS.with(|state| {
        let matches = |inode: &Inode| inode.is_dir() && crate::vfs_events::identity(inode.stat()) == id;
        let index = match at_path.filter(|&i| state.get(i).is_some_and(matches)) {
            Some(index) => index,
            None => state.inodes.iter().position(|slot| slot.as_ref().is_some_and(matches))
                .ok_or(Errno::ENOENT)? as u32,
        };
        // An event names the file it is about.
        state.read_directory(index)?;
        Ok(WatchedDirectory::Resident(index))
    })
}

fn publish_handle_change(handle: i64) {
    if !crate::vfs_events::active() { return; }
    let Ok(index) = file_handle_to_inode(handle) else { return; };
    ROOTFS.with(|state| {
        let Some(inode) = state.get(index) else { return; };
        let target = rootfs_file_id(inode.ino);
        let mut mount = state.mounted_filesystem();
        crate::vfs_events::changed(target, |dir_id, directory, names, emit| {
            mount.watched_aliases(index, dir_id, directory, names, emit);
        });
    });
}

fn rootfs_file_id(ino: u64) -> crate::lock::FileId {
    crate::lock::FileId::Host { dev: ROOTFS_DEV, ino }
}

/// Open a directory stream over a rootfs directory, returning an encoded handle.
pub fn opendir(path: &[u8]) -> Result<i64, Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| {
        let idx = mounted::pin_directory(state, &comps)?;
        let iter = DirIter {
            directory: idx,
            last_name: None,
            exhausted: false,
        };
        let slot_idx = if let Some(i) = state.free_dir_iters.pop() {
            state.dir_iters[i as usize] = Some(iter);
            i
        } else {
            let i = state.dir_iters.len() as u32;
            state.dir_iters.push(Some(iter));
            i
        };
        Ok(iter_to_dir_handle(slot_idx))
    })
}

/// Read the next entry from a rootfs directory stream. Mirrors `host_readdir`.
pub fn readdir(handle: i64, name_buf: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno> {
    let iter_idx = dir_handle_to_iter(handle)?;
    ROOTFS.with(|state| mounted::read_directory_entry(state, iter_idx, name_buf))
}

/// getdents64 for a rootfs directory. `extra` entries `(name, d_type, ino)` are
/// emitted before the tree's own children (deduplicated by name) so the caller
/// can inject synthetic mount points into the root listing. The directory is
/// traversed without copying all its names for each buffer-sized page.
pub fn getdents64(
    path: &[u8],
    buf: &mut [u8],
    offset: i64,
    extra: &[(&[u8], u8, u64)],
) -> Result<(usize, i64, bool), Errno> {
    let comps = split_components(path);
    ROOTFS.with(|state| state.mounted_filesystem().getdents(&comps, buf, offset, extra))
}

/// Close a rootfs directory stream.
pub fn closedir(handle: i64) -> Result<(), Errno> {
    let iter_idx = dir_handle_to_iter(handle)?;
    ROOTFS.with(|state| {
        let slot = state
            .dir_iters
            .get_mut(iter_idx as usize)
            .ok_or(Errno::EBADF)?;
        let iter = slot.take().ok_or(Errno::EBADF)?;
        state.free_dir_iters.push(iter_idx);
        let directory = state.get_mut(iter.directory).ok_or(Errno::EBADF)?;
        directory.open_count = directory.open_count.saturating_sub(1);
        state.release_unreferenced_inode(iter.directory)
    })
}

/// mkdir a rootfs directory.
pub fn mkdir(path: &[u8], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    let path_entry = crate::vfs_events::Entry::capture(path, lstat);
    let result = mkdir_mutation(path, mode, uid, gid)?;
    if let Some(entry) = path_entry { entry.committed(false); }
    Ok(result)
}

fn mkdir_mutation(path: &[u8], mode: u32, uid: u32, gid: u32) -> Result<(), Errno> {
    let comps = split_components(path);
    if comps.is_empty() {
        return Err(Errno::EEXIST); // the root already exists
    }
    mounted::mkdir(&comps, mode, uid, gid)
}

/// Remove an empty rootfs directory.
pub fn rmdir(path: &[u8]) -> Result<(), Errno> {
    let path_entry = crate::vfs_events::Entry::capture(path, lstat);
    let result = rmdir_mutation(path)?;
    if let Some(entry) = path_entry { entry.committed_as(None, false); }
    Ok(result)
}

fn rmdir_mutation(path: &[u8]) -> Result<(), Errno> {
    let comps = split_components(path);
    if comps.is_empty() {
        return Err(Errno::EBUSY); // cannot remove the root
    }
    mounted::rmdir(&comps)
}

/// Unlink a rootfs non-directory name.
pub fn unlink(path: &[u8]) -> Result<(), Errno> {
    let path_entry = crate::vfs_events::Entry::capture(path, lstat);
    let result = unlink_mutation(path)?;
    if let Some(entry) = path_entry { entry.committed_as(None, false); }
    crate::fs_changes::publish(2, path);
    Ok(result)
}

fn unlink_mutation(path: &[u8]) -> Result<(), Errno> {
    let comps = split_components(path);
    if comps.is_empty() {
        return Err(Errno::EISDIR);
    }
    mounted::unlink(&comps)
}

/// Rename `old` to `new` within the rootfs. Both paths must be rootfs paths (the
/// syscall layer maps a rootfs/tmpfs or cross-authority rename to EXDEV before
/// reaching here). POSIX replace semantics: an existing destination of a
/// compatible type is atomically replaced; type mismatches yield ENOTDIR/EISDIR
/// and a non-empty destination directory yields ENOTEMPTY.
pub fn rename(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    let old_entry = crate::vfs_events::Entry::capture(old, lstat);
    let new_entry = crate::vfs_events::Entry::capture(new, lstat);
    let old_comps = split_components(old);
    let new_comps = split_components(new);
    if old_comps.is_empty() || new_comps.is_empty() {
        return Err(Errno::EBUSY); // cannot rename the root
    }
    if let Some(ino) = mounted::rename(old, new, &old_comps, &new_comps)? {
        if let Some(entry) = old_entry { entry.committed_as(None, false); }
        if let Some(entry) = new_entry { entry.committed_as(Some(rootfs_file_id(ino)), false); }
    }
    crate::fs_changes::publish(2, old);
    crate::fs_changes::publish(1, new);
    mark_var_log_names(new);
    Ok(())
}

/// Create a hard link `new` to the existing file `old` within the rootfs. Hard
/// links to directories are EPERM; an existing destination is EEXIST. `old` is
/// not dereferenced (the kernel already applied the syscall's follow policy).
pub fn link(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    let new_entry = crate::vfs_events::Entry::capture(new, lstat);
    let result = link_mutation(old, new)?;
    if let Some(entry) = new_entry { entry.committed(false); }
    Ok(result)
}

fn link_mutation(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    link_unmarked(old, new)?;
    mark_var_log_names(new);
    Ok(())
}

fn link_unmarked(old: &[u8], new: &[u8]) -> Result<(), Errno> {
    let old_comps = split_components(old);
    let new_comps = split_components(new);
    if new_comps.is_empty() {
        return Err(Errno::EEXIST); // cannot link over the root
    }
    mounted::link(&old_comps, &new_comps)
}

fn change_owner(
    metadata: &mut InodeMetadata,
    uid: u32,
    gid: u32,
    clear_setid: bool,
) {
    if uid != u32::MAX {
        metadata.uid = uid;
    }
    if gid != u32::MAX {
        metadata.gid = gid;
    }
    if clear_setid {
        metadata.mode &= !0o4000;
        if metadata.mode & 0o0010 != 0 {
            metadata.mode &= !0o2000;
        }
    }
    metadata.touch_changed();
}

enum MetadataTarget<'a> {
    Path(&'a [u8]),
    Handle(i64),
}

fn update_metadata(
    target: MetadataTarget<'_>,
    update: impl FnOnce(&mut InodeMetadata) -> Result<(), Errno>,
) -> Result<(), Errno> {
    mounted::update_metadata(target, update)
}

fn set_mode(target: MetadataTarget<'_>, mode: u32) -> Result<(), Errno> {
    update_metadata(target, |fields| {
        fields.mode = mode & 0o7777;
        fields.touch_changed();
        Ok(())
    })
}

fn set_owner(target: MetadataTarget<'_>, uid: u32, gid: u32, clear_setid: bool) -> Result<(), Errno> {
    update_metadata(target, |fields| {
        change_owner(fields, uid, gid, clear_setid);
        Ok(())
    })
}

pub fn chmod(path: &[u8], mode: u32) -> Result<(), Errno> {
    let entry = crate::vfs_events::Entry::capture(path, lstat);
    set_mode(MetadataTarget::Path(path), mode)?;
    if let Some(entry) = entry { entry.committed(true); }
    Ok(())
}

pub fn chown(path: &[u8], uid: u32, gid: u32, clear_setid: bool) -> Result<(), Errno> {
    let entry = crate::vfs_events::Entry::capture(path, lstat);
    set_owner(MetadataTarget::Path(path), uid, gid, clear_setid)?;
    if let Some(entry) = entry { entry.committed(true); }
    Ok(())
}

pub fn fchmod(handle: i64, mode: u32) -> Result<(), Errno> {
    set_mode(MetadataTarget::Handle(handle), mode)?;
    publish_handle_change(handle);
    Ok(())
}

pub fn fchown(handle: i64, uid: u32, gid: u32, clear_setid: bool) -> Result<(), Errno> {
    set_owner(MetadataTarget::Handle(handle), uid, gid, clear_setid)?;
    publish_handle_change(handle);
    Ok(())
}

type FileTime = (i64, u32);

fn set_times(target: MetadataTarget<'_>, accessed: FileTime, modified: FileTime, changed: FileTime) -> Result<(), Errno> {
    update_metadata(target, |fields| {
        if [accessed, modified, changed].iter().any(|&(_, nanos)| nanos >= 1_000_000_000) {
            return Err(Errno::EINVAL);
        }
        (fields.atime_sec, fields.atime_nsec) = accessed;
        (fields.mtime_sec, fields.mtime_nsec) = modified;
        (fields.ctime_sec, fields.ctime_nsec) = changed;
        Ok(())
    })
}

/// Set already-resolved timestamps (the caller applies UTIME_NOW/UTIME_OMIT).
pub fn utimensat(path: &[u8], atime_sec: i64, atime_nsec: u32, mtime_sec: i64, mtime_nsec: u32, ctime_sec: i64, ctime_nsec: u32) -> Result<(), Errno> {
    let entry = crate::vfs_events::Entry::capture(path, lstat);
    set_times(MetadataTarget::Path(path), (atime_sec, atime_nsec), (mtime_sec, mtime_nsec), (ctime_sec, ctime_nsec))?;
    if let Some(entry) = entry { entry.committed(true); }
    Ok(())
}

pub(crate) fn futimens(handle: i64, accessed: FileTime, modified: FileTime, changed: FileTime) -> Result<(), Errno> {
    set_times(MetadataTarget::Handle(handle), accessed, modified, changed)?;
    publish_handle_change(handle);
    Ok(())
}

/// Create a symbolic link at a rootfs path pointing at `target`.
pub fn symlink(target: &[u8], linkpath: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
    let linkpath_entry = crate::vfs_events::Entry::capture(linkpath, lstat);
    let result = symlink_mutation(target, linkpath, uid, gid)?;
    if let Some(entry) = linkpath_entry { entry.committed(false); }
    Ok(result)
}

fn symlink_mutation(target: &[u8], linkpath: &[u8], uid: u32, gid: u32) -> Result<(), Errno> {
    let comps = split_components(linkpath);
    if comps.is_empty() {
        return Err(Errno::EEXIST);
    }
    if target.is_empty() {
        return Err(Errno::ENOENT);
    }
    mounted::symlink(target, &comps, uid, gid)
}

/// Create a metadata-only special node (AF_UNIX socket or FIFO) at a rootfs
/// path. `type_bits` selects S_IFSOCK or S_IFIFO. EEXIST if the name is taken.
/// The communication endpoint (registry entry / fifo pipe) is owned elsewhere,
/// keyed by path; this only creates the filesystem node. Mirrors tmpfs.
pub fn mknod_special(
    path: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    type_bits: u32,
) -> Result<(), Errno> {
    if type_bits != S_IFIFO && type_bits != S_IFSOCK {
        return Err(Errno::EINVAL);
    }
    let comps = split_components(path);
    if comps.is_empty() {
        return Err(Errno::EEXIST);
    }
    let entry = crate::vfs_events::Entry::capture(path, lstat);
    mounted::mknod_special(&comps, mode, uid, gid, type_bits)?;
    if let Some(entry) = entry { entry.committed(false); }
    Ok(())
}

pub fn statfs(path: &[u8]) -> Result<WasmStatfs, Errno> {
    if !owns_path(path) {
        return Err(Errno::ENOENT);
    }
    mounted::statfs()
}

// ---------------------------------------------------------------------------
// Tree export (RXPT): serialize the overlay-owned `/` tree's METADATA. This is
// a metadata-only view of the authoritative overlay state; its caller is the
// host test suite (`host/test/rootfs-image-load.test.ts`, through
// `kernel_rootfs_export_tree`). The image a builder or the host's
// `handleExportRootfsImage` saves comes from `export_volume`.
//
// Wire format (little-endian) — a reader must mirror it:
//   header: magic u32 = "RXPT" | version u32 = 1 | entry_count u32
//   entry:  kind u8 | mode u32 (0o7777 perm bits) | uid u32 | gid u32
//           mtime_sec u64 | mtime_nsec u32 | size u64
//           path_len u32 | path[path_len]   (absolute, "/" first)
//           target_len u32 | target[target_len]   (symlink target; else empty)
// Entries are emitted pre-order (parent before child) in the directory's
// BTreeMap order, so the layout is deterministic across chunked reads.
//
// File *bytes* are intentionally absent: a reader that needs copy-on-written
// bytes reads them through `kernel_rootfs_read_file`, and base-file/lazy bytes
// stay where the base image keeps them (so a not-yet-materialized lazy file is
// never force-fetched just to describe the tree).
// ---------------------------------------------------------------------------

pub const EXPORT_MAGIC: u32 = 0x5450_5852; // "RXPT" little-endian
pub const EXPORT_VERSION: u32 = 1;
/// A directory node.
pub const EXPORT_KIND_DIR: u8 = 1;
/// A base regular file (bytes live in the frozen base image; unchanged).
pub const EXPORT_KIND_BASE_REGULAR: u8 = 2;
/// A copy-on-written or runtime-created regular file (bytes owned by the
/// overlay; the host reads them via `kernel_rootfs_read_file`).
pub const EXPORT_KIND_COW_REGULAR: u8 = 3;
/// A symbolic link (target bytes follow in the record's `target` field).
pub const EXPORT_KIND_SYMLINK: u8 = 4;
/// A metadata-only special node (socket/FIFO). Not representable in a `/`
/// image; the host records it as skipped rather than fabricating bytes.
pub const EXPORT_KIND_SPECIAL: u8 = 5;
/// A lazy-archive member not yet materialized (bytes stay in the base image's
/// lazy archive; the host preserves the linkage rather than fetching).
pub const EXPORT_KIND_LAZY_MEMBER: u8 = 6;

#[cfg(test)]
fn export_emit(out: &mut Vec<u8>, inode: &Inode, abs_path: &[u8]) {
    let (kind, target): (u8, &[u8]) = match &inode.kind {
        InodeKind::Dir(_) | InodeKind::ImageDirectory { .. } => (EXPORT_KIND_DIR, b""),
        InodeKind::BaseRegular { .. } => (EXPORT_KIND_BASE_REGULAR, b""),
        InodeKind::Regular(_) | InodeKind::VolumeRegular => (EXPORT_KIND_COW_REGULAR, b""),
        InodeKind::Symlink(t) => (EXPORT_KIND_SYMLINK, t.as_slice()),
        InodeKind::Special(_) => (EXPORT_KIND_SPECIAL, b""),
        InodeKind::LazyMember { .. } => (EXPORT_KIND_LAZY_MEMBER, b""),
    };
    let size = inode.stat().st_size;
    out.push(kind);
    out.extend_from_slice(&(inode.mode & 0o7777).to_le_bytes());
    out.extend_from_slice(&inode.uid.to_le_bytes());
    out.extend_from_slice(&inode.gid.to_le_bytes());
    out.extend_from_slice(&inode.mtime_sec.to_le_bytes());
    out.extend_from_slice(&inode.mtime_nsec.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(&(abs_path.len() as u32).to_le_bytes());
    out.extend_from_slice(abs_path);
    out.extend_from_slice(&(target.len() as u32).to_le_bytes());
    out.extend_from_slice(target);
}

#[cfg(test)]
fn export_walk(state: &RootfsState, idx: u32, abs_path: &[u8], out: &mut Vec<u8>, count: &mut u32) {
    let Some(inode) = state.get(idx) else {
        return;
    };
    export_emit(out, inode, abs_path);
    *count += 1;
    if let InodeKind::Dir(entries) = &inode.kind {
        for (name, &child) in entries.iter() {
            let mut child_path = Vec::with_capacity(abs_path.len() + 1 + name.len());
            if abs_path == b"/" {
                child_path.push(b'/');
            } else {
                child_path.extend_from_slice(abs_path);
                child_path.push(b'/');
            }
            child_path.extend_from_slice(name);
            export_walk(state, child, &child_path, out, count);
        }
    }
}

/// Serialize the entire overlay-owned `/` tree into an RXPT metadata buffer (see
/// the format doc above). Only inodes the overlay actually owns are present:
/// foreign mounts and tmpfs scratch keep their bytes in their own subsystems and
/// are never inserted here, so a raw pre-order walk already excludes them while
/// preserving mount-point directories (e.g. an empty `/dev`) exactly as the base
/// image carried them.
#[cfg(test)]
pub fn export_tree() -> Vec<u8> {
    ROOTFS.with(|state| {
        state.read_every_directory().unwrap();
        let mut out = Vec::new();
        out.extend_from_slice(&EXPORT_MAGIC.to_le_bytes());
        out.extend_from_slice(&EXPORT_VERSION.to_le_bytes());
        let count_pos = out.len();
        out.extend_from_slice(&0u32.to_le_bytes()); // entry_count placeholder
        let mut count = 0u32;
        if let Some(root) = state.root {
            export_walk(state, root, b"/", &mut out, &mut count);
        }
        out[count_pos..count_pos + 4].copy_from_slice(&count.to_le_bytes());
        out
    })
}

/// Stream summary for [`export_tree_read`]. Each chunk uses admitted traversal
/// scratch rather than retaining the serialized namespace. Export runs only
/// against a quiescent overlay (the host closes the snapshot gate), so the
/// tree cannot change between chunks. EOF, reset and cancellation clear it.
struct ExportCache {
    locked: AtomicBool,
    buf: UnsafeCell<Option<metadata_export::TreeSummary>>,
}

impl ExportCache {
    const fn new() -> Self {
        ExportCache {
            locked: AtomicBool::new(false),
            buf: UnsafeCell::new(None),
        }
    }

    fn with<R>(&'static self, f: impl FnOnce(&mut Option<metadata_export::TreeSummary>) -> R) -> R {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spin_loop();
        }
        let _unlock = UnlockOnDrop(&self.locked);
        // SAFETY: same invariant as RootfsGlobal — the spinlock is the sole gate
        // and no reference escapes the closure.
        let slot = unsafe { &mut *self.buf.get() };
        f(slot)
    }
}

// SAFETY: identical invariant to RootfsGlobal / ForeignMounts.
unsafe impl Sync for ExportCache {}

static EXPORT_CACHE: ExportCache = ExportCache::new();

/// Copy up to `out.len()` bytes of the overlay tree export at byte `offset` into
/// `out`, returning the number of bytes copied (0 at end of the buffer). The
/// `offset == 0` call starts the quiescent stream; later calls serialize their
/// range from the same tree without retaining a namespace-sized buffer.
pub fn export_tree_read(offset: i64, out: &mut [u8]) -> Result<usize, Errno> {
    if offset < 0 {
        return Err(Errno::EINVAL);
    }
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    EXPORT_CACHE.with(|cache| {
        if offset == 0 {
            *cache = None;
        } else if cache.is_none() {
            return Ok(0);
        }
        if cache.as_ref().is_some_and(|summary| offset >= summary.length) {
            *cache = None;
            return Ok(0);
        }
        let (summary, count) = metadata_export::read_tree(offset, out, *cache)?;
        *cache = Some(summary);
        Ok(count)
    })
}

fn own_export_metadata(bytes: &[u8]) -> Result<OwnedMetadata, Errno> {
    OwnedMetadata::copy_from(&crate::io_buffer::IO_MEMORY, bytes)
}

#[derive(Default)]
struct ExportArchiveCohorts(crate::IoBuffer<OwnedMetadata>);

impl ExportArchiveCohorts {
    fn record(&mut self, payload: &[u8]) -> Result<(), Errno> {
        if let Some((id, _, _)) = crate::seal::decode_ref(payload)?.seal.cohort()
            && !self.0.iter().any(|entry| entry.as_slice() == id)
        {
            self.0.try_push(own_export_metadata(id)?)?;
        }
        Ok(())
    }

    fn contains(&self, payload: &[u8]) -> Result<bool, Errno> {
        if self.0.is_empty() { return Ok(false); }
        Ok(crate::seal::decode_ref(payload)?.seal.cohort()
            .is_some_and(|(id, _, _)| self.0.iter().any(|entry| entry.as_slice() == id)))
    }
}

/// The archives an image needs: those its files name, and the rest of any set
/// that is sealed together, because one missing member fails the whole set.
#[derive(Default)]
pub(crate) struct UsedArchives {
    named: crate::IoBuffer<u32>,
    cohorts: ExportArchiveCohorts,
}

impl UsedArchives {
    /// A file is in this archive. Zero is no archive.
    pub(crate) fn name(&mut self, id: u32) -> Result<(), Errno> {
        if id != 0 && let Err(slot) = self.named.binary_search(&id) {
            self.named.try_push(id)?;
            self.named[slot..].rotate_right(1);
        }
        Ok(())
    }

    /// Learn from the payloads of the named archives which sets they are in.
    pub(crate) fn record_cohorts<P: core::ops::Deref<Target = [u8]>>(
        &mut self,
        mut payload: impl FnMut(u32) -> Result<P, Errno>,
    ) -> Result<(), Errno> {
        for id in &*self.named {
            self.cohorts.record(&payload(*id)?)?;
        }
        Ok(())
    }

    pub(crate) fn contains(&self, id: u32, payload: &[u8]) -> Result<bool, Errno> {
        Ok(self.named.binary_search(&id).is_ok() || self.cohorts.contains(payload)?)
    }
}

pub type ExportLazyUrlResolver = dyn Fn(&[u8]) -> Result<crate::IoBuffer<u8>, Errno>;
const PORTABLE_IMAGE_HEADROOM_BLOCKS: u64 = 64 * 1024 * 1024 / 4096;

/// Write this timestamp on every inode the next export emits, instead of the
/// inode's own.
///
/// A build that produces the same tree from the same inputs must produce the
/// same BYTES, or every downstream cache keys on the wall clock. Capacity
/// requests and product writes both stamp live times, so only the detached
/// artifact is normalised -- the tree keeps truthful timestamps while it is
/// being worked on, and the thing that gets published does not carry the
/// minute it was published in.
///
/// `None` clears the request, and the export writes each inode's real times.
pub fn set_export_timestamp(ms: Option<u64>) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        state.export_timestamp_ms = ms;
    });
    Ok(())
}

/// Ask the next exported image to be capable of growing to `bytes`.
///
/// A FLOOR, not a size: the export still sizes itself to hold the tree, and a
/// request smaller than that is met by the tree's own requirement rather than
/// refused. Zero clears the request.
///
/// Separate from the tree because it is a statement about the ARTIFACT, not
/// about its contents — the same product profile that declares it also checks
/// the published image against it.
pub fn set_image_capacity(bytes: u64) -> Result<(), Errno> {
    ROOTFS.with(|state| {
        state.image_capacity_bytes = if bytes == 0 { None } else { Some(bytes) };
    });
    Ok(())
}

/// One deferred file, as an enumerator sees it.
///
/// The fields are the file's IDENTITY, which is what a builder checking "this
/// step disturbed nothing" compares. `payload` is the opaque fetch description,
/// handed back unread exactly as [`archive_payloads`] hands back an archive's.
#[cfg(test)]
pub struct LazyEntryView {
    pub path: Vec<u8>,
    pub ino: u64,
    pub size: u64,
    /// `0` for a file fetched standalone; otherwise the archive it belongs to.
    pub archive_id: u32,
    /// Empty exactly when `archive_id == 0`.
    pub source_path: Vec<u8>,
    pub payload: Vec<u8>,
    /// Where a STANDALONE file's bytes are. Empty for an archive member, which
    /// is addressed by its archive.
    pub uri: Vec<u8>,
    /// What the file's bytes must hash to, or
    /// [`crate::sdef::DIGEST_NONE`] when the image declared none.
    pub digest: [u8; crate::sdef::DIGEST_LEN],
}

#[cfg(test)]
fn lazy_walk(state: &RootfsState, idx: u32, abs_path: &[u8], out: &mut Vec<LazyEntryView>) {
    let Some(inode) = state.get(idx) else {
        return;
    };
    match &inode.kind {
        InodeKind::LazyMember {
            archive_id,
            source_path,
            size,
        } => out.push(LazyEntryView {
            path: abs_path.to_vec(),
            ino: inode.ino,
            size: *size,
            archive_id: *archive_id,
            source_path: source_path.to_vec(),
            payload: inode.deferred_payload.to_vec(),
            uri: inode.deferred_uri.to_vec(),
            digest: inode.deferred_digest,
        }),
        // A URL-backed lazy file is a BASE file whose bytes the host fetches:
        // `Host`-sourced, with a real size and a fetch description. A base file
        // with no description is an ordinary host-walked file and not deferred
        // at all, which is why the payload -- not the source -- decides.
        InodeKind::BaseRegular { size, source, .. }
            if matches!(source, BaseSource::Host)
                && (inode.deferred_base || !inode.deferred_payload.is_empty()) =>
        {
            out.push(LazyEntryView {
                path: abs_path.to_vec(),
                ino: inode.ino,
                size: *size,
                archive_id: 0,
                source_path: Vec::new(),
                payload: inode.deferred_payload.to_vec(),
                uri: inode.deferred_uri.to_vec(),
                digest: inode.deferred_digest,
            })
        }
        InodeKind::Dir(entries) => {
            for (name, &child) in entries.iter() {
                let mut child_path = Vec::with_capacity(abs_path.len() + 1 + name.len());
                if abs_path == b"/" {
                    child_path.push(b'/');
                } else {
                    child_path.extend_from_slice(abs_path);
                    child_path.push(b'/');
                }
                child_path.extend_from_slice(name);
                lazy_walk(state, child, &child_path, out);
            }
        }
        _ => {}
    }
}

/// Every deferred file in the tree, in path order, with its identity.
///
/// # Why this exists rather than a digest
///
/// The builders' invariant is not "did anything change" but "did anything
/// change OTHER than these", because a build step legitimately supersedes some
/// lazy files -- the mandoc archive replacing a `man` applet, a lazy binary
/// made eager. A digest answers the first question and cannot express the
/// second, and a failure that says only "something moved" sends whoever meets
/// it to read the whole build.
#[cfg(test)]
pub fn lazy_entries() -> Vec<LazyEntryView> {
    ROOTFS.with(|state| {
        state.read_every_directory().unwrap();
        let mut out = Vec::new();
        if let Some(root) = state.root {
            lazy_walk(state, root, b"/", &mut out);
        }
        out
    })
}

pub fn serialize_lazy_entries(output: Option<&mut [u8]>) -> Result<usize, Errno> {
    metadata_export::serialize_lazy(output)
}

/// The deduplicated transport cohort of the loaded filesystem, without
/// fetching bodies, rewriting identities, or interpreting opaque descriptors.
/// Each limit is the largest declared resource size for that URI; native
/// materialization still checks each individual file/archive and its digest.
pub fn lazy_resource_limits() -> Result<crate::IoBuffer<(crate::IoBuffer<u8>, u64)>, Errno> {
    ROOTFS.with(|state| {
        let unread = kifs_image::unread_addresses(state)?;
        let mut resources = crate::IoBuffer::new();
        for (uri, size) in unread.iter() {
            resources.try_push((&**uri, *size))?;
        }
        for inode in state.inodes.iter().flatten() {
            if !inode.deferred_uri.is_empty() {
                resources.try_push((inode.deferred_uri.as_ref(), inode.stat().st_size))?;
            }
        }
        for archive in state.archives.values() {
            if !archive.uri.is_empty() {
                resources.try_push((archive.uri.as_slice(), archive.size))?;
            }
        }
        resources.sort_unstable_by(|left, right| left.0.cmp(right.0));
        let mut unique = 0;
        for read in 0..resources.len() {
            let (uri, size) = resources[read];
            if unique > 0 && resources[unique - 1].0 == uri {
                resources[unique - 1].1 = resources[unique - 1].1.max(size);
            } else {
                resources[unique] = (uri, size);
                unique += 1;
            }
        }
        resources.truncate(unique);
        let mut output = crate::IoBuffer::try_with_capacity(unique)?;
        for (uri, size) in resources { output.push((crate::IoBuffer::copy_from(uri)?, size)); }
        Ok(output)
    })
}

/// Every declared archive, as `(archive_id, fetch description)`.
///
/// The descriptions are opaque here, exactly as they are everywhere else in
/// this file: the kernel carries them and a CONSUMER reads them. This exists so
/// one such consumer — the builder's own filesystem, authenticating an image
/// before deriving from it — can reach them without the format learning to
/// parse what it promises not to.
pub fn archive_payloads() -> Result<crate::IoBuffer<(u32, crate::IoBuffer<u8>)>, Errno> {
    ROOTFS.with(|state| {
        let mut output = crate::IoBuffer::try_with_capacity(state.archives.len())?;
        for (id, entry) in &state.archives {
            output.push((*id, crate::IoBuffer::copy_from(&entry.payload)?));
        }
        Ok(output)
    })
}

/// Every declared archive as `(archive_id, bytes, uri, digest, payload)`.
///
/// The whole of what an image says about an archive, in one pass. It exists
/// because the caller that re-describes archives out of a built tree was
/// reading the URL and the digest by PARSING them back out of the opaque
/// payload — the format's one rule, broken by the layer above it — and could
/// not stop until the typed fields had a way out.
#[cfg(test)]
pub fn archive_descriptions() -> Vec<(u32, u64, Vec<u8>, [u8; crate::sdef::DIGEST_LEN], Vec<u8>)> {
    ROOTFS.with(|state| {
        state
            .archives
            .iter()
            .map(|(id, entry)| {
                (
                    *id,
                    entry.size,
                    entry.uri.clone(),
                    entry.digest,
                    entry.payload.clone(),
                )
            })
            .collect()
    })
}

/// One archive's fetch description, or `None` if no such archive is declared.
///
/// Opaque, like every other reach into this store. The MODULE merges a new
/// description into an existing one, because deciding when two descriptions
/// agree means reading them, and reading them is the format's job.
pub fn archive_payload(archive_id: u32) -> Result<Option<crate::IoBuffer<u8>>, Errno> {
    ROOTFS.with(|state| state.archives.get(&archive_id)
        .map(|entry| crate::IoBuffer::copy_from(&entry.payload)).transpose())
}

/// One archive's address and expected digest, or `None` if no such archive is
/// declared.
///
/// Separate from [`archive_payload`] because these two are NOT opaque: the
/// kernel acts on both. Returning them beside the payload would invite a
/// caller to treat all three the same way, and the whole point of promoting
/// them out of the payload is that they are not the same kind of thing.
pub fn archive_source(
    archive_id: u32,
) -> Option<(Vec<u8>, [u8; crate::sdef::DIGEST_LEN])> {
    ROOTFS.with(|state| {
        state
            .archives
            .get(&archive_id)
            .map(|entry| (entry.uri.clone(), entry.digest))
    })
}

/// Record where an archive is and what its bytes must hash to.
///
/// Separate from [`set_archive_payload`] because the two have different
/// lifetimes: the address and digest are known when the archive is declared and
/// never change, while a payload carrying a cohort seal cannot be completed
/// until the last member is registered. Folding them into one setter would mean
/// every seal rewrite restating an address it has no business restating.
pub fn set_archive_source(archive_id: u32, uri: &[u8], digest: &[u8]) -> Result<(), Errno> {
    if uri.len() > crate::sdef::MAX_URI_LEN as usize {
        return Err(Errno::EINVAL);
    }
    let digest = crate::sdef::digest_from(digest)?;
    ROOTFS.with(|state| {
        let entry = state.archives.get(&archive_id).ok_or(Errno::ENOENT)?;
        if entry.uri.as_slice() == uri && entry.digest == digest {
            return Ok(());
        }
        let next_uri = own_metadata(uri)?;
        let old_uri = entry.uri.to_vec();
        // The raw bytes and decoded members were proved against the previous
        // descriptor. Discard them before publishing the new descriptor.
        state.invalidate_verified_uri(&old_uri);
        let entry = state.archives.get_mut(&archive_id).ok_or(Errno::ENOENT)?;
        entry.uri = next_uri;
        if core::mem::replace(&mut entry.digest, digest) != digest {
            // The archive's files may have other content now.
            for inode in state.inodes.iter_mut().flatten() {
                if matches!(inode.kind, InodeKind::LazyMember { archive_id: of, .. } if of == archive_id) {
                    inode.exec_content_id = None;
                }
            }
        }
        Ok(())
    })
}

/// Replace one archive's fetch description.
///
/// The payload stays opaque here — this writes back whatever the caller hands
/// over, exactly as [`declare_archive`] did. It exists because the description
/// is not fully knowable at declaration time: a cohort digest covers every
/// member, so the last member must be registered before any member's seal can
/// be completed. The module completes them at export, which means rewriting a
/// payload that was already stored.
pub fn set_archive_payload(archive_id: u32, payload: &[u8]) -> Result<(), Errno> {
    ROOTFS.with(|state| match state.archives.get_mut(&archive_id) {
        Some(entry) => {
            entry.payload = own_metadata(payload)?;
            Ok(())
        }
        None => Err(Errno::ENOENT),
    })
}

/// The image metadata this filesystem currently carries, if any.
///
/// Set by [`set_image_metadata`] or restored by [`load_image`] from what the
/// image declared. Opaque bytes: the kernel stores and emits them without
/// reading them, so this hands back exactly what it was given.
pub fn copy_image_metadata(output: Option<&mut [u8]>) -> Result<usize, Errno> {
    ROOTFS.with(|state| {
        let metadata = state.image_metadata.as_deref().map(Vec::as_slice).unwrap_or_default();
        if let Some(output) = output {
            if output.len() < metadata.len() { return Err(Errno::EINVAL); }
            output[..metadata.len()].copy_from_slice(metadata);
        }
        Ok(metadata.len())
    })
}

/// The size that the image of this tree will declare, if one was asked for.
pub fn image_capacity_bytes() -> Option<u64> {
    ROOTFS.with(|state| state.image_capacity_bytes)
}

pub fn mounted_format_version() -> Option<u32> {
    ROOTFS.with(|state| state.mounted_filesystem().format_version())
}

/// Set the metadata the next exported image will carry, as opaque bytes. They
/// are the builder's statements about its own artifact (`version`, `kernelAbi`,
/// `createdBy`).
///
/// Empty clears it, so a builder can unset without a second entry point.
pub fn set_image_metadata(metadata: &[u8]) -> Result<(), Errno> {
    let value = if metadata.is_empty() { None } else { Some(own_metadata(metadata)?) };
    ROOTFS.with(|state| state.image_metadata = value);
    Ok(())
}

pub fn set_image_options(capacity_bytes: u64, timestamp_ms: Option<u64>, metadata: &[u8]) -> Result<(), Errno> {
    let value = if metadata.is_empty() { None } else { Some(own_metadata(metadata)?) };
    ROOTFS.with(|state| {
        state.image_capacity_bytes = if capacity_bytes == 0 { None } else { Some(capacity_bytes) };
        state.export_timestamp_ms = timestamp_ms;
        state.image_metadata = value;
    });
    Ok(())
}

/// Compare the room the exported image would leave with what a product asks
/// for. The free space is what a running computer can still write.
pub fn check_export_headroom(
    headroom: &crate::image_policy::Headroom,
    mut byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<crate::image_policy::PolicyOutcome, Errno> {
    use crate::kifs_v3::{BLOCK_BYTES, Usage, Key, InodeRecord, Timestamp};
    let usage = export_usage(&export_edits(None, None)?, &mut byte_source)?;
    let free_bytes = (usage.capacity_blocks - usage.allocated_blocks()) * BLOCK_BYTES as u64;
    // A volume has no table of inodes to run out of. Each file takes its own
    // records from the same space, so count how many of the largest fit.
    let mut file = Usage::default();
    let record = InodeRecord::new(S_IFREG, 0, 0, Timestamp { seconds: 0, nanoseconds: 0 });
    file.add_metadata(Key::Inode(2), &record.encode()?)?;
    file.add_metadata(Key::Dirent { parent: 1, name: &[b'x'; 255] }, &[0; 8])?;
    let free_inodes = free_bytes / file.metadata_bytes;
    Ok(crate::image_policy::PolicyOutcome {
        met: free_bytes >= headroom.minimum_free_bytes
            && free_inodes >= headroom.minimum_free_inodes,
        free_bytes,
        required_bytes: headroom.minimum_free_bytes,
        free_inodes,
        required_inodes: headroom.minimum_free_inodes,
    })
}

/// The capacity the image this tree would export will declare.
pub fn export_capacity_bytes(
    mut byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<u64, Errno> {
    let usage = export_usage(&export_edits(None, None)?, &mut byte_source)?;
    Ok(usage.capacity_blocks * crate::kifs_v3::BLOCK_BYTES as u64)
}

/// Discard any in-progress export. Called by [`reset`] so a fresh store never
/// serves a chunk of the previous store's image.
pub fn reset_image_export() {
    EXPORT_CACHE.with(|slot| *slot = None);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::image_reader::ImageReader;
    use crate::positioned_storage::PositionedStorage;
    use crate::test_fixtures::{ImageBuilder, tiny_image};
    use spin::Mutex;
    use alloc::sync::Arc;
    use sha2::{Digest, Sha256};
    use wasm_posix_shared::flags::O_RDWR;

    #[test]
    fn borrowed_metadata_probe_and_copy_need_no_namespace_headroom() {
        let _guard = TestGuard::acquire();
        let metadata = alloc::vec![71; 1024 * 1024];
        set_image_options(64 * 1024 * 1024, Some(123), &metadata).unwrap();
        let used = metadata_budget_usage().0;
        set_metadata_budget_bytes(used).unwrap();
        assert_eq!(copy_image_metadata(None), Ok(metadata.len()));
        let mut short = [23; 8];
        assert_eq!(copy_image_metadata(Some(&mut short)), Err(Errno::EINVAL));
        assert_eq!(short, [23; 8]);
        let mut output = alloc::vec![31; metadata.len() + 16];
        assert_eq!(copy_image_metadata(Some(&mut output)), Ok(metadata.len()));
        assert_eq!(&output[..metadata.len()], &metadata);
        assert_eq!(&output[metadata.len()..], &[31; 16]);
        assert_eq!(metadata_budget_usage().0, used);
        assert_eq!(set_image_options(128 * 1024 * 1024, Some(456), b"new"), Err(Errno::ENOMEM));
        ROOTFS.with(|state| {
            assert_eq!(state.image_capacity_bytes, Some(64 * 1024 * 1024));
            assert_eq!(state.export_timestamp_ms, Some(123));
        });
        assert_eq!(copy_image_metadata(Some(&mut output)), Ok(metadata.len()));
        assert_eq!(&output[..metadata.len()], &metadata);
        set_metadata_budget_bytes(crate::metadata_budget::DEFAULT_ROOTFS_METADATA_BYTES).unwrap();
        set_image_options(128 * 1024 * 1024, Some(456), b"new").unwrap();
        assert_eq!(copy_image_metadata(None), Ok(3));
    }

    #[test]
    fn refused_resident_materialization_preserves_borrowed_file_and_kernel_usability() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let size = i64::MAX as u64;
        insert_base_file(b"/huge", 0, size, 0o640, 7, 11, 2).unwrap();
        let before = lstat(b"/huge").unwrap();
        assert_eq!(write_file_at(b"/huge", 0, &[31], 0o600, false, |_request, _output| {
            panic!("resident admission must precede fetching file bytes");
        }), Err(Errno::ENOMEM));
        let after = lstat(b"/huge").unwrap();
        assert_eq!((after.st_size, after.st_mode, after.st_uid, after.st_gid),
            (before.st_size, before.st_mode, before.st_uid, before.st_gid));
        let handle = open(b"/small", O_CREAT | O_RDWR, 0o600, 0, 0).unwrap();
        assert_eq!(write(handle, 0, &[37], no_bytes()), Ok(1));
        let mut bytes = [0; 1];
        assert_eq!(read(handle, 0, &mut bytes, no_bytes()), Ok(1));
        assert_eq!(bytes, [37]);
        release_handle(handle);
    }

    #[derive(Clone)]
    pub(crate) struct SharedJournalStorage(pub(crate) Arc<Mutex<Vec<u8>>>);

    impl PositionedStorage for SharedJournalStorage {
        fn len(&mut self) -> Result<u64, Errno> {
            Ok(self.0.lock().len() as u64)
        }

        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
            let bytes = self.0.lock();
            let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
            let end = start.checked_add(dst.len()).ok_or(Errno::EIO)?;
            dst.copy_from_slice(bytes.get(start..end).ok_or(Errno::EIO)?);
            Ok(())
        }

        fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
            let mut bytes = self.0.lock();
            let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
            let end = start.checked_add(src.len()).ok_or(Errno::EIO)?;
            if end > bytes.len() {
                bytes.resize(end, 0);
            }
            bytes[start..end].copy_from_slice(src);
            Ok(())
        }

        fn flush(&mut self) -> Result<(), Errno> {
            Ok(())
        }

        fn truncate(&mut self, len: u64) -> Result<(), Errno> {
            self.0
                .lock()
                .resize(usize::try_from(len).map_err(|_| Errno::EIO)?, 0);
            Ok(())
        }
    }

    /// Serialize tests: the store is a process-global singleton. Each test
    /// resets first, and no two run concurrently under this guard.
    static TEST_LOCK: AtomicBool = AtomicBool::new(false);

    struct TestGuard;
    impl TestGuard {
        fn acquire() -> Self {
            while TEST_LOCK
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                spin_loop();
            }
            reset();
            crate::resolved::reset_for_test();
            set_metadata_budget_bytes(crate::metadata_budget::DEFAULT_ROOTFS_METADATA_BYTES).unwrap();
            set_now(1_000, 0);
            TestGuard
        }
    }
    impl Drop for TestGuard {
        fn drop(&mut self) {
            reset();
            set_metadata_budget_bytes(crate::metadata_budget::DEFAULT_ROOTFS_METADATA_BYTES).unwrap();
            set_enabled(false);
            TEST_LOCK.store(false, Ordering::Release);
        }
    }

    #[test]
    fn rootfs_shared_reads_hold_an_immutable_lease_until_the_final_mapping_retires() {
        use wasm_posix_shared::flags::{O_CREAT, O_RDONLY, O_RDWR, O_TRUNC};
        use wasm_posix_shared::{Syscall, mmap};
        use crate::{process_table::ProcessTable, memory_group::MemoryGroupLimits};
        const P: usize = 65536;
        let _guard = TestGuard::acquire();
        let mut table = ProcessTable::new();
        table.memory_groups().configure(128, 1).unwrap();
        let group = table.memory_groups().create(MemoryGroupLimits {
            maximum_pages: 64, maximum_processes: 4, maximum_tasks: 8 }).unwrap();
        let pid = table.create_process().unwrap();
        table.get_mut(pid).unwrap().memory.install_group_linear_layout(crate::memory::linear::InitialLayout {
            initial_pages: 4, maximum_pages: 64, brk_base: 3 * P, mmap_base: 4 * P,
            brk_limit: 64 * P, control_start: 0, control_end: 3 * P }).unwrap();
        table.join_memory_group_for_test(group, pid);
        let admission = table.prepare_process_memory_group(group, pid).unwrap();
        table.memory_groups().start(admission).unwrap();
        let path = b"/group-read-lease";
        let handle = crate::rootfs::open(path, O_CREAT | O_RDWR, 0o644, 0, 0).unwrap();
        crate::rootfs::write(handle, 0, b"hello", |_, _| Err(Errno::EIO)).unwrap();
        let proc = table.get_mut(pid).unwrap();
        let index = proc.ofd_table.create(crate::ofd::FileType::Regular, O_RDONLY, handle, path.to_vec());
        let fd = proc.fd_table.alloc(crate::fd::OpenFileDescRef(index), 0).unwrap();
        let args = [0, 5, 1, mmap::MAP_SHARED as u64, fd as u64, 0];
        let first = table.prepare_group_memory_change(pid, pid, Syscall::Mmap as u32, args, 4).unwrap();
        assert!(crate::rootfs::has_group_read_lease(handle));
        assert_eq!(crate::rootfs::write(handle, 0, b"changed", |_, _| Err(Errno::EIO)), Err(Errno::EOPNOTSUPP));
        assert_eq!(crate::rootfs::open(path, O_RDWR | O_TRUNC, 0, 0, 0), Err(Errno::EOPNOTSUPP));
        assert_eq!(crate::rootfs::truncate_handle(handle, 0, |_, _| Err(Errno::EIO)), Err(Errno::EOPNOTSUPP));
        table.cancel_group_memory_change(pid, pid, first.token).unwrap();
        assert!(!crate::rootfs::has_group_read_lease(handle));
        let next = table.prepare_group_memory_change(pid, pid, Syscall::Mmap as u32, args, 4).unwrap();
        assert_eq!(next.shared_object, 0);
        let mut bytes = alloc::vec![0; P];
        let mut host = crate::process::test_host::NoopHost;
        assert_eq!(table.read_group_memory_population(pid, pid, next.token, 0, &mut bytes, &mut host), Ok(5));
        assert_eq!(&bytes[..5], b"hello");
        assert_eq!(table.read_group_memory_population(pid, pid, next.token, 5, &mut bytes[..P - 5], &mut host), Ok(0));
        table.commit_group_memory_change(pid, pid, next.token).unwrap();
        assert_ne!(table.get(pid).unwrap().memory.mappings()[0].flags & mmap::MAP_SHARED, 0);
        let extent = table.get(pid).unwrap().memory.group_virtual_extent().unwrap();
        assert_eq!(table.prepare_group_memory_change(pid, pid, Syscall::Mprotect as u32,
            [next.result(), P as u64, 3, 0, 0, 0], extent), Err(Errno::EACCES));
        let child = table.fork_group_memory_process(next.receipt, extent).unwrap();
        let unmap = table.prepare_group_memory_change(pid, pid, Syscall::Munmap as u32,
            [next.result(), P as u64, 0, 0, 0, 0], extent).unwrap();
        table.commit_group_memory_change(pid, pid, unmap.token).unwrap();
        assert!(crate::rootfs::has_group_read_lease(handle));
        drop(table);
        assert!(child > pid);
        assert!(!crate::rootfs::has_group_read_lease(handle));
        assert_eq!(crate::rootfs::write(handle, 0, b"new", |_, _| Err(Errno::EIO)), Ok(3));
        crate::private_mapping::drain_releases(&mut host).unwrap();
    }
    #[test]
    fn grouped_read_lease_admits_lazy_members_without_bypassing_transport_errors() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        declare_archive(4, 20).unwrap();
        set_archive_source(4, b"archive-fixture", b"").unwrap();
        insert_lazy_file(b"/lazy-read-lease", 4, b"member", 5, 0o644, 0, 0, 2, b"", b"", b"").unwrap();
        let handle = open(b"/lazy-read-lease", O_RDONLY, 0, 0, 0).unwrap();
        pin_mapping(handle).unwrap();
        acquire_group_read_lease(handle).unwrap();
        assert_eq!(write(handle, 0, b"x", |_, _| panic!("a refused write must not fetch")), Err(Errno::EOPNOTSUPP));
        assert_eq!(read(handle, 0, &mut [0; 5], |_, _| Err(Errno::EIO)), Err(Errno::EIO));
        assert!(has_group_read_lease(handle));
        release_group_read_lease(handle);
        assert!(unpin_mapping(handle));
        let truncated = open(b"/lazy-read-lease", O_RDWR | O_TRUNC, 0, 0, 0).unwrap();
        assert_eq!(size(truncated), Ok(0));
        release_handle(truncated); release_handle(handle);
    }

    #[test]
    fn grouped_read_lease_freezes_a_saved_disks_file_until_the_last_mapping_retires() {
        let _guard = TestGuard::acquire();
        let image = tiny_image();
        load_image(image.len() as u64, image_host(image)).unwrap();
        mount_loaded_image(image);
        let writer = open(b"/hello.txt", O_RDWR, 0, 0, 0).unwrap();
        assert_eq!(write(writer, 6, b"KIFS", no_bytes()), Ok(4));
        let reader = open(b"/hello.txt", O_RDONLY, 0, 0, 0).unwrap();
        for _ in 0..2 {
            pin_mapping(reader).unwrap();
            acquire_group_read_lease(reader).unwrap();
        }
        release_handle(reader);
        let mut bytes = [0; 11];
        assert_eq!(read(reader, 0, &mut bytes, no_bytes()), Ok(11));
        assert_eq!(&bytes, b"hello KIFS\n");
        assert_eq!(truncate_handle(writer, 0, no_bytes()), Err(Errno::EOPNOTSUPP));
        assert_eq!(open(b"/hello.txt", O_RDWR | O_TRUNC, 0, 0, 0), Err(Errno::EOPNOTSUPP));
        for _ in 0..2 {
            assert_eq!(write(writer, 0, b"x", no_bytes()), Err(Errno::EOPNOTSUPP));
            release_group_read_lease(reader);
            assert!(unpin_mapping(reader));
        }
        assert_eq!(write(writer, 6, b"new!", no_bytes()), Ok(4));
        release_handle(writer);
    }

    fn test_create_inode_kind(kind: usize, path: &[u8]) -> Result<(), Errno> {
        match kind {
            0 => {
                let handle = open(path, O_CREAT | O_WRONLY, 0o600, 0, 0)?;
                assert!(release_handle(handle));
                Ok(())
            }
            1 => mkdir(path, 0o700, 0, 0),
            2 => symlink(b"hello.txt", path, 0, 0),
            3 => mknod_special(path, 0o600, 0, 0, S_IFIFO),
            _ => mknod_special(path, 0o600, 0, 0, S_IFSOCK),
        }
    }

    fn test_fill_inode_capacity() -> Vec<Vec<u8>> {
        let mut paths = Vec::new();
        while ROOTFS.with(|state| state.inodes.len() < state.inodes.capacity()) {
            let path = alloc::format!("/arena-fill-{}", paths.len()).into_bytes();
            test_create_inode_kind(0, &path).unwrap();
            paths.push(path);
        }
        paths
    }

    #[test]
    fn metadata_quota_tracks_retained_fields_and_atomic_replacement() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/held", 1, 0, 0o600, 0, 0, 2).unwrap();
        set_deferred_payload(b"/held", b"old payload").unwrap();
        set_deferred_source(b"/held", b"https://old.invalid/file", &crate::sdef::DIGEST_NONE).unwrap();
        declare_archive(1, 64).unwrap();
        set_archive_payload(1, b"old archive").unwrap();
        set_archive_source(1, b"https://old.invalid/archive", &crate::sdef::DIGEST_NONE).unwrap();
        set_image_metadata(b"old").unwrap();
        let before = metadata_budget_usage().0;
        set_metadata_budget_bytes(before).unwrap();
        assert_eq!(set_deferred_payload(b"/held", b"new payload"), Err(Errno::ENOMEM));
        assert_eq!(set_deferred_source(b"/held", b"https://new.invalid", &crate::sdef::DIGEST_NONE), Err(Errno::ENOMEM));
        assert_eq!(set_archive_payload(1, b"new archive"), Err(Errno::ENOMEM));
        assert_eq!(set_archive_source(1, b"https://new.invalid", &crate::sdef::DIGEST_NONE), Err(Errno::ENOMEM));
        assert_eq!(declare_archive(2, 64), Err(Errno::ENOMEM));
        declare_archive(1, 64).unwrap();
        assert_eq!(set_image_metadata(b"new"), Err(Errno::ENOMEM));
        let mut metadata = [0; 3];
        assert_eq!(copy_image_metadata(Some(&mut metadata)), Ok(3));
        assert_eq!(&metadata, b"old");
        assert_eq!(metadata_budget_usage().0, before);
        let handle = open(b"/held", O_RDONLY, 0, 0, 0).unwrap();
        let fields = ROOTFS.with(|state| {
            let root = state.root.unwrap();
            let held = state.walk(root, &[b"held"]).unwrap();
            let inode = state.get(held).unwrap();
            assert_eq!(inode.deferred_payload.as_slice(), b"old payload");
            assert_eq!(inode.deferred_uri.as_slice(), b"https://old.invalid/file");
            2 * (inode.deferred_payload.capacity() + inode.deferred_uri.capacity())
        });
        unlink(b"/held").unwrap();
        let unlinked = metadata_budget_usage().0;
        assert_eq!(before - unlinked, crate::directory_entries::DIRENT_MODEL_BYTES + 2 * b"held".len());
        assert!(release_handle(handle));
        assert_eq!(unlinked - metadata_budget_usage().0, fields);
        reset();
        assert_eq!(metadata_budget_usage().0, 0);
    }

    fn stage_leaf_bytes(path: &[u8], bytes: &[u8], source: &mut dyn FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>) -> u64 {
        let handle = open(path, O_CREAT | O_EXCL | O_RDWR, 0o644, 0, 0).unwrap();
        assert_eq!(write(handle, 0, bytes, source), Ok(bytes.len()));
        release_handle(handle);
        lstat(path).unwrap().st_ino
    }

    #[test]
    fn metadata_quota_charges_retained_arena_capacity_after_partial_reservation_failure() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        test_fill_inode_capacity();
        let before = metadata_budget_usage().0;
        let old_capacity = ROOTFS.with(|state| state.inodes.capacity());
        ROOTFS.with(|state| state.fail_inode_reservation = Some(InodeReservationFailure::Reclamation));
        assert_eq!(ROOTFS.with(|state| state.reserve_inode_slots(1)), Err(Errno::ENOMEM));
        let new_capacity = ROOTFS.with(|state| state.inodes.capacity());
        assert!(new_capacity > old_capacity);
        let retained = metadata_budget_usage().0;
        assert_eq!(retained - before, (new_capacity - old_capacity) * INODE_METADATA_BYTES);
        set_metadata_budget_bytes(retained).unwrap();
        ROOTFS.with(|state| state.fail_inode_reservation = None);
        assert_eq!(test_create_inode_kind(0, b"/denied"), Err(Errno::ENOMEM));
        assert_eq!(metadata_budget_usage().0, retained);
        set_metadata_budget_bytes(crate::metadata_budget::DEFAULT_ROOTFS_METADATA_BYTES).unwrap();
        test_create_inode_kind(0, b"/retried").unwrap();
        reset();
        assert_eq!(metadata_budget_usage().0, 0);
    }

    #[test]
    fn root_inode_allocation_failure_is_typed_and_retryable() {
        let _guard = TestGuard::acquire();
        for stage in [InodeReservationFailure::Arena, InodeReservationFailure::Reclamation] {
            reset();
            ROOTFS.with(|state| state.fail_inode_reservation = Some(stage));
            assert_eq!(lstat(b"/").err(), Some(Errno::ENOMEM));
            ROOTFS.with(|state| {
                assert!(state.root.is_none());
                assert!(state.inodes.is_empty());
                assert!(state.free_inodes.is_empty());
                assert_eq!(state.next_ino, 1);
                state.fail_inode_reservation = None;
            });
            assert_eq!(lstat(b"/").unwrap().st_ino, 1);
        }
    }

    #[test]
    fn inode_reclamation_after_unlink_does_not_grow_its_free_list() {
        let _guard = TestGuard::acquire();
        let mut handles = Vec::new();
        for index in 0..64 {
            let path = alloc::format!("/held-{index}");
            let handle = open(path.as_bytes(), O_CREAT | O_WRONLY, 0o600, 0, 0).unwrap();
            unlink(path.as_bytes()).unwrap();
            handles.push(handle);
        }
        let capacity = ROOTFS.with(|state| {
            assert!(state.free_inodes.capacity() >= state.inodes.len());
            state.fail_inode_reservation = Some(InodeReservationFailure::Reclamation);
            (state.free_inodes.as_ptr() as usize, state.free_inodes.capacity())
        });
        for handle in handles { assert!(release_handle(handle)); }
        ROOTFS.with(|state| {
            assert_eq!(state.free_inodes.len(), 64);
            assert_eq!((state.free_inodes.as_ptr() as usize, state.free_inodes.capacity()), capacity);
            state.fail_inode_reservation = None;
        });
    }

    fn test_registered_fifo(path: &[u8], device: u64) -> usize {
        let mut metadata = lstat(b"/").unwrap();
        metadata.st_dev = device;
        metadata.st_mode = S_IFIFO | 0o600;
        metadata.st_nlink = 1;
        let pipe = crate::pipe::PipeBuffer::new_fifo(64, metadata);
        let index = unsafe { crate::pipe::global_pipe_table() }.alloc(pipe);
        assert!(unsafe { crate::fifo::global_fifo_table() }.register(path.to_vec(), index));
        index
    }

    fn test_remove_registered_fifo(path: &[u8]) {
        if let Some(index) = unsafe { crate::fifo::global_fifo_table() }.remove(path) {
            unsafe { crate::pipe::global_pipe_table() }.remove_fifo_name(index);
        }
    }

    #[test]
    fn reset_removes_unreachable_rootfs_fifo_aliases_but_preserves_open_endpoints() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let index = test_registered_fifo(b"/lost-fifo", ROOTFS_DEV);
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        pipe.prepare_fifo_io().unwrap();
        pipe.add_fifo_name();
        pipe.add_fifo_endpoint_ref(crate::pipe::FifoOpenSide::Reader);
        pipe.add_fifo_endpoint_ref(crate::pipe::FifoOpenSide::Writer);
        pipe.publish_fifo_read_write_open();
        assert_eq!(pipe.write(b"live"), 4);
        assert!(unsafe { crate::fifo::global_fifo_table() }.register(b"/lost-fifo-alias".to_vec(), index));
        reset();
        let original = unsafe { crate::fifo::global_fifo_table() }.lookup(b"/lost-fifo");
        let alias = unsafe { crate::fifo::global_fifo_table() }.lookup(b"/lost-fifo-alias");
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        let names = pipe.fifo_name_count();
        let nlink = pipe.fifo_metadata().unwrap().st_nlink;
        let mut bytes = [0; 4];
        let read = pipe.read(&mut bytes);
        test_remove_registered_fifo(b"/lost-fifo");
        test_remove_registered_fifo(b"/lost-fifo-alias");
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        pipe.close_read_end();
        pipe.close_write_end();
        unsafe { crate::pipe::global_pipe_table() }.free_if_closed(index);
        assert_eq!((original, alias, names, nlink), (None, None, 0, 0));
        assert_eq!(read, 4);
        assert_eq!(&bytes, b"live");
        assert!(unsafe { crate::pipe::global_pipe_table() }.get(index).is_none());
    }

    #[test]
    fn reset_does_not_remove_a_foreign_fifo_shadowing_a_rootfs_name() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_special(b"/shadowed-fifo", 0o600, 0, 0, 2, S_IFIFO).unwrap();
        link(b"/shadowed-fifo", b"/visible-fifo").unwrap();
        let index = test_registered_fifo(b"/shadowed-fifo", ROOTFS_DEV + 1);
        let foreign = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        foreign.prepare_fifo_io().unwrap();
        foreign.add_reference(crate::pipe::InFlightPipeRefKind::ReadWrite);
        assert_eq!(foreign.write(b"foreign"), 7);
        restore_fifo_registry().unwrap();
        let visible = unsafe { crate::fifo::global_fifo_table() }.lookup(b"/visible-fifo").unwrap();
        assert_ne!(visible, index);
        let root = unsafe { crate::pipe::global_pipe_table() }.get_mut(visible).unwrap();
        root.prepare_fifo_io().unwrap();
        root.add_reference(crate::pipe::InFlightPipeRefKind::ReadWrite);
        assert_eq!(root.write(b"root"), 4);
        let mut root_bytes = [0; 4];
        assert_eq!(root.read(&mut root_bytes), 4);
        assert_eq!(&root_bytes, b"root");
        root.close_reference(crate::pipe::InFlightPipeRefKind::ReadWrite);
        reset();
        let registration = unsafe { crate::fifo::global_fifo_table() }.lookup(b"/shadowed-fifo");
        let names = unsafe { crate::pipe::global_pipe_table() }.get(index).map(|pipe| pipe.fifo_name_count());
        assert_eq!(unsafe { crate::fifo::global_fifo_table() }.lookup(b"/visible-fifo"), None);
        let foreign = unsafe { crate::pipe::global_pipe_table() }.get_mut(index).unwrap();
        assert_eq!(foreign.fifo_metadata().unwrap().st_dev, ROOTFS_DEV + 1);
        let mut bytes = [0; 7];
        assert_eq!(foreign.read(&mut bytes), 7);
        assert_eq!(&bytes, b"foreign");
        foreign.close_reference(crate::pipe::InFlightPipeRefKind::ReadWrite);
        test_remove_registered_fifo(b"/shadowed-fifo");
        assert_eq!(registration, Some(index));
        assert_eq!(names, Some(1));
    }

    #[test]
    fn reset_reclaims_closed_orphan_fifos_without_claiming_a_reused_foreign_slot() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let index = test_registered_fifo(b"/reused-fifo", ROOTFS_DEV);
        reset();
        assert_eq!(unsafe { crate::fifo::global_fifo_table() }.lookup(b"/reused-fifo"), None);
        assert!(unsafe { crate::pipe::global_pipe_table() }.get(index).is_none());
        let foreign = test_registered_fifo(b"/reused-fifo", ROOTFS_DEV + 1);
        assert_eq!(foreign, index);
        reset();
        let registration = unsafe { crate::fifo::global_fifo_table() }.lookup(b"/reused-fifo");
        test_remove_registered_fifo(b"/reused-fifo");
        assert_eq!(registration, Some(foreign));
    }

    #[test]
    fn namespace_path_admission_refusal_preserves_the_pending_entry_for_retry() {
        use crate::metadata_budget::MetadataBudget;
        static BUDGET: MetadataBudget = MetadataBudget::new(0);
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/d", 0o755, 0, 0, 2).unwrap();
        let long_path = alloc::format!("/d/{}", "a".repeat(200));
        insert_base_file(long_path.as_bytes(), 0, 0, 0o644, 0, 0, 3).unwrap();
        insert_base_file(b"/d/z", 0, 0, 0o644, 0, 0, 4).unwrap();
        ROOTFS.with(|state| {
            let mut cursor = NamespaceCursor::new_in(state, &BUDGET).unwrap();
            assert!(matches!(cursor.next(), Err(Errno::ENOMEM)));
            assert_eq!(BUDGET.usage().0, 0);
            BUDGET.set_limit(65536).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, b"/d");
            let used = BUDGET.usage().0;
            BUDGET.set_limit(used).unwrap();
            assert!(matches!(cursor.next(), Err(Errno::ENOMEM)));
            assert_eq!(BUDGET.usage().0, used);
            assert_eq!(&*cursor.path, b"/d");
            BUDGET.set_limit(65536).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, long_path.as_bytes());
            assert_eq!(cursor.next().unwrap().unwrap().1, b"/d/z");
            assert!(cursor.next().unwrap().is_none());
            drop(cursor);
            assert_eq!(BUDGET.usage().0, 0);
        });
    }

    #[test]
    fn namespace_path_refusal_after_ancestor_growth_retries_the_same_descent() {
        use crate::metadata_budget::MetadataBudget;
        static BUDGET: MetadataBudget = MetadataBudget::new(65536);
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/d", 0o755, 0, 0, 2).unwrap();
        let long_path = alloc::format!("/d/{}", "a".repeat(200));
        insert_base_dir(long_path.as_bytes(), 0o755, 0, 0, 3).unwrap();
        ROOTFS.with(|state| {
            let mut cursor = NamespaceCursor::new_in(state, &BUDGET).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, b"/d");
            let used = BUDGET.usage().0;
            let ancestor_charge = 2 * core::mem::size_of::<(NamespaceEntries<'_>, usize)>();
            BUDGET.set_limit(used + 2 * ancestor_charge).unwrap();
            assert!(matches!(cursor.next(), Err(Errno::ENOMEM)));
            assert_eq!(cursor.ancestors.capacity(), 2);
            assert_eq!(cursor.ancestors.len(), 1);
            assert_eq!(cursor.directories, 2);
            assert_eq!(&*cursor.path, b"/d");
            assert_eq!(BUDGET.usage().0, used + ancestor_charge);
            BUDGET.set_limit(65536).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, long_path.as_bytes());
            assert!(cursor.next().unwrap().is_none());
            drop(cursor);
            assert_eq!(BUDGET.usage().0, 0);
        });
    }

    #[test]
    fn namespace_ancestor_admission_refusal_preserves_depth_and_releases_credit() {
        use crate::metadata_budget::MetadataBudget;
        static BUDGET: MetadataBudget = MetadataBudget::new(65536);
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/d", 0o755, 0, 0, 2).unwrap();
        insert_base_dir(b"/d/d", 0o755, 0, 0, 3).unwrap();
        ROOTFS.with(|state| {
            let mut cursor = NamespaceCursor::new_in(state, &BUDGET).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, b"/d");
            let used = BUDGET.usage().0;
            BUDGET.set_limit(used).unwrap();
            assert!(matches!(cursor.next(), Err(Errno::ENOMEM)));
            assert_eq!(BUDGET.usage().0, used);
            assert_eq!(cursor.ancestors.len(), 1);
            assert_eq!(cursor.directories, 2);
            BUDGET.set_limit(65536).unwrap();
            assert_eq!(cursor.next().unwrap().unwrap().1, b"/d/d");
            assert!(cursor.next().unwrap().is_none());
            let expected = 2 * (cursor.path.capacity()
                + cursor.ancestors.capacity() * core::mem::size_of::<(NamespaceEntries<'_>, usize)>());
            assert_eq!(BUDGET.usage().0, expected);
            drop(cursor);
            assert_eq!(BUDGET.usage().0, 0);
        });
    }

    #[test]
    fn fifo_registry_restore_refusal_publishes_no_prefix_and_can_retry_all_aliases() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_special(b"/fifo", 0o640, 7, 8, 2, S_IFIFO).unwrap();
        link(b"/fifo", b"/alias").unwrap();
        insert_base_special(b"/other", 0o600, 7, 8, 3, S_IFIFO).unwrap();
        let pipes = unsafe { crate::pipe::global_pipe_table() };
        drop(pipes.prepare_slots(2).unwrap());
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let active = pipes.count_active();
        for allocations in 0..5 {
            crate::prepared_map::fail_after_allocations(allocations);
            assert_eq!(restore_fifo_registry(), Err(Errno::ENOMEM));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
            assert_eq!(unsafe { crate::pipe::global_pipe_table() }.count_active(), active);
            let names = unsafe { crate::fifo::global_fifo_table() };
            assert_eq!(names.lookup(b"/fifo"), None);
            assert_eq!(names.lookup(b"/alias"), None);
            assert_eq!(names.lookup(b"/other"), None);
            assert_eq!(lstat(b"/fifo").unwrap().st_nlink, 2);
        }
        restore_fifo_registry().unwrap();
        let names = unsafe { crate::fifo::global_fifo_table() };
        let original = names.lookup(b"/fifo").unwrap();
        assert_eq!(names.lookup(b"/alias"), Some(original));
        assert_ne!(names.lookup(b"/other"), Some(original));
        assert_eq!(unsafe { crate::pipe::global_pipe_table() }.get(original).unwrap().fifo_name_count(), 2);
        assert_eq!(names.remove(b"/alias"), Some(original));
        unsafe { crate::pipe::global_pipe_table() }.remove_fifo_name(original);
        let retained = crate::io_buffer::IO_MEMORY.usage().0;
        crate::prepared_map::fail_after_allocations(2);
        assert_eq!(restore_fifo_registry(), Err(Errno::ENOMEM));
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, retained);
        assert_eq!(unsafe { crate::fifo::global_fifo_table() }.lookup(b"/alias"), None);
        assert_eq!(unsafe { crate::pipe::global_pipe_table() }.get(original).unwrap().fifo_name_count(), 1);
        restore_fifo_registry().unwrap();
        assert_eq!(unsafe { crate::fifo::global_fifo_table() }.lookup(b"/alias"), Some(original));
        assert_eq!(unsafe { crate::pipe::global_pipe_table() }.get(original).unwrap().fifo_name_count(), 2);
        clear_fifo_registry();
        assert_eq!(unsafe { crate::pipe::global_pipe_table() }.count_active(), active);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn fifo_namespace_walk_retains_only_depth_scratch_and_shares_restored_aliases() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let suffix = "n".repeat(200);
        for index in 0..512 {
            let directory = alloc::format!("/d{index:04}-{suffix}");
            insert_base_dir(directory.as_bytes(), 0o755, 0, 0, 2 + index * 2).unwrap();
            let file = alloc::format!("{directory}/file");
            insert_host_file(file.as_bytes(), 0, 0, 0o644, 0, 0, 3 + index * 2).unwrap();
        }
        let mut path = alloc::format!("/d0000-{suffix}").into_bytes();
        for depth in 0..40 {
            path.extend_from_slice(b"/deep");
            insert_base_dir(&path, 0o700, 0, 0, 2000 + depth).unwrap();
        }
        path.extend_from_slice(b"/fifo");
        insert_base_special(&path, 0o640, 7, 8, 3000, S_IFIFO).unwrap();
        link(&path, b"/z-alias").unwrap();
        symlink(&path, b"/link-not-followed", 0, 0).unwrap();
        ROOTFS.with(|state| {
            let mut cursor = NamespaceCursor::new(state).unwrap();
            let mut count = 0;
            let mut fifos = 0;
            let mut scratch_peak = 0;
            while let Some((_, _, inode)) = cursor.next().unwrap() {
                count += 1;
                if matches!(inode.kind, InodeKind::Special(S_IFIFO)) { fifos += 1; }
                scratch_peak = scratch_peak.max(cursor.path.capacity()
                    + cursor.ancestors.capacity() * core::mem::size_of::<(NamespaceEntries<'_>, usize)>());
            }
            assert_eq!(count, 1067);
            assert_eq!(fifos, 2);
            assert!(scratch_peak <= 16 * 1024, "namespace traversal scratch: {scratch_peak}");
        });
        for error in [Errno::EAGAIN, Errno::ENOMEM, Errno::EIO, Errno::ENOSPC] {
            let mut visited = 0;
            assert_eq!(for_each_fifo_path(|_, _, metadata| {
                visited += 1;
                assert_eq!((metadata.st_uid, metadata.st_gid, metadata.st_nlink), (7, 8, 2));
                Err(error)
            }), Err(error));
            assert_eq!(visited, 1);
        }
        restore_fifo_registry().unwrap();
        let registry = unsafe { crate::fifo::global_fifo_table() };
        let original = registry.lookup(&path).unwrap();
        assert_eq!(registry.lookup(b"/z-alias"), Some(original));
        assert_eq!(registry.lookup(b"/link-not-followed"), None);
        let pipe = unsafe { crate::pipe::global_pipe_table() }.get(original).unwrap();
        assert_eq!(pipe.fifo_name_count(), 2);
        assert_eq!(pipe.fifo_metadata().unwrap().st_nlink, 2);
    }

    #[test]
    fn fifo_namespace_walk_rejects_cycles_and_reset_can_discard_them() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        ROOTFS.with(|state| {
            let root = state.root.unwrap();
            let InodeKind::Dir(entries) = &mut state.get_mut(root).unwrap().kind else { panic!() };
            entries.try_insert(b"cycle", root).unwrap();
            let mut cursor = NamespaceCursor::new(state).unwrap();
            assert!(matches!(cursor.next(), Err(Errno::EIO)));
        });
        reset();
        ROOTFS.with(|state| assert!(state.inodes.is_empty()));
    }

    #[test]
    fn lazy_resource_limits_deduplicate_files_and_archives_without_fetching() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/first", 7, 4, 0o755, 0, 0, 2).unwrap();
        insert_base_file(b"/second", 8, 4, 0o755, 0, 0, 3).unwrap();
        set_deferred_source(b"/first", b"binaries/programs/tool.wasm", b"").unwrap();
        set_deferred_source(b"/second", b"binaries/programs/tool.wasm", b"").unwrap();
        declare_archive(9, 20).unwrap();
        set_archive_source(9, b"archives/data.zip", b"").unwrap();
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert_eq!(lazy_resource_limits(), Err(Errno::ENOMEM));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        assert_eq!(
            lazy_resource_limits().unwrap(),
            alloc::vec![
                (crate::IoBuffer::copy_from(b"archives/data.zip").unwrap(), 20),
                (crate::IoBuffer::copy_from(b"binaries/programs/tool.wasm").unwrap(), 4),
            ]
        );
        assert_eq!(
            deferred_source(b"/first").unwrap().0,
            b"binaries/programs/tool.wasm"
        );
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    /// Insert a host-backed base file AND record the address this test host
    /// serves it at, mirroring what `load_image` does from a deferred record:
    /// the file goes in, then its source is attached.
    ///
    /// Before URIs the address was implicit — the blob id WAS the address, as
    /// far as a host holding a table was concerned. It is explicit now, which
    /// is why a fixture has to state it: a deferred file nobody gave an address
    /// cannot be fetched, and that is the truth rather than an inconvenience.
    #[allow(clippy::too_many_arguments)]
    fn insert_host_file(
        path: &[u8],
        blob_id: u64,
        size: u64,
        mode: u32,
        uid: u32,
        gid: u32,
        ino: u64,
    ) -> Result<(), Errno> {
        insert_base_file(path, blob_id, size, mode, uid, gid, ino)?;
        set_deferred_source(path, &blob_uri(blob_id), b"")
    }

    /// The address this test host serves a blob at.
    ///
    /// The fixtures register it and the host resolves it, which is the whole
    /// shape of the contract now: an image says where bytes are and a host
    /// fetches from there. Derived from the id the fixtures already use so the
    /// two cannot drift, and prefixed `test:` so it is obviously not a URL
    /// anything would really fetch.
    fn blob_uri(blob_id: u64) -> alloc::vec::Vec<u8> {
        alloc::format!("test:blob/{blob_id}").into_bytes()
    }

    /// The address this test host serves a lazy ARCHIVE at.
    fn archive_uri(archive_id: u32) -> alloc::vec::Vec<u8> {
        alloc::format!("test:archive/{archive_id}").into_bytes()
    }

    /// A small in-memory byte store standing in for the host `byte_source`
    /// dispatch closure — ONE closure serving `ByteReq::Deferred` for both
    /// standalone blobs ([`blob_uri`]) and whole archives ([`archive_uri`]),
    /// mirroring the kernel's single `&mut host` capture. An address with no
    /// matching entry returns `ENOSYS` ("no backing configured for this
    /// transport op"), not a silent success. Returns the closure alongside a
    /// shared call counter (incremented only for archive fetches) so tests can
    /// assert whether an archive fetch actually happened (vs. served from the
    /// archive's `members` cache).
    /// Record `data` as the completed download of `uri` unless one is already
    /// recorded, as the host does before it serves any byte of a transfer.
    fn arrive(uri: &[u8], data: &[u8]) {
        if crate::resolved::arrival(uri).is_none() {
            crate::resolved::record_for_test(uri, data);
        }
    }

    fn make_byte_source(
        blobs: alloc::vec::Vec<(u64, alloc::vec::Vec<u8>)>,
        archives: alloc::vec::Vec<(u32, alloc::vec::Vec<u8>)>,
    ) -> (
        impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
        alloc::rc::Rc<core::cell::Cell<usize>>,
    ) {
        let calls = alloc::rc::Rc::new(core::cell::Cell::new(0usize));
        let counter = calls.clone();
        let source = move |req: ByteReq, buf: &mut [u8]| -> Result<usize, Errno> {
            match req {
                // ONE arm for what used to be two, because the host is asked
                // one question now: bytes for this address. Which kind of
                // resource it is is the image's business, not the transport's.
                ByteReq::Deferred { uri, offset, .. } => {
                    if let Some((_, data)) =
                        blobs.iter().find(|(id, _)| blob_uri(*id) == uri)
                    {
                        arrive(&uri, data);
                        let start = offset as usize;
                        if start >= data.len() {
                            return Ok(0);
                        }
                        let n = core::cmp::min(buf.len(), data.len() - start);
                        buf[..n].copy_from_slice(&data[start..start + n]);
                        return Ok(n);
                    }
                    counter.set(counter.get() + 1);
                    let (_, data) = archives
                        .iter()
                        .find(|(id, _)| archive_uri(*id) == uri)
                        .ok_or(Errno::ENOSYS)?;
                    arrive(&uri, data);
                    let start = offset as usize;
                    if start >= data.len() {
                        return Ok(0);
                    }
                    let n = core::cmp::min(buf.len(), data.len() - start);
                    buf[..n].copy_from_slice(&data[start..start + n]);
                    Ok(n)
                }
                // This fixture host serves blob and archive bytes only; a test
                // that reaches for image bytes through it is asking for a
                // capability it never installed, and ENOSYS is the truthful
                // answer (the same one a real host gives before an image source
                // is wired).
                // As the kernel does: refused bytes are forgotten, and the
                // next fetch is a new resolution.
                ByteReq::DiscardDeferred { uri } => {
                    let _ = crate::resolved::forget(&uri, 0);
                    Ok(0)
                }
                ByteReq::Image { .. } => Err(Errno::ENOSYS),
            }
        };
        (source, calls)
    }

    fn build_sample_tree() {
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/usr", 0o755, 0, 0, 2).unwrap();
        insert_base_dir(b"/usr/bin", 0o755, 0, 0, 3).unwrap();
        insert_host_file(b"/usr/bin/hello", 42, 11, 0o755, 0, 0, 4).unwrap();
        insert_base_symlink(b"/usr/bin/hi", b"hello", 0o777, 0, 0, 5).unwrap();
        insert_host_file(b"/etc-issue-blob-empty", 43, 0, 0o644, 0, 0, 6).unwrap();
    }

    /// The real tiny.zip fixture (see `zip.rs` tests for member facts): a
    /// DEFLATE member `bin/big.txt` (4096 bytes, all `b'a'`) and a STORE
    /// member `etc/small.txt` (`b"hello\n"`).
    const TINY_ZIP: &[u8] = include_bytes!("testdata/tiny.zip");

    /// Register archive `archive_id`'s manifest-authoritative `size` directly
    /// in the registry. Test-only: production registers archives from the
    /// image's own records in `load_image`.
    fn insert_archive_entry(archive_id: u32, size: u64) {
        ROOTFS.with(|state| {
            state.archives.insert(
                archive_id,
                ArchiveEntry::new(size, &archive_uri(archive_id), crate::sdef::DIGEST_NONE, b"").unwrap(),
            );
        });
    }

    /// `/lazy/f` is a `LazyMember` pointing at `bin/big.txt` (size 4096) in
    /// archive 7, whose manifest-recorded size is `TINY_ZIP.len()`.
    fn build_lazy_tree() {
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/lazy", 0o755, 0, 0, 2).unwrap();
        insert_lazy_file(
            b"/lazy/f",
            7,
            b"bin/big.txt",
            4096,
            0o644,
            0,
            0,
            3,
            b"",
            b"",
            b"",
        )
        .unwrap();
        insert_archive_entry(7, TINY_ZIP.len() as u64);
    }

    #[test]
    fn verified_archive_exec_key_is_identical_for_buffered_and_streamed_reads() {
        let _guard = TestGuard::acquire();
        build_lazy_tree();
        let (mut source, _) = make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec())]);
        let handle = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut decoded = [0; 4096];
        let mut identity = None;
        assert_eq!(read_for_exec(handle, 0, &mut decoded, &mut source, Some(&mut identity)), Ok(4096));
        assert!(identity.is_none(), "a length check alone cannot attest the archive");

        // Replace the descriptor after a length-only read warmed the cache.
        // The portable key must be earned from a fresh authenticated fetch.
        let expected = crate::sdef::digest_of(TINY_ZIP);
        set_archive_source(7, &archive_uri(7), &[1; 32]).unwrap();
        assert_eq!(read_for_exec(handle, 0, &mut decoded, &mut source, Some(&mut identity)), Err(Errno::EIO));
        assert!(identity.is_none());
        set_archive_source(7, &archive_uri(7), &expected).unwrap();
        assert_eq!(read_for_exec(handle, 0, &mut decoded, &mut source, Some(&mut identity)), Ok(4096));
        let buffered_key = identity.unwrap().cache_key();
        assert_ne!(buffered_key, crate::sdef::digest_of(&decoded));

        let mut streamed = [0; 4096];
        let mut streamed_identity = None;
        assert_eq!(read_streamed_archive_member(
            7, b"bin/big.txt", 4096, 0, &mut streamed, &mut source, Some(&mut streamed_identity),
        ), Ok(4096));
        assert_eq!(streamed, decoded);
        assert_eq!(streamed_identity.unwrap().cache_key(), buffered_key);
        assert!(release_handle(handle));
    }

    #[test]
    fn owns_path_excludes_tmpfs_scratch_and_relative() {
        assert!(owns_path(b"/usr/bin/ls"));
        assert!(owns_path(b"/"));
        assert!(owns_path(b"/etc/passwd"));
        assert!(owns_path(b"/home/maker/.fdoom.tar/savegame/doomsav0.dsg"));
        assert!(owns_path(b"/root/settings"));
        assert!(owns_path(b"/srv/site"));
        // tmpfs scratch prefixes belong to tmpfs, not rootfs.
        assert!(!owns_path(b"/tmp"));
        assert!(!owns_path(b"/tmp/x"));
        assert!(!owns_path(b"/run/php.sock"));
        // non-absolute is never a rootfs path.
        assert!(!owns_path(b"relative"));
    }

    #[test]
    fn owns_path_excludes_sysfs() {
        assert!(!owns_path(b"/sys"));
        assert!(!owns_path(b"/sys/class/drm/card0"));
        assert!(owns_path(b"/system"));
    }

    #[test]
    fn owns_path_excludes_registered_foreign_mounts() {
        let _g = TestGuard::acquire();
        // Baseline: with nothing registered, sibling `/` paths are overlay-owned.
        assert!(owns_path(b"/var/lib/kandelo-tests/runner/work/1-1.wasm"));
        assert!(owns_path(b"/mnt/data/file"));

        // `/dev/shm` is NOT one of them any more: the in-kernel tmpfs serves it,
        // so the overlay never owned it regardless of what the host registers.
        // It used to be the example here, which stopped being true the moment
        // POSIX shared memory moved in-kernel.
        assert!(!owns_path(b"/dev/shm/sem.foo"));
        assert!(crate::tmpfs::owns_path(b"/dev/shm/sem.foo"));

        // The host registers the sibling mounts that remain after dropping `/`.
        let n = set_foreign_prefixes(b"/dev/shm\0/var/lib/kandelo-tests/runner\0/mnt/data\0");
        assert_eq!(n, 3);

        // Paths at or under a foreign prefix are NOT overlay-owned: they must
        // fall through to the sibling host mount.
        assert!(!owns_path(b"/var/lib/kandelo-tests/runner"));
        assert!(!owns_path(b"/var/lib/kandelo-tests/runner/work/1-1.wasm"));
        assert!(!owns_path(b"/mnt/data/file"));

        // Siblings that share a leading path segment but are NOT under a
        // foreign mount stay overlay-owned (component-boundary match).
        assert!(owns_path(b"/var/lib/kandelo-tests/other"));
        assert!(owns_path(b"/var/lib/kandelo-tests/runner-extra")); // not `/var/lib/kandelo-tests/runner/...`
        assert!(owns_path(b"/mnt/datastore")); // not `/mnt/data/...`
        assert!(owns_path(b"/usr/bin/ls"));
        assert!(owns_path(b"/"));

        // A fresh (empty) registration restores the greedy default.
        assert_eq!(set_foreign_prefixes(b""), 0);
        assert!(owns_path(b"/var/lib/kandelo-tests/runner/work/1-1.wasm"));
    }

    #[test]
    fn set_foreign_prefixes_ignores_root_relative_and_dedupes() {
        let _g = TestGuard::acquire();
        // `/` (the overlay's own root) and non-absolute / empty entries are
        // dropped; trailing slashes trimmed; duplicates collapsed.
        let n = set_foreign_prefixes(b"/\0\0relative\0/dev/shm/\0/dev/shm\0");
        assert_eq!(n, 1);
        assert!(!owns_path(b"/dev/shm/x"));
        assert!(owns_path(b"/")); // root is never foreign
    }

    #[test]
    fn a_host_directory_needs_a_canonical_mount_point_the_guest_can_reach() {
        let _g = TestGuard::acquire();
        let list = |paths: &[&str]| {
            let mut list = Vec::new();
            for (handle, path) in paths.iter().enumerate() {
                list.extend_from_slice(&(handle as i64).to_le_bytes());
                list.extend_from_slice(path.as_bytes());
                list.push(0);
            }
            list
        };
        let refused: [&[&str]; 9] = [
            &["relative"], &[""], &["/a/"], &["//a"], &["/a/../b"], &["/a/."], &["/a", "/b", "/a"],
            &["/tmp/below"], &["/run"],
        ];
        for paths in refused {
            assert_eq!(mount_host_directories(&list(paths)), Err(Errno::EINVAL), "{paths:?}");
        }
        let mut cut = list(&["/a"]);
        cut.pop();
        assert_eq!(mount_host_directories(&cut), Err(Errno::EINVAL));
        assert!(owns_path(b"/a"));
        // A host may serve /tmp, and then what is mounted below it is reached.
        assert_eq!(mount_host_directories(&list(&["/", "/tmp", "/tmp/below", "/a"])), Ok(4));
        assert!(!owns_path(b"/a/file") && owns_path(b"/"));
        assert_eq!(mount_host_directories(b""), Ok(0));
        assert!(owns_path(b"/a/file"));
        // Other tests start their walks at this root.
        assert_eq!(mount_host_directories(&list(&["/"])), Ok(1));
    }

    #[test]
    fn registering_a_foreign_prefix_creates_its_parent_directories() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/usr", 0o755, 0, 0, 2).unwrap();

        // `/usr/local` and `/usr/local/lib` are missing from the image; the
        // mount point `/usr/local/lib/kandelo` itself belongs to the foreign
        // filesystem and must NOT be created.
        assert_eq!(set_foreign_prefixes(b"/usr/local/lib/kandelo\0"), 1);

        assert!(is_dir(b"/usr/local"));
        assert!(is_dir(b"/usr/local/lib"));
        assert_eq!(lstat(b"/usr/local").unwrap().st_mode & 0o7777, 0o755);
        assert_eq!(lstat(b"/usr/local").unwrap().st_uid, 0);
        assert!(lstat(b"/usr/local/lib/kandelo").is_err());

        // And the created parents are walkable, which is the point: without
        // them the kernel's per-component search cannot reach the mount.
        assert!(!owns_path(b"/usr/local/lib/kandelo/x"));
    }

    #[test]
    fn foreign_mount_parents_are_idempotent_and_top_level_is_a_no_op() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();

        // A mount directly under `/` has no ancestor to synthesise.
        assert_eq!(set_foreign_prefixes(b"/dev\0"), 1);
        assert_eq!(ensure_foreign_mount_parents(), 0);

        // Re-registering an already-satisfied prefix creates nothing more.
        assert_eq!(set_foreign_prefixes(b"/a/b/c\0"), 1);
        assert!(is_dir(b"/a/b"));
        assert_eq!(ensure_foreign_mount_parents(), 0);
    }

    #[test]
    fn foreign_mount_parents_follow_a_symlinked_component() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/opt", 0o755, 0, 0, 2).unwrap();
        insert_base_dir(b"/opt/local", 0o755, 0, 0, 3).unwrap();
        insert_base_symlink(b"/usr", b"/opt", 0o777, 0, 0, 4).unwrap();

        assert_eq!(set_foreign_prefixes(b"/usr/local/lib/kandelo\0"), 1);

        // `/usr` resolved to `/opt`, so the synthesised `lib` lands under the
        // real directory rather than as a sibling of the symlink.
        assert!(is_dir(b"/opt/local/lib"));
        assert!(lstat(b"/usr/local").is_err()); // still only reachable via the link
    }

    #[test]
    fn foreign_mount_parents_stop_at_a_non_directory_rather_than_hide_it() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/usr", 0, 0, 0o644, 0, 0, 2).unwrap();

        assert_eq!(set_foreign_prefixes(b"/usr/local/lib/kandelo\0"), 1);

        // The image says `/usr` is a regular file. That conflict stays visible:
        // the file is untouched and no directory is invented over it.
        assert_eq!(lstat(b"/usr").unwrap().st_mode & S_IFMT, S_IFREG);
        assert!(lstat(b"/usr/local").is_err());
    }

    #[test]
    fn claims_path_gated_on_enable() {
        let _g = TestGuard::acquire();
        assert!(!claims_path(b"/usr/bin/ls"));
        set_enabled(true);
        assert!(claims_path(b"/usr/bin/ls"));
        assert!(!claims_path(b"/tmp/x")); // still tmpfs's
    }

    #[test]
    fn lstat_reports_kind_mode_and_size() {
        let _g = TestGuard::acquire();
        build_sample_tree();

        let d = lstat(b"/usr/bin").unwrap();
        assert_eq!(d.st_mode & S_IFMT, S_IFDIR);
        assert_eq!(d.st_mode & 0o7777, 0o755);

        let f = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!(f.st_mode & S_IFMT, S_IFREG);
        assert_eq!(f.st_size, 11);
        assert_eq!(f.st_mode & 0o7777, 0o755);
        assert_eq!(f.st_dev, ROOTFS_DEV);
        assert_eq!(f.st_ino, 4);

        let l = lstat(b"/usr/bin/hi").unwrap();
        assert_eq!(l.st_mode & S_IFMT, S_IFLNK);
        assert_eq!(l.st_size, 5); // "hello"

        assert_eq!(lstat(b"/nope").unwrap_err(), Errno::ENOENT);
        assert_eq!(lstat(b"/usr/bin/hello/x").unwrap_err(), Errno::ENOTDIR);
    }

    #[test]
    fn readlink_returns_target() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let mut buf = [0u8; 64];
        let n = readlink(b"/usr/bin/hi", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"hello");
        assert_eq!(readlink(b"/usr/bin/hello", &mut buf).unwrap_err(), Errno::EINVAL);
    }

    #[test]
    fn open_read_base_file_through_blob_callback() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());

        let h = open(b"/usr/bin/hello", O_RDONLY, 0, 0, 0).unwrap();
        assert!(is_rootfs_file_handle(h));
        assert!(!crate::tmpfs::is_tmpfs_file_handle(h));
        assert!(!crate::tmpfs::is_tmpfs_dir_handle(h));

        assert_eq!(size(h).unwrap(), 11);
        let st = fstat(h).unwrap();
        assert_eq!(st.st_ino, 4);

        let mut buf = [0u8; 5];
        assert_eq!(read(h, 0, &mut buf, &mut blob).unwrap(), 5);
        assert_eq!(&buf, b"hello");

        let mut buf2 = [0u8; 32];
        assert_eq!(read(h, 6, &mut buf2, &mut blob).unwrap(), 5); // "world" (clamped to size 11)
        assert_eq!(&buf2[..5], b"world");

        // Read at/after EOF returns 0.
        assert_eq!(read(h, 11, &mut buf2, &mut blob).unwrap(), 0);

        assert!(release_handle(h));
    }

    #[test]
    fn empty_base_file_reads_zero_without_touching_blob() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // A reader that would panic if called proves the EOF clamp short-circuits.
        let mut blob = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> {
            panic!("the byte source must not be called for an empty file");
        };
        let h = open(b"/etc-issue-blob-empty", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(read(h, 0, &mut buf, &mut blob).unwrap(), 0);
        assert!(release_handle(h));
    }

    #[test]
    fn open_directory_is_eisdir() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        assert_eq!(open(b"/usr/bin", O_RDONLY, 0, 0, 0).unwrap_err(), Errno::EISDIR);
    }

    #[test]
    fn cow_write_materializes_base_then_overwrites() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        // O_RDWR == 2.
        let h = open(b"/usr/bin/hello", 2, 0, 0, 0).unwrap();
        // Overwrite "world" -> "there".
        assert_eq!(write(h, 6, b"there", &mut blob).unwrap(), 5);
        // A reader that panics proves post-COW reads never touch the host.
        let mut panic_blob = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> {
            panic!("post-COW read must be served from the overlay");
        };
        let mut buf = [0u8; 16];
        let n = read(h, 0, &mut buf, &mut panic_blob).unwrap();
        assert_eq!(&buf[..n], b"hello there");
        assert_eq!(lstat(b"/usr/bin/hello").unwrap().st_size, 11);
        assert!(release_handle(h));
    }

    #[test]
    fn cow_write_past_eof_zero_fills() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        let h = open(b"/usr/bin/hello", 2, 0, 0, 0).unwrap();
        assert_eq!(write(h, 13, b"X", &mut blob).unwrap(), 1);
        let mut buf = [0u8; 32];
        let n = read(h, 0, &mut buf, &mut blob).unwrap();
        assert_eq!(n, 14);
        assert_eq!(&buf[..11], b"hello world");
        assert_eq!(&buf[11..13], &[0u8, 0u8]); // zero-fill gap
        assert_eq!(buf[13], b'X');
        assert!(release_handle(h));
    }

    #[test]
    fn write_clears_setuid_bit() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/suid", 7, 3, 0o4755, 0, 0, 2).unwrap();
        let (mut blob, _) = make_byte_source(alloc::vec![(7u64, b"abc".to_vec())], alloc::vec::Vec::new());
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o4755);
        let h = open(b"/suid", 2, 0, 0, 0).unwrap();
        write(h, 0, b"Z", &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o0755);
        release_handle(h);
    }

    /// An image carrying one setuid-root deferred file, with `digest` declared
    /// or not.
    fn setuid_deferred_image(digest: &[u8]) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        image.deferred(ImageBuilder::ROOT, b"sudo", 0o6755, 4_242, b"https://example.invalid/sudo.wasm", digest);
        image.finish()
    }

    /// An image with the exchange agent whose root holds the given entries:
    /// `true` for a directory, `false` for an empty regular file.
    fn image_with_exchange_agent(entries: &[(&[u8], bool)]) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        let mut parent = ImageBuilder::ROOT;
        for name in [&b"usr"[..], b"libexec", b"kandelo"] {
            parent = image.mkdir(parent, name, 0o755);
        }
        image.file(parent, b"exchange-agent", 0o755, b"");
        for (name, is_dir) in entries {
            if *is_dir {
                image.mkdir(ImageBuilder::ROOT, name, 0o755);
            } else {
                image.file(ImageBuilder::ROOT, name, 0o644, b"");
            }
        }
        image.finish()
    }

    #[test]
    fn composition_load_preserves_the_image_namespace_without_runtime_mount_points() {
        let _guard = TestGuard::acquire();
        let image = ImageBuilder::new().finish();
        load_image_for_composition(image.len() as u64, image_host(&image)).unwrap();
        assert_eq!(lstat(b"/run").err(), Some(Errno::ENOENT));
        load_image(image.len() as u64, image_host(&image)).unwrap();
        // Without the exchange agent the image asks for no exchange mount.
        assert_eq!(lstat(b"/run").err(), Some(Errno::ENOENT));
        assert!(!crate::exchange::is_mounted());
        assert_eq!(crate::tmpfs::mount_prefix(b"/run/kandelo/exchange/inbox"), Some(&b"/run"[..]));
        assert!(crate::tmpfs::mounts().all(|(prefix, _, _)| prefix != crate::exchange::MOUNT_PATH));
    }

    #[test]
    fn an_image_without_run_or_the_exchange_agent_boots_with_the_runtime_mount() {
        let _guard = TestGuard::acquire();
        struct RestoreTmpfs(bool);
        impl Drop for RestoreTmpfs {
            fn drop(&mut self) { crate::tmpfs::set_enabled(self.0); }
        }
        let _restore = RestoreTmpfs(crate::tmpfs::set_enabled(true));
        let image = ImageBuilder::new().finish();
        load_image(image.len() as u64, image_host(&image)).unwrap();
        assert_eq!(lstat(b"/run").err(), Some(Errno::ENOENT));
        assert!(!crate::exchange::is_mounted());
    }

    #[test]
    fn loading_an_image_creates_the_kernel_mount_points() {
        let _guard = TestGuard::acquire();
        // An image with the agent and no /run at all still gets the exchange
        // mount point, as an init system creates its runtime mount points at
        // boot.
        let image = image_with_exchange_agent(&[]);
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert!(crate::exchange::is_mounted());
        for path in [&b"/run"[..], b"/run/kandelo", b"/run/kandelo/exchange"] {
            let st = lstat(path).unwrap();
            assert_eq!(st.st_mode, S_IFDIR | 0o755, "{}", core::str::from_utf8(path).unwrap());
            assert_eq!((st.st_uid, st.st_gid), (0, 0));
        }
        // An image that already has /run keeps it.
        let image = image_with_exchange_agent(&[(b"run", true)]);
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(lstat(b"/run/kandelo/exchange").unwrap().st_mode & S_IFMT, S_IFDIR);
    }

    #[test]
    fn runtime_mount_keeps_image_directory_metadata_but_not_run_files() {
        let _guard = TestGuard::acquire();
        struct RestoreTmpfs(bool);
        impl Drop for RestoreTmpfs {
            fn drop(&mut self) { crate::tmpfs::set_enabled(self.0); }
        }
        let image = image_with_exchange_agent(&[]);
        load_image_for_composition(image.len() as u64, image_host(&image)).unwrap();
        mkdir(b"/run", 0o755, 0, 0).unwrap();
        mkdir(b"/run/image-layout", 0o710, 1234, 5678).unwrap();
        mkdir(b"/run/image-layout/nested", 0o700, 1234, 5678).unwrap();
        mkdir(b"/run/kandelo", 0o755, 0, 0).unwrap();
        mkdir(b"/run/kandelo/exchange", 0o777, 2000, 2000).unwrap();
        mkdir(b"/run/kandelo/exchange/work", 0o777, 2000, 2000).unwrap();
        write_file_at(b"/run/image-layout/stale.pid", 0, b"123", 0o600, true, &mut no_bytes()).unwrap();
        symlink(b"stale.pid", b"/run/image-layout/stale-link", 0, 0).unwrap();
        let _restore = RestoreTmpfs(crate::tmpfs::set_enabled(true));
        ensure_kernel_mount_points().unwrap();
        let directory = crate::tmpfs::lstat(b"/run/image-layout").unwrap();
        assert_eq!((directory.st_uid, directory.st_gid, directory.st_mode & 0o7777), (1234, 5678, 0o710));
        assert_eq!(crate::tmpfs::lstat(b"/run/image-layout/nested").unwrap().st_mode & 0o7777, 0o700);
        assert_eq!(crate::tmpfs::lstat(b"/run/image-layout/stale.pid").unwrap_err(), Errno::ENOENT);
        assert_eq!(crate::tmpfs::lstat(b"/run/image-layout/stale-link").unwrap_err(), Errno::ENOENT);
        let work = crate::tmpfs::lstat(b"/run/kandelo/exchange/work").unwrap();
        assert_eq!((work.st_uid, work.st_gid, work.st_mode & 0o7777), (0, crate::exchange::EXCHANGE_GID, 0o750));
        let exchange = crate::tmpfs::lstat(b"/run/kandelo/exchange").unwrap();
        assert_eq!((exchange.st_uid, exchange.st_gid, exchange.st_mode & 0o7777), (0, 0, 0o755));
        let handle = crate::tmpfs::opendir(b"/run/kandelo").unwrap();
        let mut name = [0; 256];
        let mut saw_exchange = false;
        while let Some((_, _, length)) = crate::tmpfs::readdir(handle, &mut name).unwrap() {
            saw_exchange |= &name[..length] == b"exchange";
        }
        crate::tmpfs::closedir(handle).unwrap();
        assert!(saw_exchange, "nested mount points remain visible in their parent");
        // Boot initialization does not rewrite the image's authored contents.
        assert_eq!(lstat(b"/run/image-layout/stale.pid").unwrap().st_size, 3);
        crate::tmpfs::remove_tree(b"/run/image-layout").unwrap();
    }

    #[test]
    fn an_image_with_a_file_where_a_mount_point_belongs_fails_to_load() {
        let _guard = TestGuard::acquire();
        // A regular file at /run: nothing can be mounted beneath it, and
        // booting anyway would leave the exchange mount unreachable.
        let image = image_with_exchange_agent(&[(b"run", false)]);
        assert_eq!(
            load_image(image.len() as u64, image_host(&image)),
            Err(Errno::ENOTDIR)
        );
    }

    #[test]
    fn reopened_kifs_seeds_runtime_directory_permissions() {
        let _guard = TestGuard::acquire();
        struct RestoreTmpfs(bool);
        impl Drop for RestoreTmpfs {
            fn drop(&mut self) { crate::tmpfs::set_enabled(self.0); }
        }

        let image = image_with_exchange_agent(&[]);
        load_image_for_composition(image.len() as u64, image_host(&image)).unwrap();
        mkdir(b"/run", 0o755, 0, 0).unwrap();
        let directory = b"/run/kifs-runtime-layout";
        let file = b"/run/kifs-runtime-layout/stale.pid";
        mkdir(directory, 0o710, 1234, 5678).unwrap();
        write_file_at(file, 0, b"123", 0o600, true, &mut no_bytes()).unwrap();
        let volume = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let identity = [21; 32];
        stage_kifs_v3(
            volume.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS, identity, no_bytes(),
        ).unwrap();
        let checkpoint = volume.0.lock().clone();

        let _restore = RestoreTmpfs(crate::tmpfs::set_enabled(true));
        for journaled in [false, true] {
            reset();
            crate::exchange::set_mounted(false);
            let volume = SharedJournalStorage(Arc::new(Mutex::new(checkpoint.clone())));
            if journaled {
                let redo = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
                create_journal(&volume, &redo, identity);
                mount_kifs_v3_journaled(
                    Box::new(volume), Box::new(redo), identity, false,
                ).unwrap();
            } else {
                mount_kifs_v3(Box::new(volume), identity).unwrap();
            }
            assert!(crate::exchange::is_mounted());
            let stat = crate::tmpfs::lstat(directory).unwrap();
            assert_eq!((stat.st_uid, stat.st_gid, stat.st_mode & 0o7777), (1234, 5678, 0o710));
            assert_eq!(crate::tmpfs::lstat(file).unwrap_err(), Errno::ENOENT);
            assert_eq!(lstat(file).unwrap().st_size, 3);
            crate::tmpfs::remove_tree(directory).unwrap();
        }
    }

    #[test]
    fn setid_is_demoted_on_deferred_bytes_nothing_can_verify() {
        let _guard = TestGuard::acquire();
        // The rule: "the setuid bit is not honoured on unverified bytes". A
        // deferred setuid-root binary fetched by URL with its LENGTH
        // as the only check is bytes of the right size from wherever the host
        // got them, executing as root inside the guest.
        let image = setuid_deferred_image(b"");
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(
            lstat(b"/sudo").expect("stat").st_mode & 0o7777,
            0o0755,
            "no digest, so not root and not the group either",
        );
        // Demoted, not refused: the file is still there, still deferred, still
        // its real size. Refusing would make every image predating digests
        // unbootable, and the truthful statement is not "these bytes are wrong".
        assert_eq!(lstat(b"/sudo").expect("stat").st_size, 4_242);
        assert!(lazy_info(b"/sudo").expect("described").0);
    }

    #[test]
    fn setid_survives_when_the_image_says_what_the_bytes_must_be() {
        let _guard = TestGuard::acquire();
        // The control, and the reason the demotion above is about
        // VERIFIABILITY rather than about being deferred. Without this the
        // demotion could be stripping set-ID from every lazy file and the test
        // above would read the same.
        let image = setuid_deferred_image(&[0x5Au8; crate::sdef::DIGEST_LEN]);
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(
            lstat(b"/sudo").expect("stat").st_mode & 0o7777,
            0o6755,
            "a declared digest keeps the bits: these bytes can be checked",
        );
    }

    /// An image carrying one setgid lazy-archive member, its archive's digest
    /// declared or not, and no digest of the member's own: the shape the shell
    /// image's `/usr/bin/nethack` takes.
    fn setgid_archive_member_image(archive_digest: &[u8]) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        image.archive(3, 4_096, b"nethack.zip", archive_digest, b"");
        let member = image.member(ImageBuilder::ROOT, b"nethack", 0o2755, 2_048, 3, b"bin/nethack", b"");
        image.owner(member, 0, 60);
        image.finish()
    }

    #[test]
    fn setid_survives_on_a_member_of_an_archive_the_image_can_verify() {
        let _guard = TestGuard::acquire();
        // The member declares no digest of its own; its archive does, and
        // `ensure_archive_member` refuses archive bytes that fail it before any
        // member is extracted. That verifies the member's bytes too.
        let image = setgid_archive_member_image(&[0x5Au8; crate::sdef::DIGEST_LEN]);
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        let st = lstat(b"/nethack").expect("stat");
        assert_eq!(st.st_mode & 0o7777, 0o2755, "the archive's digest vouches for the member");
        assert_eq!((st.st_uid, st.st_gid), (0, 60));
    }

    #[test]
    fn setid_is_demoted_on_a_member_of_an_archive_nothing_can_verify() {
        let _guard = TestGuard::acquire();
        // The control: neither the member nor its archive names a digest, so
        // the archive digest above is what kept the bits.
        let image = setgid_archive_member_image(b"");
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(lstat(b"/nethack").expect("stat").st_mode & 0o7777, 0o0755);
        assert_eq!(lstat(b"/nethack").expect("stat").st_size, 2_048);
    }

    #[test]
    fn setid_clears_only_on_real_modification_and_respects_group_exec() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/suid", 7, 3, 0o6755, 0, 0, 2).unwrap();
        // Declared WITH a digest, so materializing it verifies and the set-ID
        // bits survive the fetch. Without one they are demoted on arrival (the
        // test above), which would mask the modification behaviour this test is
        // named for. The address is the blob's, because under URI relay a
        // deferred file with no address is EIO before any digest is consulted.
        set_deferred_source(b"/suid", &blob_uri(7), &crate::sdef::digest_of(b"abc"))
            .expect("declare it");
        let (mut blob, _) =
            make_byte_source(alloc::vec![(7u64, b"abc".to_vec())], alloc::vec::Vec::new());
        let h = open(b"/suid", 2, 0, 0, 0).unwrap();

        // A zero-length write is not a modification: both bits survive.
        write(h, 0, b"", &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o6755);

        // A real write clears set-user-ID, and set-group-ID too because the
        // file is group-executable.
        write(h, 0, b"Z", &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o0755);

        // Truncating to the size it already has changes nothing, so the bits
        // stay; a real shrink clears them.
        chmod(b"/suid", 0o6755).unwrap();
        let len = size(h).unwrap();
        truncate_handle(h, len, &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o6755);
        truncate_handle(h, 0, &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o0755);

        // Set-group-ID on a file the GROUP CANNOT EXECUTE is not a
        // privilege the write invalidates, so it survives while set-user-ID
        // goes. This is the `S_IXGRP` branch, which no test reached before.
        chmod(b"/suid", 0o6745).unwrap();
        write(h, 0, b"Y", &mut blob).unwrap();
        assert_eq!(lstat(b"/suid").unwrap().st_mode & 0o7777, 0o2745);

        release_handle(h);
    }

    /// A retry after `EAGAIN` must not write its bytes into a file that
    /// replaced the one it was fetching for.
    ///
    /// This is the kernel-model form of a danger the TypeScript filesystem
    /// guards with an inode compare-and-swap. There, materialization `await`s a
    /// fetch, so a peer can unlink and recreate the path inside that window.
    /// Here there is no window: the byte source answers or returns `EAGAIN`,
    /// the call unwinds, and the guest retries. The risk moves to the retry —
    /// between the two attempts the tree really can change.
    ///
    /// What keeps it correct is POSIX rather than a protocol: the open handle
    /// pins its inode, so `unlink` detaches the NAME while the handle keeps the
    /// FILE, and a replacement created at that name is a different inode. The
    /// retry therefore serves the file the handle still refers to.
    #[test]
    fn a_retry_after_eagain_serves_the_handle_not_the_replacement() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/f", 21, 8, 0o644, 0, 0, 2).unwrap();

        // EAGAIN on the first call, the real bytes on every call after it.
        let calls = alloc::rc::Rc::new(core::cell::Cell::new(0usize));
        let seen = calls.clone();
        let mut source = move |req: ByteReq, dst: &mut [u8]| -> Result<usize, Errno> {
            seen.set(seen.get() + 1);
            if seen.get() == 1 {
                return Err(Errno::EAGAIN);
            }
            let ByteReq::Deferred { offset, .. } = req else {
                return Err(Errno::EIO);
            };
            let data = b"ORIGINAL";
            let start = offset as usize;
            if start >= data.len() {
                return Ok(0);
            }
            let n = core::cmp::min(dst.len(), data.len() - start);
            dst[..n].copy_from_slice(&data[start..start + n]);
            Ok(n)
        };

        let h = open(b"/f", 2, 0, 0, 0).unwrap();
        let mut buf = [0u8; 16];
        // First attempt: the bytes are not ready.
        assert_eq!(read(h, 0, &mut buf, &mut source).unwrap_err(), Errno::EAGAIN);

        // Between the attempts the tree changes underneath, exactly as another
        // process would change it.
        unlink(b"/f").unwrap();
        let replacement = open(b"/f", O_CREAT | 2, 0o644, 0, 0).unwrap();
        write(replacement, 0, b"REPLACED", &mut source).unwrap();

        // The retry serves the handle's file, not the new name-holder.
        let n = read(h, 0, &mut buf, &mut source).unwrap();
        assert_eq!(&buf[..n], b"ORIGINAL");

        // And the replacement is untouched by the fetch that was in flight.
        let mut other = [0u8; 16];
        let m = read(replacement, 0, &mut other, &mut source).unwrap();
        assert_eq!(&other[..m], b"REPLACED");

        assert!(release_handle(h));
        assert!(release_handle(replacement));
    }

    #[test]
    fn otrunc_discards_base_without_reading_blob() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // O_WRONLY|O_TRUNC == 1|0o1000; blob reader must not be called.
        let mut panic_blob = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> {
            panic!("O_TRUNC must not read base bytes");
        };
        let h = open(b"/usr/bin/hello", 1 | O_TRUNC, 0, 0, 0).unwrap();
        assert_eq!(size(h).unwrap(), 0);
        assert_eq!(write(h, 0, b"new", &mut panic_blob).unwrap(), 3);
        let mut buf = [0u8; 8];
        assert_eq!(read(h, 0, &mut buf, &mut panic_blob).unwrap(), 3);
        assert_eq!(&buf[..3], b"new");
        release_handle(h);
    }

    #[test]
    fn create_new_file_under_dir() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![], alloc::vec::Vec::new());
        // O_CREAT|O_WRONLY == 0o100|1.
        let h = open(b"/usr/bin/fresh", O_CREAT | 1, 0o644, 7, 8).unwrap();
        assert_eq!(write(h, 0, b"data", &mut blob).unwrap(), 4);
        release_handle(h);
        let st = lstat(b"/usr/bin/fresh").unwrap();
        assert_eq!(st.st_mode & S_IFMT, S_IFREG);
        assert_eq!(st.st_mode & 0o7777, 0o644);
        assert_eq!(st.st_uid, 7);
        assert_eq!(st.st_gid, 8);
        assert_eq!(st.st_size, 4);
        // O_CREAT|O_EXCL on the now-existing file fails.
        assert_eq!(
            open(b"/usr/bin/fresh", O_CREAT | O_EXCL | 1, 0o644, 0, 0).unwrap_err(),
            Errno::EEXIST
        );
    }

    #[test]
    fn truncate_grow_and_shrink() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        let h = open(b"/usr/bin/hello", 2, 0, 0, 0).unwrap();
        // Shrink to 5.
        truncate_handle(h, 5, &mut blob).unwrap();
        assert_eq!(size(h).unwrap(), 5);
        // Grow to 8 (zero-filled).
        truncate_handle(h, 8, &mut blob).unwrap();
        let mut buf = [0u8; 16];
        let n = read(h, 0, &mut buf, &mut blob).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(&buf[5..8], &[0u8, 0u8, 0u8]);
        release_handle(h);
    }

    #[test]
    fn create_missing_without_ocreat_is_enoent() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        assert_eq!(open(b"/usr/bin/nope", 1, 0, 0, 0).unwrap_err(), Errno::ENOENT);
    }

    #[test]
    fn mkdir_rmdir_lifecycle() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        mkdir(b"/usr/lib", 0o755, 0, 0).unwrap();
        assert!(is_dir(b"/usr/lib"));
        assert_eq!(mkdir(b"/usr/lib", 0o755, 0, 0).unwrap_err(), Errno::EEXIST);
        // The parent's link count reflects each subdir's `..`.
        let usr = lstat(b"/usr").unwrap();
        assert_eq!(usr.st_nlink, 4); // 2 (self + `.`) + 2 subdirs (bin, lib)
        rmdir(b"/usr/lib").unwrap();
        assert_eq!(lstat(b"/usr/lib").unwrap_err(), Errno::ENOENT);
        assert_eq!(rmdir(b"/usr/bin").unwrap_err(), Errno::ENOTEMPTY);
        assert_eq!(rmdir(b"/").unwrap_err(), Errno::EBUSY);
    }

    #[test]
    fn transient_rootfs_stamps_namespace_mutations() {
        let _guard = TestGuard::acquire();
        build_sample_tree();
        let times = |path: &[u8]| {
            let stat = lstat(path).unwrap();
            (stat.st_mtime_sec, stat.st_mtime_nsec, stat.st_ctime_sec, stat.st_ctime_nsec)
        };

        set_now(2_000, 1);
        mkdir(b"/usr/lib", 0o755, 0, 0).unwrap();
        assert_eq!(times(b"/usr"), (2_000, 1, 2_000, 1));
        set_now(2_001, 2);
        assert_eq!(mkdir(b"/usr/lib", 0o755, 0, 0), Err(Errno::EEXIST));
        assert_eq!(times(b"/usr"), (2_000, 1, 2_000, 1));

        let handle = open(b"/usr/lib/file", O_CREAT | O_RDWR, 0o644, 0, 0).unwrap();
        release_handle(handle);
        assert_eq!(times(b"/usr/lib"), (2_001, 2, 2_001, 2));

        set_now(2_002, 3);
        link(b"/usr/lib/file", b"/usr/alias").unwrap();
        assert_eq!(times(b"/usr"), (2_002, 3, 2_002, 3));
        assert_eq!(times(b"/usr/lib/file"), (2_001, 2, 2_002, 3));

        set_now(2_003, 4);
        rename(b"/usr/alias", b"/usr/lib/moved").unwrap();
        assert_eq!(times(b"/usr"), (2_003, 4, 2_003, 4));
        assert_eq!(times(b"/usr/lib"), (2_003, 4, 2_003, 4));
        assert_eq!(times(b"/usr/lib/file"), (2_001, 2, 2_003, 4));

        set_now(2_004, 5);
        unlink(b"/usr/lib/moved").unwrap();
        assert_eq!(times(b"/usr/lib"), (2_004, 5, 2_004, 5));
        assert_eq!(times(b"/usr/lib/file"), (2_001, 2, 2_004, 5));
        unlink(b"/usr/lib/file").unwrap();

        set_now(2_005, 6);
        rmdir(b"/usr/lib").unwrap();
        assert_eq!(times(b"/usr"), (2_005, 6, 2_005, 6));
    }

    #[test]
    fn unlink_base_and_created_files() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // Unlink a base file: the entry disappears (bytes stay in the host).
        unlink(b"/usr/bin/hello").unwrap();
        assert_eq!(lstat(b"/usr/bin/hello").unwrap_err(), Errno::ENOENT);
        assert_eq!(unlink(b"/usr/bin/hello").unwrap_err(), Errno::ENOENT);
        // Unlinking a directory is EISDIR (use rmdir).
        assert_eq!(unlink(b"/usr/bin").unwrap_err(), Errno::EISDIR);
    }

    #[test]
    fn unlink_while_open_defers_free() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        let h = open(b"/usr/bin/hello", O_RDONLY, 0, 0, 0).unwrap();
        unlink(b"/usr/bin/hello").unwrap();
        // Name is gone, but the open handle still reads (unlink-while-open).
        assert_eq!(lstat(b"/usr/bin/hello").unwrap_err(), Errno::ENOENT);
        let mut buf = [0u8; 5];
        assert_eq!(read(h, 0, &mut buf, &mut blob).unwrap(), 5);
        assert_eq!(&buf, b"hello");
        assert!(release_handle(h)); // frees now
        assert!(!handle_is_live(h));
    }

    #[test]
    fn rename_moves_and_replaces() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // Move a file to a new name in another dir.
        mkdir(b"/opt", 0o755, 0, 0).unwrap();
        rename(b"/usr/bin/hello", b"/opt/hello").unwrap();
        assert_eq!(lstat(b"/usr/bin/hello").unwrap_err(), Errno::ENOENT);
        assert_eq!(lstat(b"/opt/hello").unwrap().st_size, 11);
        // Replace an existing regular destination atomically.
        insert_host_file(b"/opt/other", 44, 3, 0o644, 0, 0, 20).unwrap();
        rename(b"/opt/hello", b"/opt/other").unwrap();
        assert_eq!(lstat(b"/opt/other").unwrap().st_size, 11);
        // Directory-into-own-subtree is EINVAL.
        assert_eq!(rename(b"/opt", b"/opt/sub").unwrap_err(), Errno::EINVAL);
        assert_eq!(rename(b"/opt/", b"/opt/sub").unwrap_err(), Errno::EINVAL);
        assert_eq!(rename(b"/opt", b"/opt//sub").unwrap_err(), Errno::EINVAL);
        assert_eq!(rename(b"/opt/other", b"/opt/other/child"), Err(Errno::ENOTDIR));
    }

    /// `rename`'s doc comment promises four POSIX guarantees about the
    /// destination; `rename_moves_and_replaces` asserted one of them (an
    /// existing regular file is replaced) plus the own-subtree EINVAL. These
    /// are the other three, each a distinct branch in the implementation, plus
    /// the case that makes ENOTEMPTY meaningful: a directory MAY replace an
    /// empty directory.
    #[test]
    fn rename_enforces_destination_type_and_emptiness() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        mkdir(b"/opt", 0o755, 0, 0).unwrap();

        // A directory cannot replace a non-directory.
        assert_eq!(
            rename(b"/opt", b"/usr/bin/hello").unwrap_err(),
            Errno::ENOTDIR
        );
        // A non-directory cannot replace a directory.
        assert_eq!(rename(b"/usr/bin/hello", b"/opt").unwrap_err(), Errno::EISDIR);

        // A directory cannot replace a NON-EMPTY directory: `/usr/bin` still
        // holds `hello`, because both renames above failed.
        mkdir(b"/src", 0o755, 0, 0).unwrap();
        assert_eq!(rename(b"/src", b"/usr/bin").unwrap_err(), Errno::ENOTEMPTY);

        // ...but it may replace an empty one, which is what makes the check
        // above a check on emptiness rather than on being a directory.
        mkdir(b"/empty", 0o755, 0, 0).unwrap();
        rename(b"/src", b"/empty").unwrap();
        assert!(is_dir(b"/empty"));
        assert_eq!(lstat(b"/src").unwrap_err(), Errno::ENOENT);
    }

    #[test]
    fn hard_link_shares_inode() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        link(b"/usr/bin/hello", b"/usr/bin/hello2").unwrap();
        let a = lstat(b"/usr/bin/hello").unwrap();
        let b = lstat(b"/usr/bin/hello2").unwrap();
        assert_eq!(a.st_ino, b.st_ino);
        assert_eq!(a.st_nlink, 2);
        // Removing one name leaves the other.
        unlink(b"/usr/bin/hello").unwrap();
        assert_eq!(lstat(b"/usr/bin/hello2").unwrap().st_nlink, 1);
        // No hard links to directories.
        assert_eq!(link(b"/usr/bin", b"/bin2").unwrap_err(), Errno::EPERM);
    }

    #[test]
    fn rename_replacing_one_hard_link_preserves_other_links() {
        let _guard = TestGuard::acquire();
        build_sample_tree();
        insert_host_file(b"/replace", 44, 3, 0o644, 0, 0, 20).unwrap();
        link(b"/replace", b"/survivor").unwrap();
        let replaced_ino = lstat(b"/survivor").unwrap().st_ino;
        rename(b"/usr/bin/hello", b"/replace").unwrap();
        assert_eq!(lstat(b"/survivor").unwrap().st_ino, replaced_ino);
        assert_eq!(lstat(b"/survivor").unwrap().st_nlink, 1);
        assert_ne!(lstat(b"/replace").unwrap().st_ino, replaced_ino);
    }

    #[test]
    fn a_declared_capacity_raises_the_ceiling_without_shipping_free_blocks() {
        let _guard = TestGuard::acquire();
        build_small_overlay();
        const DECLARED: u64 = 16 * 1024 * 1024;
        set_image_capacity(DECLARED).expect("declare capacity");
        assert_eq!(export_capacity_bytes(&mut no_bytes()), Ok(DECLARED));
        let image = exported(no_bytes());
        assert!((image.len() as u64) < DECLARED / 4, "{} bytes", image.len());
        assert_eq!(ImageReader::open(&image).unwrap().capacity_bytes(), Ok(DECLARED));
    }

    #[test]
    fn a_normalized_export_stamps_one_instant_on_every_inode_including_the_root() {
        let _guard = TestGuard::acquire();
        build_small_overlay();
        // Two builds of the same tree must not differ by the minute they ran in.
        set_export_timestamp(Some(946_684_800_000)).expect("normalise"); // 2000-01-01T00:00:00Z
        let image = exported(no_bytes());
        load_image(image.len() as u64, image_host(&image)).unwrap();
        for path in [&b"/"[..], b"/etc", b"/etc/passwd"] {
            let stat = lstat(path).unwrap();
            assert_eq!((stat.st_atime_sec, stat.st_mtime_sec, stat.st_ctime_sec), (946_684_800, 946_684_800, 946_684_800));
        }
    }

    #[test]
    fn only_a_file_with_a_fetch_description_enumerates_as_deferred() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // Two base files that differ in ONE thing. Both are `Host`-sourced
        // regular files with a real size, which is why the source cannot be
        // what decides: a tree the host walked is full of them and none of its
        // files is deferred.
        //
        // What makes a file deferred is that something says where its bytes
        // come from. `/walked.bin` has no such description and its bytes are an
        // ordinary host file; `/fetched.bin` has one and its bytes are a
        // promise. Enumerating the first would tell a builder its tree is full
        // of lazy files it never registered.
        insert_host_file(b"/walked.bin", 77, 4096, 0o644, 0, 0, 90).unwrap();
        insert_host_file(b"/fetched.bin", 78, 8192, 0o644, 0, 0, 91).unwrap();
        set_deferred_payload(b"/fetched.bin", br#"{"url":"https://x/f.bin"}"#).unwrap();

        let entries = lazy_entries();
        let paths: alloc::vec::Vec<&[u8]> =
            entries.iter().map(|e| e.path.as_slice()).collect();
        assert_eq!(paths, alloc::vec![b"/fetched.bin".as_slice()]);
        assert_eq!(entries[0].size, 8192, "its REAL length, not a stub's");
        assert_eq!(entries[0].archive_id, 0, "fetched standalone");
    }

    #[test]
    fn chmod_keeps_the_bits_it_owns_and_takes_no_others() {
        let _g = TestGuard::acquire();
        build_small_overlay();
        // A file's type comes from its kind, so a mode that arrives with type
        // bits must be narrowed. `lstat` masks the mode by itself, so this
        // looks at what the inode holds.
        let mode = || {
            let index = walk_to_inode(b"/etc/passwd").unwrap();
            ROOTFS.with(|state| state.get(index).unwrap().mode)
        };
        chmod(b"/etc/passwd", S_IFDIR | 0o700).unwrap();
        assert_eq!(mode(), 0o700);
        chmod(b"/etc/passwd", 0o4711).unwrap();
        assert_eq!(mode(), 0o4711);
    }

    /// `chown` here does NOT follow a final symlink, and the syscall layer
    /// depends on that.
    ///
    /// The TypeScript filesystem this replaced answered symlink ownership with
    /// two operations --
    /// `chown` followed the link, `lchown` did not. This filesystem has one,
    /// and the reason it needs only one is the layering: `sys_chown` resolves
    /// with `PathResolveOptions::FOLLOW` and hands down an ALREADY-RESOLVED
    /// path, so following again here would be a second traversal of a link the
    /// caller already walked. POSIX is satisfied above, not here.
    ///
    /// Nothing asserted it, and it is not a detail: a VFS image builder creates
    /// symlinks in bulk -- the shipped shell image carries thousands -- and it
    /// calls this function directly, without a syscall layer in front. Whether
    /// ownership lands on the link or its target is a difference that ships.
    #[test]
    fn chown_does_not_follow_a_final_symlink() {
        let _g = TestGuard::acquire();
        build_sample_tree();

        chown(b"/usr/bin/hello", 11, 12, false).unwrap();
        symlink(b"hello", b"/usr/bin/hello-link", 0, 0).unwrap();

        chown(b"/usr/bin/hello-link", 21, 22, false).unwrap();

        let link = lstat(b"/usr/bin/hello-link").unwrap();
        let target = lstat(b"/usr/bin/hello").unwrap();
        // The link moved; the target kept the ownership it was given.
        assert_eq!(
            (link.st_uid, link.st_gid, target.st_uid, target.st_gid),
            (21, 22, 11, 12),
            "chown followed the symlink instead of owning it: link={:?} target={:?}",
            (link.st_uid, link.st_gid),
            (target.st_uid, target.st_gid),
        );
    }

    /// `fchown` through an open handle, which had NO test caller at all.
    ///
    /// The function was written, exported and never exercised — `grep` for
    /// `fchown(` in this file found the definition and nothing else. It is the
    /// path `sys_fchown` takes for a rootfs file, so an image whose ownership
    /// is set through a descriptor rather than a path was resting on an
    /// unasserted function.
    ///
    /// Asserted against `chown`'s behaviour rather than independently: the two
    /// differ only in how they name the inode, and a difference in what they DO
    /// to it would be a bug in whichever one a caller did not use.
    #[test]
    fn fchown_matches_chown_through_an_open_handle() {
        let _g = TestGuard::acquire();
        build_sample_tree();

        // O_RDWR == 2.
        let handle = open(b"/usr/bin/hello", 2, 0, 0, 0).expect("open");
        fchown(handle, 31, 32, false).unwrap();
        let st = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!((st.st_uid, st.st_gid), (31, 32), "the handle names the same inode as the path");

        // -1 leaves a field alone, exactly as the path form does.
        fchown(handle, u32::MAX, 41, false).unwrap();
        let st = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!((st.st_uid, st.st_gid), (31, 41), "u32::MAX is the unchanged sentinel");

        // And it clears set-user-ID on request, so a descriptor is not a way
        // around the rule a path is held to.
        chmod(b"/usr/bin/hello", 0o4755).unwrap();
        fchown(handle, 1, 1, true).unwrap();
        assert_eq!(
            lstat(b"/usr/bin/hello").unwrap().st_mode & 0o7777,
            0o0755,
            "set-user-ID survives an fchown that asked to clear it",
        );
        release_handle(handle);
    }

    /// `statfs` reports `ST_NOSUID` when the `/` mount is nosuid, and nothing
    /// asserted it.
    ///
    /// `is_nosuid()` has exactly one reader in the whole tree — the `f_flags`
    /// field built here — so an unasserted flag means the setter, the getter
    /// and the field they exist for were all covered by nothing. A mount that
    /// reports itself as permitting set-user-ID when it does not is the kind
    /// of answer a program uses to decide whether to trust a binary.
    ///
    /// This is the property the four browser tests blocked behind `mount(2)`
    /// cover for a HOST-side filesystem. Asserting it here means the kernel's
    /// own answer does not depend on those tests surviving.
    #[test]
    fn statfs_reports_nosuid_exactly_when_the_mount_is_nosuid() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let previous = is_nosuid();

        set_nosuid(false);
        let permissive = statfs(b"/").expect("statfs");
        assert!(crate::procfs::generate_mounts(false).unwrap()
            .windows(b"kandelo-root / kandelo-vfs rw 0 0\n".len())
            .any(|line| line == b"kandelo-root / kandelo-vfs rw 0 0\n"));
        assert_eq!(
            permissive.f_flags & wasm_posix_shared::statfs_flags::ST_NOSUID,
            0,
            "a permissive mount must not claim ST_NOSUID",
        );

        set_nosuid(true);
        let restricted = statfs(b"/").expect("statfs");
        assert!(crate::procfs::generate_mounts(false).unwrap()
            .windows(b"kandelo-root / kandelo-vfs rw,nosuid 0 0\n".len())
            .any(|line| line == b"kandelo-root / kandelo-vfs rw,nosuid 0 0\n"));
        assert_eq!(
            restricted.f_flags & wasm_posix_shared::statfs_flags::ST_NOSUID,
            wasm_posix_shared::statfs_flags::ST_NOSUID,
            "a nosuid mount must say so: a program asks this before trusting a setuid binary",
        );

        // The setter reports what it replaced, which is how a caller restores
        // the previous state rather than guessing at it.
        assert!(set_nosuid(previous), "set_nosuid returns the prior value");
    }

    /// Which calls on a KIFS root a process Worker may try.
    #[cfg(feature = "direct-entry")]
    #[test]
    fn a_kifs_root_reads_through_the_page_cache_and_reclaims_through_storage() {
        use crate::kifs_v3::{KifsNamespace, DEFAULT_VOLUME_BLOCKS};
        let _guard = TestGuard::acquire();
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        KifsNamespace::format(storage.clone(), DEFAULT_VOLUME_BLOCKS, [7; 32], kifs_mount::now_timestamp()).unwrap();
        mount_kifs_v3(Box::new(storage), [7; 32]).unwrap();
        set_foreign_prefixes(b"/mnt/host");
        assert!(is_kifs_root());

        let handle = open(b"/file", O_CREAT | O_RDWR, 0o600, 0, 0).unwrap();
        // A host mount elsewhere does not matter to an open rootfs file.
        assert!(reads_through_page_cache(handle) && closes_without_storage(handle));
        unlink(b"/file").unwrap();
        assert!(reads_through_page_cache(handle) && !closes_without_storage(handle));
        release_handle(handle);
        assert!(!reads_through_page_cache(handle) && !closes_without_storage(handle));
    }

    /// A process Worker's view of a volume: after `allowed` accesses, storage
    /// refuses everything, as the kernel's imports do there.
    #[derive(Clone)]
    struct RefusingStorage {
        inner: SharedJournalStorage,
        allowed: Arc<Mutex<Option<usize>>>,
    }

    impl RefusingStorage {
        fn admit(&self) -> Result<(), Errno> {
            match &mut *self.allowed.lock() {
                Some(0) => Err(Errno::ENOSYS),
                Some(left) => { *left -= 1; Ok(()) }
                None => Ok(()),
            }
        }
    }

    impl PositionedStorage for RefusingStorage {
        fn len(&mut self) -> Result<u64, Errno> { self.admit()?; self.inner.len() }
        fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
            self.admit()?;
            self.inner.read_exact_at(offset, dst)
        }
        fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
            self.admit()?;
            self.inner.write_all_at(offset, src)
        }
        fn flush(&mut self) -> Result<(), Errno> { self.admit()?; self.inner.flush() }
        fn truncate(&mut self, len: u64) -> Result<(), Errno> { self.admit()?; self.inner.truncate(len) }
    }

    /// Refuse the first, second, ... last storage access of every call a
    /// process Worker may try on a KIFS root. Each refused call must fail and
    /// leave no trace, so that the kernel Worker can run it from the start.
    #[test]
    fn a_refused_kifs_read_leaves_nothing_behind() {
        use crate::kifs_v3::{KifsNamespace, DEFAULT_VOLUME_BLOCKS};
        type Call = (&'static str, fn(i64) -> Result<Vec<u8>, Errno>);
        fn stat_bytes(stat: WasmStat) -> Vec<u8> {
            alloc::format!("{} {:o} {} {} {}", stat.st_ino, stat.st_mode, stat.st_nlink, stat.st_size, stat.st_mtime_sec).into_bytes()
        }
        fn read_at(handle: i64, offset: i64, length: usize) -> Result<Vec<u8>, Errno> {
            let mut bytes = vec![0xee; length];
            let count = read(handle, offset, &mut bytes, |_, _| panic!("not a deferred file"))?;
            bytes.truncate(count);
            Ok(bytes)
        }
        const HOLE: i64 = 3 * 1024 * 1024;
        let calls: [Call; 11] = [
            ("lstat", |_| lstat(b"/many/entry-0777").map(stat_bytes)),
            ("lstat symlink", |_| lstat(b"/link").map(stat_bytes)),
            ("lstat missing", |_| match lstat(b"/many/entry-9999") {
                Err(Errno::ENOENT) => Ok(vec![]),
                other => other.map(stat_bytes),
            }),
            ("fstat", |handle| fstat(handle).map(stat_bytes)),
            ("size", |handle| size(handle).map(|size| size.to_le_bytes().to_vec())),
            ("open", |_| {
                let handle = open(b"/many/entry-0500", O_RDWR, 0, 0, 0)?;
                let result = read_at(handle, 0, 64);
                release_handle(handle);
                // Without its page the read may be refused after the open.
                result
            }),
            ("read start", |handle| read_at(handle, 0, 8192)),
            ("read unaligned", |handle| read_at(handle, 65_000, 140_000)),
            ("read hole", |handle| read_at(handle, HOLE - 5000, 9000)),
            ("read across end", |handle| read_at(handle, HOLE + 100_000 - 10, 50)),
            ("read past end", |handle| read_at(handle, HOLE + 200_000, 50)),
        ];
        let _guard = TestGuard::acquire();
        let volume = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        KifsNamespace::format(volume.clone(), DEFAULT_VOLUME_BLOCKS, [9; 32], kifs_mount::now_timestamp()).unwrap();
        mount_kifs_v3(Box::new(volume.clone()), [9; 32]).unwrap();
        let mut none = |_: ByteReq, _: &mut [u8]| -> Result<usize, Errno> { panic!("not a deferred file") };
        mkdir(b"/many", 0o755, 0, 0).unwrap();
        for index in 0..1000 {
            let handle = open(alloc::format!("/many/entry-{index:04}").as_bytes(), O_CREAT | O_RDWR, 0o640, 7, 8).unwrap();
            write(handle, 0, alloc::format!("contents of {index}").as_bytes(), &mut none).unwrap();
            release_handle(handle);
        }
        symlink(b"many/entry-0001", b"/link", 0, 0).unwrap();
        let big = open(b"/big", O_CREAT | O_RDWR, 0o600, 0, 0).unwrap();
        let pattern: Vec<u8> = (0..300_000usize).map(|index| (index / 253 + index) as u8).collect();
        for (index, chunk) in pattern.chunks(100_000).enumerate() {
            assert_eq!(write(big, index as i64 * 100_000, chunk, &mut none), Ok(chunk.len()));
        }
        write(big, HOLE, &pattern[..100_000], &mut none).unwrap();
        release_handle(big);
        sync_persistence().unwrap();

        let describe = || ROOTFS.with(|state| {
            let namespace = &state.kifs.as_ref().unwrap().namespace;
            (
                namespace.usage(), namespace.revision(), state.free_inodes.len(),
                state.inodes.iter().flatten().map(|inode| (inode.ino, inode.open_count, inode.nlink, inode.content_gen))
                    .collect::<Vec<_>>(),
            )
        });
        for journaled in [false, true] {
            // A mount with nothing cached, and an open file with changes over
            // and beside its synced bytes that no sync has stored yet.
            let mount = || {
                reset();
                let allowed = Arc::new(Mutex::new(None));
                // A copy, so no case sees another's changes.
                let copy = SharedJournalStorage(Arc::new(Mutex::new(volume.0.lock().clone())));
                let storage = RefusingStorage { inner: copy, allowed: allowed.clone() };
                if journaled {
                    let log = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
                    mount_kifs_v3_journaled(Box::new(storage), Box::new(log), [9; 32], true).unwrap();
                } else {
                    mount_kifs_v3(Box::new(storage), [9; 32]).unwrap();
                }
                let handle = open(b"/big", O_RDWR, 0, 0, 0).unwrap();
                write(handle, 70_000, b"unsynced", |_, _| Err(Errno::EIO)).unwrap();
                write(handle, 9, b"!", |_, _| Err(Errno::EIO)).unwrap();
                (allowed, handle)
            };
            for (name, call) in &calls {
                let (_, handle) = mount();
                let expected = call(handle).unwrap();
                let (allowed, handle) = mount();
                let before = describe();
                let mut refusals = 0;
                for permitted in 0.. {
                    crate::page_cache::clear();
                    *allowed.lock() = Some(permitted);
                    let result = call(handle);
                    *allowed.lock() = None;
                    let after = describe();
                    assert_eq!((before.0, before.1), (after.0, after.1), "{name} after {permitted} accesses");
                    let open: Vec<_> = after.3.iter().filter(|(_, count, ..)| *count != 0).collect();
                    assert_eq!(open, before.3.iter().collect::<Vec<_>>(), "{name} after {permitted} accesses");
                    match result {
                        Ok(actual) => { assert!(actual == expected, "{name} after {permitted} accesses"); break; }
                        Err(error) => assert_eq!(error, Errno::ENOSYS, "{name} after {permitted} accesses"),
                    }
                    refusals += 1;
                }
                // Opening the file loaded its metadata, and `/link` shares an
                // index page with it. Everything else came from storage.
                let resident = matches!(*name, "fstat" | "size" | "read past end" | "lstat symlink");
                assert!(resident || refusals != 0, "{name} never reached storage");
                assert!(call(handle).unwrap() == expected, "{name} rerun");
                // The file still takes writes, and a sync reports no error.
                write(handle, 9, b"?", &mut none).unwrap();
                release_handle(handle);
                sync_persistence().unwrap();
            }
        }
        reset();
    }

    #[test]
    fn kifs_v3_directory_handles_publish_paths_with_rename_and_reclaim_on_close() {
        use crate::kifs_v3::{KifsNamespace, DEFAULT_VOLUME_BLOCKS};
        use crate::ofd::{DirectoryResume, OfdPath};
        let _guard = TestGuard::acquire();
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        KifsNamespace::format(storage.clone(), DEFAULT_VOLUME_BLOCKS, [6; 32], kifs_mount::now_timestamp()).unwrap();
        mount_kifs_v3(Box::new(storage), [6; 32]).unwrap();
        assert_eq!(mounted_format_version(), Some(3));
        let baseline = ROOTFS.with(|state| state.kifs.as_ref().unwrap().namespace.usage());
        mkdir(b"/outer", 0o755, 0, 0).unwrap();
        mkdir(b"/outer/held", 0o755, 0, 0).unwrap();
        let handle = open_directory_handle(&OfdPath::copy_from(b"/outer/held").unwrap()).unwrap();
        let id = fstat(handle).unwrap().st_ino;
        let mut dirents = [0; 128];
        let (written, _, _) = getdents_for_handle(handle, &mut dirents, 0, &[(b"mounted", 4, 91)], &mut DirectoryResume::new()).unwrap();
        assert!(dirents[..written].windows(8).any(|name| name == b"mounted\0"));
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(rename(b"/outer", b"/moved"), Err(Errno::ENOMEM));
        }
        assert_eq!(lstat(b"/outer/held").unwrap().st_ino, id);
        assert_eq!(directory_handle_path(handle).unwrap().as_slice(), b"/outer/held");
        rename(b"/outer", b"/moved").unwrap();
        assert_eq!(directory_handle_path(handle).unwrap().as_slice(), b"/moved/held");
        assert_eq!(rmdir(b"/moved"), Err(Errno::ENOTEMPTY));
        rmdir(b"/moved/held").unwrap();
        assert!(matches!(directory_handle_path(handle), Err(Errno::ENOENT)));
        assert_eq!(fstat(handle).unwrap().st_nlink, 0);
        assert_eq!(getdents_for_handle(handle, &mut [0; 64], 0, &[], &mut DirectoryResume::new()), Ok((0, 0, true)));
        assert!(release_handle(handle));
        rmdir(b"/moved").unwrap();
        ROOTFS.with(|state| {
            let kifs = state.kifs.as_mut().unwrap();
            assert!(kifs.directory_paths.is_empty());
            assert!(kifs.namespace.inode(id).unwrap().is_none());
            assert_eq!(kifs.namespace.usage(), baseline);
        });
    }

    fn mount_namespace_test_root(standalone: bool) {
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        if standalone {
            use crate::kifs_v3::{DEFAULT_VOLUME_BLOCKS, KifsNamespace};
            KifsNamespace::format(storage.clone(), DEFAULT_VOLUME_BLOCKS, [1; 32], kifs_mount::now_timestamp()).unwrap();
            mount_kifs_v3(Box::new(storage), [1; 32]).unwrap();
        } else {
            let image = ImageBuilder::new().finish();
            load_image(image.len() as u64, image_host(&image)).unwrap();
        }
        set_enabled(true);
        assert_eq!(supports_stat_certification(), standalone);
    }

    #[test]
    fn kifs_exec_content_identity_survives_reopen_and_changes_on_rewrite() {
        let _guard = TestGuard::acquire();
        for journaled in [false, true] {
            reset();
            if journaled {
                let volume = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
                let redo = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
                let identity = [1; 32];
                crate::kifs_v3::KifsNamespace::format(
                    volume.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS,
                    identity, kifs_mount::now_timestamp(),
                ).unwrap();
                mount_kifs_v3_journaled(Box::new(volume), Box::new(redo), identity, true).unwrap();
                set_enabled(true);
            } else {
                mount_namespace_test_root(true);
            }
            let handle = open(b"/program", O_CREAT | O_RDWR, 0o755, 0, 0).unwrap();
            assert_eq!(write(handle, 0, b"first", no_bytes()), Ok(5));
            let first = exec_content_id(handle).unwrap();
            link(b"/program", b"/alias").unwrap();
            assert!(release_handle(handle));

            let handle = open(b"/alias", O_RDWR, 0, 0, 0).unwrap();
            assert_eq!(write(handle, 0, b"", no_bytes()), Ok(0));
            assert_eq!(exec_content_id(handle), Some(first));
            assert_eq!(write(handle, 0, b"after", no_bytes()), Ok(5));
            let rewritten = exec_content_id(handle).unwrap();
            assert_ne!(rewritten, first);
            assert!(release_handle(handle));

            let truncated = open(b"/program", O_TRUNC | O_RDWR, 0, 0, 0).unwrap();
            assert_ne!(exec_content_id(truncated).unwrap(), rewritten);
            assert!(release_handle(truncated));
        }
    }

    #[test]
    fn verified_deferred_file_version_survives_materialization_and_retires_on_digest_change() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/program", 7, 3, 0o755, 0, 0, 2).unwrap();
        let uri = blob_uri(7);
        let handle = open(b"/program", O_RDONLY, 0, 0, 0).unwrap();
        assert_eq!(exec_content_id(handle), None);
        set_deferred_source(b"/program", &uri, &crate::sdef::digest_of(b"bad")).unwrap();
        let old = exec_content_id(handle).unwrap();
        set_deferred_source(b"/program", &uri, &crate::sdef::digest_of(b"abc")).unwrap();
        let verified = exec_content_id(handle).unwrap();
        assert_ne!(verified, old);

        let (mut source, _) = make_byte_source(alloc::vec![(7, b"abc".to_vec())], Vec::new());
        let mut bytes = [0; 3];
        assert_eq!(read(handle, 0, &mut bytes, &mut source), Ok(3));
        assert_eq!(&bytes, b"abc");
        assert_eq!(exec_content_id(handle), Some(verified));
        assert!(release_handle(handle));
    }

    /// Without a version, a library or program in a lazy archive is compiled
    /// again by every process that uses it.
    #[test]
    fn a_file_of_a_verified_archive_has_a_version_until_it_changes() {
        let read_first = |handle: i64| {
            let (mut source, _) = make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec())]);
            let version = exec_content_id(handle).unwrap();
            let mut bytes = [0; 32];
            assert_eq!(read(handle, 0, &mut bytes, &mut source), Ok(32));
            assert_eq!(exec_content_id(handle), Some(version));
            version
        };
        let _guard = TestGuard::acquire();
        build_lazy_tree();
        let handle = open(b"/lazy/f", O_RDWR, 0, 0, 0).unwrap();
        assert_eq!(exec_content_id(handle), None, "nothing vouches for the archive's content");
        set_archive_source(7, &archive_uri(7), &crate::sdef::digest_of(TINY_ZIP)).unwrap();
        let version = read_first(handle);
        assert_eq!(write(handle, 0, b"XYZ", &mut no_bytes()), Ok(3));
        assert_ne!(exec_content_id(handle), Some(version));
        assert!(release_handle(handle));

        reset();
        build_lazy_tree();
        set_archive_source(7, &archive_uri(7), &crate::sdef::digest_of(TINY_ZIP)).unwrap();
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        stage_kifs_v3(storage.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS, [18; 32], no_bytes()).unwrap();
        mount_kifs_v3(Box::new(storage), [18; 32]).unwrap();
        let handle = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        read_first(handle);
        assert!(release_handle(handle));
    }

    #[cfg(feature = "vfs-events")]
    #[test]
    fn kifs_directory_watch_tracks_hard_links_and_rename() {
        use crate::process::{Process, test_host::NoopHost};
        use crate::syscalls::{sys_close, sys_open, sys_read, sys_write};
        use wasm_posix_shared::flags::O_NONBLOCK;

        let _guard = TestGuard::acquire();
        mount_namespace_test_root(true);
        mkdir(b"/watched", 0o755, 0, 0).unwrap();
        let mut process = Process::new(12);
        let mut host = NoopHost;
        let directory = sys_open(&mut process, &mut host, b"/watched", O_RDONLY | O_DIRECTORY, 0).unwrap();
        let watchers = [(); 2].map(|()| {
            let fd = sys_open(&mut process, &mut host, b"/dev/kandelo/fs-events", O_RDWR | O_NONBLOCK, 0).unwrap();
            assert_eq!(sys_write(&mut process, &mut host, fd, &directory.to_le_bytes()), Ok(4));
            fd
        });
        // The subscription keeps the directory identity after its original
        // descriptor closes, and still finds aliases through a renamed parent.
        sys_close(&mut process, &mut host, directory).unwrap();
        let file = sys_open(&mut process, &mut host, b"/source", O_RDWR | O_CREAT, 0o644).unwrap();
        link(b"/source", b"/watched/alias").unwrap();
        assert_eq!(sys_write(&mut process, &mut host, file, b"first"), Ok(5));
        rename(b"/watched", b"/moved").unwrap();
        link(b"/source", b"/moved/second").unwrap();
        unlink(b"/moved/alias").unwrap();
        rename(b"/source", b"/moved/second").unwrap(); // same inode, no event
        assert_eq!(sys_write(&mut process, &mut host, file, b"after"), Ok(5));
        for watcher in watchers {
            let mut buf = [0; 256];
            for expected in [b"\x01alias".as_slice(), b"\x02alias", b"\x01", b"\x01second", b"\x01alias", b"\x02second"] {
                let count = sys_read(&mut process, &mut host, watcher, &mut buf).unwrap();
                assert_eq!(&buf[..count], expected);
            }
            assert_eq!(sys_read(&mut process, &mut host, watcher, &mut buf), Err(Errno::EAGAIN));
            sys_close(&mut process, &mut host, watcher).unwrap();
        }
        sys_close(&mut process, &mut host, file).unwrap();
    }

    #[test]
    fn kifs_resolved_removal_preserves_parent_search_sticky_ownership_and_open_inode() {
        check_resolved_removal(true);
        check_resolved_removal(false);
    }

    fn check_resolved_removal(standalone: bool) {
        use crate::process::{Process, test_host::NoopHost};
        use crate::syscalls::{sys_rmdir, sys_unlink, sys_unlinkat};
        use wasm_posix_shared::flags::{AT_FDCWD, AT_REMOVEDIR};

        let _guard = TestGuard::acquire();
        mount_namespace_test_root(standalone);
        mkdir(b"/parent", 0o711, 0, 0).unwrap();
        mkdir(b"/parent/sticky", 0o1777, 23, 0).unwrap();
        mkdir(b"/parent/sticky/empty", 0o700, 24, 0).unwrap();
        let path = b"/parent/sticky/file";
        let fd = open(path, O_CREAT | O_RDWR, 0o600, 24, 0).unwrap();
        let before = fstat(fd).unwrap().st_ino;
        let mut proc = Process::new(12);
        let mut host = NoopHost;

        proc.seteuid(25).unwrap();
        assert_eq!(sys_unlink(&mut proc, &mut host, path), Err(Errno::EPERM));
        assert_eq!(sys_rmdir(&mut proc, &mut host, b"/parent/sticky/empty"), Err(Errno::EPERM));
        assert_eq!(lstat(path).unwrap().st_ino, before);

        proc.seteuid(0).unwrap();
        chmod(b"/parent", 0o700).unwrap();
        proc.seteuid(24).unwrap();
        assert_eq!(sys_unlinkat(&mut proc, &mut host, AT_FDCWD, path, 0), Err(Errno::EACCES));
        proc.seteuid(0).unwrap();
        chmod(b"/parent", 0o711).unwrap();
        proc.seteuid(24).unwrap();
        sys_unlinkat(&mut proc, &mut host, AT_FDCWD, path, 0).unwrap();
        sys_unlinkat(&mut proc, &mut host, AT_FDCWD, b"/parent/sticky/empty", AT_REMOVEDIR).unwrap();
        assert!(matches!(lstat(path), Err(Errno::ENOENT)));
        assert_eq!(fstat(fd).unwrap().st_ino, before);
        assert!(release_handle(fd));
    }

    #[test]
    fn kifs_resolved_create_preserves_parent_permission_and_exclusivity() {
        check_resolved_create(true);
        check_resolved_create(false);
    }

    #[test]
    fn mounted_backends_create_and_move_special_nodes() {
        for standalone in [false, true] {
            let _guard = TestGuard::acquire();
            mount_namespace_test_root(standalone);
            for (kind, path) in [
                (S_IFIFO, b"/pipe".as_slice()),
                (S_IFSOCK, b"/socket".as_slice()),
            ] {
                mknod_special(path, 0o620, 23, 42, kind).unwrap();
                let before = lstat(path).unwrap();
                assert_eq!((before.st_mode, before.st_uid, before.st_gid), (kind | 0o620, 23, 42));
                hard_link_and_move_special(path, before.st_ino);
            }
            sync_persistence().unwrap();
        }
    }

    fn hard_link_and_move_special(path: &[u8], inode: u64) {
        link(path, b"/linked").unwrap();
        rename(path, b"/moved").unwrap();
        assert!(matches!(lstat(path), Err(Errno::ENOENT)));
        assert_eq!(lstat(b"/moved").unwrap().st_ino, inode);
        assert_eq!(lstat(b"/linked").unwrap().st_nlink, 2);
        unlink(b"/moved").unwrap();
        assert_eq!(lstat(b"/linked").unwrap().st_nlink, 1);
        unlink(b"/linked").unwrap();
    }

    fn check_resolved_create(standalone: bool) {
        use crate::process::{Process, test_host::NoopHost};
        use crate::syscalls::{sys_close, sys_open, sys_openat};
        use wasm_posix_shared::flags::AT_FDCWD;

        let _guard = TestGuard::acquire();
        mount_namespace_test_root(standalone);
        mkdir(b"/parent", 0o755, 0, 0).unwrap();
        symlink(b"/parent", b"/alias", 0, 0).unwrap();
        let mut proc = Process::new(12);
        proc.seteuid(24).unwrap();
        let mut host = NoopHost;
        let flags = O_CREAT | O_EXCL | O_RDWR;
        let path = b"/parent/file";

        assert_eq!(sys_open(&mut proc, &mut host, path, flags, 0o600), Err(Errno::EACCES));
        assert_eq!(sys_open(&mut proc, &mut host, b"/alias/file", flags, 0o600), Err(Errno::EACCES));
        assert!(matches!(lstat(path), Err(Errno::ENOENT)));
        chmod(b"/parent", 0o777).unwrap();
        let fd = sys_openat(&mut proc, &mut host, AT_FDCWD, path, flags, 0o600).unwrap();
        assert_eq!(lstat(path).unwrap().st_uid, 24);
        assert_eq!(sys_open(&mut proc, &mut host, path, flags, 0o600), Err(Errno::EEXIST));
        sys_close(&mut proc, &mut host, fd).unwrap();
    }

    #[test]
    fn kifs_cached_lookups_track_chmod_replacement_and_handoff() {
        use crate::kifs_v3::{KifsNamespace, DEFAULT_VOLUME_BLOCKS};
        let _guard = TestGuard::acquire();
        let storage = || SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let source = storage();
        KifsNamespace::format(source.clone(), DEFAULT_VOLUME_BLOCKS, [1; 32], kifs_mount::now_timestamp()).unwrap();
        mount_kifs_v3(Box::new(source), [1; 32]).unwrap();
        let held = open(b"/same", O_CREAT | O_RDWR, 0o600, 0, 0).unwrap();
        let old = fstat(held).unwrap().st_ino;
        assert_eq!(lstat(b"/same").unwrap().st_ino, old);
        chmod(b"/same", 0o640).unwrap();
        assert_eq!(lstat(b"/same").unwrap().st_mode & 0o777, 0o640);
        unlink(b"/same").unwrap();
        assert!(matches!(lstat(b"/same"), Err(Errno::ENOENT)));
        let replacement = open(b"/same", O_CREAT | O_RDWR, 0o644, 0, 0).unwrap();
        let new = lstat(b"/same").unwrap().st_ino;
        assert_ne!(old, new);
        assert_eq!(fstat(held).unwrap().st_ino, old);
        let target = storage();
        prepare_kifs_handoff(Box::new(target.clone()), [2; 32]).unwrap();
        activate_kifs_handoff(Box::new(target)).unwrap();
        assert_eq!(lstat(b"/same").unwrap().st_ino, new);
        rename(b"/same", b"/moved").unwrap();
        assert!(matches!(lstat(b"/same"), Err(Errno::ENOENT)));
        assert_eq!(lstat(b"/moved").unwrap().st_ino, new);
        release_handle(held);
        release_handle(replacement);
    }

    #[test]
    fn kifs_live_handoff_preserves_open_directories_and_unlinked_mapping_pins() {
        use crate::kifs_v3::{KifsNamespace, DEFAULT_VOLUME_BLOCKS};
        let _guard = TestGuard::acquire();
        let storage = || SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let source = storage();
        KifsNamespace::format(source.clone(), DEFAULT_VOLUME_BLOCKS, [1; 32], kifs_mount::now_timestamp()).unwrap();
        mount_kifs_v3(Box::new(source.clone()), [1; 32]).unwrap();
        mkdir(b"/held", 0o755, 0, 0).unwrap();
        let directory = open_directory_handle(&crate::ofd::OfdPath::copy_from(b"/held").unwrap()).unwrap();
        let file = open(b"/held/file", O_CREAT | O_RDWR, 0o640, 0, 0).unwrap();
        write(file, 8192, b"saved", no_bytes()).unwrap();
        pin_mapping(file).unwrap();
        let inode = fstat(file).unwrap().st_ino;
        unlink(b"/held/file").unwrap();
        let before = statfs(b"/").unwrap();
        assert_eq!(kifs_compaction_needed(), Ok(false));
        prepare_kifs_handoff(Box::new(storage()), [2; 32]).unwrap();
        assert_eq!(mkdir(b"/busy", 0o700, 0, 0), Err(Errno::EBUSY));
        cancel_kifs_handoff().unwrap();
        rename(b"/held", b"/renamed").unwrap();
        let target = storage();
        prepare_kifs_handoff(Box::new(target.clone()), [3; 32]).unwrap();
        let old_length = source.0.lock().len();
        activate_kifs_handoff(Box::new(target.clone())).unwrap();
        assert_eq!(directory_handle_path(directory).unwrap().as_slice(), b"/renamed");
        assert_eq!(statfs(b"/").unwrap().f_bfree, before.f_bfree);
        assert_eq!(fstat(file).unwrap().st_ino, inode);
        assert_eq!(fstat(file).unwrap().st_nlink, 0);
        let mut bytes = [0; 6];
        assert_eq!(read(file, 8191, &mut bytes, no_bytes()), Ok(6));
        assert_eq!(&bytes, b"\0saved");
        assert_eq!(write(file, 0, b"changed", no_bytes()), Ok(7));
        release_handle(file);
        unpin_mapping(file);
        release_handle(directory);
        assert_eq!(source.0.lock().len(), old_length);
        reset();
        mount_kifs_v3(Box::new(target), [3; 32]).unwrap();
        assert!(lstat(b"/renamed").is_ok());
        ROOTFS.with(|state| assert!(state.kifs.as_mut().unwrap().namespace.inode(inode).unwrap().is_none()));
    }

    #[test]
    fn kifs_v3_trial_compares_self_consistent_candidates_with_the_source() {
        use crate::kifs_v3::{DEFAULT_VOLUME_BLOCKS, Key};
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let file = create(b"/file");
        write(file, 0, b"good", no_bytes()).unwrap();
        let ino = fstat(file).unwrap().st_ino;
        release_handle(file);
        let scratch = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let mut volume = stage_kifs_v3(scratch, DEFAULT_VOLUME_BLOCKS, [3; 32], no_bytes())
            .unwrap().into_volume();
        // Both modifications produce structurally valid, authenticated trees.
        // The trial must also prove agreement with the saved computer.
        let extra = Key::Attribute { inode: ino, kind: 123, chunk: 0 };
        volume.transaction(|tx| tx.put_metadata(extra, b"unexpected")).unwrap();
        let storage = volume.into_storage();
        let reopen = || crate::kifs_v3::KifsVolume::open(storage.clone(), [3; 32]).unwrap();
        assert!(matches!(kifs_import::trial_mount(reopen(), DEFAULT_VOLUME_BLOCKS, &Default::default(), &mut no_bytes()), Err(Errno::EIO)));
        let mut volume = reopen();
        volume.transaction(|tx| {
            tx.remove(extra)?;
            tx.put_block(ino, 0, &[7; crate::kifs_v3::BLOCK_BYTES])
        }).unwrap();
        assert!(matches!(kifs_import::trial_mount(reopen(), DEFAULT_VOLUME_BLOCKS, &Default::default(), &mut no_bytes()), Err(Errno::EIO)));
        let handle = open(b"/file", O_RDONLY, 0, 0, 0).unwrap();
        let mut bytes = [0; 4];
        assert_eq!(read(handle, 0, &mut bytes, no_bytes()), Ok(4));
        assert_eq!(&bytes, b"good");
        release_handle(handle);
    }

    // ---- /var/log: durable, and bounded on the journal-backed root ----------

    fn var_log_write(handle: i64, offset: i64, bytes: &[u8]) -> Result<usize, Errno> {
        write(handle, offset, bytes, |_, _| Err(Errno::EIO))
    }

    /// An in-memory root with `/var/log` present, as the shipped manifest has it.
    fn memory_root_with_var_log() {
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/var", 0o755, 0, 0, 2).unwrap();
        insert_base_dir(b"/var/log", 0o755, 0, 0, 3).unwrap();
        insert_base_dir(b"/home", 0o755, 0, 0, 4).unwrap();
    }

    fn create(path: &[u8]) -> i64 {
        open(path, O_CREAT | O_RDWR, 0o644, 0, 0).unwrap()
    }

    #[test]
    fn a_write_past_the_var_log_byte_cap_returns_enospc() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(100);
        mkdir(b"/var/log/nginx", 0o755, 0, 0).unwrap();
        let messages = create(b"/var/log/messages");
        let nested = create(b"/var/log/nginx/error.log");

        // The cap is shared by the whole subtree, nested files included.
        assert_eq!(var_log_write(messages, 0, &[1; 60]), Ok(60));
        assert_eq!(var_log_write(nested, 0, &[2; 40]), Ok(40));
        assert_eq!(var_log_write(messages, 60, b"x"), Err(Errno::ENOSPC));
        assert_eq!(var_log_write(nested, 40, b"x"), Err(Errno::ENOSPC));
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 60);

        // Rewriting bytes a file already holds spends nothing.
        assert_eq!(var_log_write(messages, 0, &[3; 60]), Ok(60));
        // Growing by ftruncate is growth too.
        assert_eq!(truncate_handle(messages, 61, |_, _| Err(Errno::EIO)), Err(Errno::ENOSPC));
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 60);
        // A hole counts: it is how much of the cap the file claims.
        assert_eq!(var_log_write(messages, 1000, b"x"), Err(Errno::ENOSPC));

        // Freeing space (unlink) lets the daemon carry on.
        release_handle(nested);
        unlink(b"/var/log/nginx/error.log").unwrap();
        assert_eq!(var_log_write(messages, 60, &[4; 40]), Ok(40));
        assert_eq!(var_log_write(messages, 100, b"x"), Err(Errno::ENOSPC));
        // Truncating down frees space too.
        truncate_handle(messages, 10, |_, _| Err(Errno::EIO)).unwrap();
        // A truncate has no short form: 90 bytes of room do not admit 140.
        assert_eq!(truncate_handle(messages, 150, |_, _| Err(Errno::EIO)), Err(Errno::ENOSPC));
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 10);
        truncate_handle(messages, 100, |_, _| Err(Errno::EIO)).unwrap();
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 100);
        assert_eq!(var_log_write(messages, 10, &[5; 90]), Ok(90));
        release_handle(messages);
    }

    #[test]
    fn a_var_log_write_that_crosses_the_cap_is_a_short_write_then_enospc() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(100);
        let messages = create(b"/var/log/messages");
        assert_eq!(var_log_write(messages, 0, &[1; 70]), Ok(70));
        // POSIX permits a short write; the caller learns the cap on the next one.
        // A hole is claimed room too: a write 500 bytes in cannot fit.
        assert_eq!(var_log_write(messages, 500, b"x"), Err(Errno::ENOSPC));
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 70);
        assert_eq!(var_log_write(messages, 70, &[2; 50]), Ok(30));
        assert_eq!(var_log_write(messages, 100, &[2; 20]), Err(Errno::ENOSPC));
        assert_eq!(lstat(b"/var/log/messages").unwrap().st_size, 100);
        let mut back = [0u8; 100];
        assert_eq!(read_file_at(b"/var/log/messages", 0, &mut back, |_, _| Err(Errno::EIO)), Ok(100));
        assert_eq!(&back[70..], &[2; 30]);
        release_handle(messages);
    }

    #[test]
    fn the_var_log_cap_binds_only_files_under_var_log() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(10);
        let elsewhere = create(b"/home/data");
        assert_eq!(var_log_write(elsewhere, 0, &[9; 4096]), Ok(4096));
        let log = create(b"/var/log/full");
        assert_eq!(var_log_write(log, 0, &[1; 10]), Ok(10));
        assert_eq!(var_log_write(log, 10, b"x"), Err(Errno::ENOSPC));
        // Other files keep growing while the log directory is full.
        assert_eq!(var_log_write(elsewhere, 4096, &[9; 4096]), Ok(4096));
        // A file moved out of /var/log stops counting; it is no longer a log.
        rename(b"/var/log/full", b"/home/was-a-log").unwrap();
        assert_eq!(var_log_write(log, 10, &[1; 100]), Ok(100));
        // And the directory has its room back.
        let fresh = create(b"/var/log/fresh");
        assert_eq!(var_log_write(fresh, 0, &[1; 10]), Ok(10));
        release_handle(fresh);
        release_handle(log);
        release_handle(elsewhere);
    }

    fn var_log_walks() -> u32 {
        ROOTFS.with(|state| state.var_log_walks.get())
    }

    fn var_log_sizings() -> u32 {
        ROOTFS.with(|state| state.var_log_sizings.get())
    }

    #[test]
    fn a_growing_write_outside_var_log_does_not_walk_var_log() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(1000);
        let home = create(b"/home/notes");
        let log = create(b"/var/log/messages");
        // Populate the directory so a stray walk would have something to count.
        mkdir(b"/var/log/nginx", 0o755, 0, 0).unwrap();
        release_handle(create(b"/var/log/nginx/error.log"));

        let before = var_log_walks();
        let sized = var_log_sizings();
        assert_eq!(var_log_write(home, 0, &[1; 4096]), Ok(4096));
        assert_eq!(var_log_write(home, 4096, &[1; 4096]), Ok(4096));
        assert_eq!(truncate_handle(home, 1 << 20, |_, _| Err(Errno::EIO)), Ok(()));
        assert_eq!(var_log_walks(), before, "a write outside /var/log paid for a /var/log walk");
        // Nor did it do any other cap work: the file was not even sized.
        assert_eq!(var_log_sizings(), sized, "a write outside /var/log was sized for the cap");

        // A write into the directory does pay, once per growing write ...
        assert_eq!(var_log_write(log, 0, &[2; 10]), Ok(10));
        assert_eq!(var_log_walks(), before + 1);
        assert_eq!(var_log_sizings(), sized + 1);
        // ... and an overwrite that grows nothing does not.
        assert_eq!(var_log_write(log, 0, &[3; 10]), Ok(10));
        assert_eq!(var_log_walks(), before + 1);
        release_handle(log);
        release_handle(home);
    }

    #[test]
    fn a_file_linked_or_renamed_into_var_log_is_capped_from_then_on() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(100);
        let linked = create(b"/home/linked");
        let moved = create(b"/home/moved");
        assert_eq!(var_log_write(linked, 0, &[1; 50]), Ok(50));
        link(b"/home/linked", b"/var/log/linked").unwrap();
        rename(b"/home/moved", b"/var/log/moved").unwrap();
        // Handles opened before the file had a name under /var/log are governed
        // too: 50 bytes already count, 50 more fit, and no more after that.
        assert_eq!(var_log_write(moved, 0, &[2; 60]), Ok(50));
        assert_eq!(var_log_write(moved, 50, b"x"), Err(Errno::ENOSPC));
        assert_eq!(var_log_write(linked, 50, b"x"), Err(Errno::ENOSPC));
        // A whole directory moved in marks the files beneath it.
        mkdir(b"/home/tree", 0o755, 0, 0).unwrap();
        let inner = create(b"/home/tree/inner");
        rename(b"/home/tree", b"/var/log/tree").unwrap();
        assert_eq!(var_log_write(inner, 0, b"x"), Err(Errno::ENOSPC));
        for handle in [linked, moved, inner] { release_handle(handle); }
    }

    #[test]
    fn a_tree_renamed_onto_var_log_or_var_is_capped() {
        let _guard = TestGuard::acquire();
        memory_root_with_var_log();
        set_var_log_byte_limit(10);
        // Onto an emptied /var/log.
        mkdir(b"/home/tree", 0o755, 0, 0).unwrap();
        let inner = create(b"/home/tree/inner");
        rmdir(b"/var/log").unwrap();
        rename(b"/home/tree", b"/var/log").unwrap();
        assert_eq!(var_log_write(inner, 0, &[1; 64]), Ok(10));
        assert_eq!(var_log_write(inner, 10, b"x"), Err(Errno::ENOSPC));

        // Onto an emptied /var, carrying a `log` directory.
        mkdir(b"/v2", 0o755, 0, 0).unwrap();
        mkdir(b"/v2/log", 0o755, 0, 0).unwrap();
        let deep = create(b"/v2/log/deep");
        let sibling = create(b"/v2/other");
        rename(b"/var/log", b"/home/aside").unwrap();
        rmdir(b"/var").unwrap();
        rename(b"/v2", b"/var").unwrap();
        assert_eq!(var_log_write(deep, 0, &[1; 64]), Ok(10));
        assert_eq!(var_log_write(deep, 10, b"x"), Err(Errno::ENOSPC));
        // The rest of the moved /var is not under /var/log.
        assert_eq!(var_log_write(sibling, 0, &[1; 64]), Ok(64));
        for handle in [inner, deep, sibling] { release_handle(handle); }
    }

    #[test]
    fn a_non_directory_var_log_is_not_capped_or_an_error() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/var", 0o755, 0, 0, 2).unwrap();
        // `/var/log` shipped as a plain file: nothing to bound beneath it.
        insert_base_file(b"/var/log", 0, 0, 0o644, 0, 0, 3).unwrap();
        set_var_log_byte_limit(1);
        let other = create(b"/var/other");
        assert_eq!(var_log_write(other, 0, &[1; 64]), Ok(64));
        release_handle(other);
    }

    #[test]
    fn shared_io_pressure_reclaims_cached_read_chunks() {
        let _guard = TestGuard::acquire();
        let digest = [7u8; 32];
        ROOTFS.with(|state| {
            for archive in [false, true] {
                let cache = if archive { &mut state.archive_verified_reads } else { &mut state.verified_reads };
                let length = if archive { 4096 } else { 1 };
                for key in [11, 12] {
                    let mut bytes = cache.allocate_chunk(length).unwrap();
                    bytes.fill(7);
                    cache.install_chunk(key, digest, length as u64, 0, bytes).unwrap();
                }
            }
        });
        let used = crate::io_buffer::IO_MEMORY.usage().0;
        let _limit = crate::io_buffer::test_budget(used);
        assert_eq!(io_budget_usage(), (used, used + crate::io_buffer::WRITEBACK_BYTES));
        assert_eq!(set_io_budget_bytes(crate::io_buffer::WRITEBACK_BYTES), Err(Errno::EINVAL));
        assert_eq!(set_io_budget_bytes(crate::io_buffer::WRITEBACK_BYTES + used - 1), Err(Errno::ENOMEM));
        let plan = VerifiedFileRead { key: 11, size: 1, digest, source: VerifiedSource::Image(1), archive_source: false };
        let bytes = allocate_verified_chunk(&plan, 4096).unwrap();
        assert_eq!(bytes.len(), 4096);
        ROOTFS.with(|state| {
            for key in [11, 12] {
                assert!(state.verified_reads.copy_at(key, digest, 1, 0, &mut [0]).is_none());
                assert!(state.archive_verified_reads.copy_at(key, digest, 4096, 0, &mut [0]).is_none());
            }
        });
        assert!(crate::io_buffer::IO_MEMORY.usage().0 <= used);
    }

    #[test]
    fn saved_disk_verified_reads_take_no_disk_space() {
        let _guard = TestGuard::acquire();
        let data = vec![7; 8192];
        let mut image = ImageBuilder::new();
        image.deferred(ImageBuilder::ROOT, b"verified", 0o600, data.len() as u64, &blob_uri(42), &crate::sdef::digest_of(&data));
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let before = statfs(b"/").unwrap();
        let handle = open(b"/verified", O_RDONLY, 0, 0, 0).unwrap();
        let (mut source, _) = make_byte_source(alloc::vec![(42, data)], Vec::new());
        assert_eq!(read(handle, 0, &mut [0; 1], &mut source), Ok(1));
        let cached = statfs(b"/").unwrap();
        assert_eq!(cached.f_bfree, before.f_bfree);
        release_handle(handle);
    }

    #[test]
    fn saved_disk_reads_compare_the_arrival_digest_and_never_hash() {
        let _guard = TestGuard::acquire();
        let size = 7 * crate::verified_read_cache::CHUNK_BYTES;
        let expected = crate::sdef::digest_of(&vec![92; size]);
        let uri = blob_uri(123);
        let mut image = ImageBuilder::new();
        image.deferred(ImageBuilder::ROOT, b"verified", 0o600, size as u64, &uri, &expected);
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let before = statfs(b"/").unwrap().f_bfree;
        let changed = core::cell::Cell::new(false);
        let calls = core::cell::Cell::new(0usize);
        let discards = core::cell::Cell::new(0usize);
        let mut source = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Deferred { uri, offset, .. } => {
                // The host hashes a transfer before serving any of it.
                arrive(&uri, &vec![if changed.get() { 93 } else { 92 }; size]);
                calls.set(calls.get() + 1);
                assert!(bytes.len() <= crate::verified_read_cache::CHUNK_BYTES);
                let count = bytes.len().min(size.saturating_sub(offset as usize));
                bytes[..count].fill(if changed.get() { 93 } else { 92 });
                Ok(count)
            }
            ByteReq::DiscardDeferred { uri } => { let _ = crate::resolved::forget(&uri, 0); discards.set(discards.get() + 1); Ok(0) }
            _ => Err(Errno::EIO),
        };
        let handle = open(b"/verified", O_RDONLY, 0, 0, 0).unwrap();
        prefetch_range(handle, 0, 1, &mut source).unwrap();
        assert_eq!(calls.get(), 2, "a one-byte probe, then the first chunk; nothing read to hash");
        for chunk in 0..7 {
            let mut byte = [0];
            assert_eq!(read(handle, (chunk * crate::verified_read_cache::CHUNK_BYTES) as i64, &mut byte, &mut source), Ok(1));
            assert_eq!(byte, [92]);
        }
        assert_eq!(calls.get(), 8, "each chunk read once");
        // Evicted chunks are read again, through a new descriptor too, and
        // still compared, not hashed.
        ROOTFS.with(|state| state.verified_reads.clear());
        release_handle(handle);
        let handle = open(b"/verified", O_RDONLY, 0, 0, 0).unwrap();
        let mut byte = [0];
        assert_eq!(read(handle, 0, &mut byte, &mut source), Ok(1));
        assert_eq!(byte, [92]);
        assert_eq!(calls.get(), 9);
        // A new transfer of different bytes does not match the declaration:
        // refused, and discarded.
        ROOTFS.with(|state| state.invalidate_verified_uri(&uri));
        let _ = crate::resolved::forget(&uri, 0);
        changed.set(true);
        let mut byte = [0xaa];
        assert_eq!(read(handle, 0, &mut byte, &mut source), Err(Errno::EIO));
        assert_eq!(byte, [0xaa]);
        assert_eq!(discards.get(), 1);
        assert_eq!(crate::resolved::arrival(&uri), None);
        changed.set(false);
        assert_eq!(read(handle, 0, &mut byte, &mut source), Ok(1));
        assert_eq!(byte, [92]);
        assert_eq!(statfs(b"/").unwrap().f_bfree, before);
        release_handle(handle);
    }

    /// Bytes a host serves without having hashed them are refused.
    #[test]
    fn saved_disk_reads_refuse_bytes_served_without_an_arrival_digest() {
        let _guard = TestGuard::acquire();
        let size = 7 * crate::verified_read_cache::CHUNK_BYTES;
        let expected = crate::sdef::digest_of(&vec![92; size]);
        let uri = blob_uri(123);
        let mut image = ImageBuilder::new();
        image.deferred(ImageBuilder::ROOT, b"verified", 0o600, size as u64, &uri, &expected);
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let before = statfs(b"/").unwrap().f_bfree;
        let changed = core::cell::Cell::new(false);
        let calls = core::cell::Cell::new(0usize);
        let discards = core::cell::Cell::new(0usize);
        let mut source = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Deferred { offset, .. } => {
                calls.set(calls.get() + 1);
                assert!(bytes.len() <= crate::verified_read_cache::CHUNK_BYTES);
                let count = bytes.len().min(size.saturating_sub(offset as usize));
                bytes[..count].fill(if changed.get() { 93 } else { 92 });
                Ok(count)
            }
            ByteReq::DiscardDeferred { .. } => { discards.set(discards.get() + 1); Ok(0) }
            _ => Err(Errno::EIO),
        };
        let handle = open(b"/verified", O_RDONLY, 0, 0, 0).unwrap();
        let mut byte = [0xaa];
        assert_eq!(read(handle, 0, &mut byte, &mut source), Err(Errno::EIO));
        assert_eq!(byte, [0xaa]);
        assert_eq!(discards.get(), 1);
        let _ = (&changed, before);
        release_handle(handle);
    }

    #[test]
    fn kifs_v3_reads_archive_members_from_the_mounted_descriptor() {
        let _guard = TestGuard::acquire();
        build_lazy_tree();
        set_archive_source(7, &archive_uri(7), &crate::sdef::digest_of(TINY_ZIP)).unwrap();
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let identity = [17; 32];
        stage_kifs_v3(
            storage.clone(),
            crate::kifs_v3::DEFAULT_VOLUME_BLOCKS,
            identity,
            no_bytes(),
        ).unwrap();
        mount_kifs_v3(Box::new(storage), identity).unwrap();

        let (mut source, calls) = make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec())]);
        let handle = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut bytes = [0; 32];
        assert_eq!(read(handle, 0, &mut bytes, &mut source), Ok(bytes.len()));
        assert_eq!(bytes, [b'a'; 32]);
        assert!(calls.get() > 0);
        assert!(release_handle(handle));
    }

    #[test]
    fn saved_disk_verified_archive_reads_take_no_disk_space() {
        let _guard = TestGuard::acquire();
        let directory = crate::zip::read_central_directory(TINY_ZIP).unwrap();
        let entry = directory.iter().find(|entry| entry.name == b"bin/big.txt").unwrap();
        let member = crate::zip::extract(TINY_ZIP, entry).unwrap();
        let expected = crate::sdef::digest_of(&member);
        let mut image = ImageBuilder::new();
        image.archive(7, TINY_ZIP.len() as u64, &archive_uri(7), &crate::sdef::digest_of(TINY_ZIP), b"");
        image.member(ImageBuilder::ROOT, b"member", 0o600, member.len() as u64, 7, b"bin/big.txt", &expected);
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        let (mut source, _) = make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec())]);
        assert!(ensure_archive_member(7, b"bin/big.txt", member.len() as u64, &mut source).unwrap().is_some());
        mount_loaded_image(&image);
        let before = statfs(b"/").unwrap().f_bfree;
        let handle = open(b"/member", O_RDONLY, 0, 0, 0).unwrap();
        let mut bytes = [0; 32];
        assert_eq!(read(handle, 0, &mut bytes, &mut source), Ok(32));
        assert_eq!(&bytes, &member[..32]);
        assert_eq!(statfs(b"/").unwrap().f_bfree, before);
        ROOTFS.with(|state| assert_eq!(state.archive_readers.len(), 1));
        release_handle(handle);
    }

    #[test]
    fn saved_disk_streamed_large_archives_preserve_disk_space_and_bound_reader_retention() {
        use crate::block_source::BlockSource;
        let _guard = TestGuard::acquire();
        let size = 96 * 1024 * 1024;
        let source = crate::zip_stream::fixtures::Archive::new(b"large", size, None);
        let mut scratch = vec![0; 1024 * 1024];
        let mut archive_hash = Sha256::new();
        let mut offset = 0;
        while offset < source.len() {
            let count = scratch.len().min((source.len() - offset) as usize);
            source.read_exact_at(offset, &mut scratch[..count]).unwrap();
            archive_hash.update(&scratch[..count]);
            offset += count as u64;
        }
        let digest: [u8; 32] = archive_hash.finalize().into();
        scratch.fill(86);
        let mut member_hash = Sha256::new();
        for _ in 0..96 { member_hash.update(&scratch); }
        let member_digest: [u8; 32] = member_hash.finalize().into();
        let mut image = ImageBuilder::new();
        for (archive, name, archive_digest, file_digest) in [
            (7, b"verified".as_slice(), digest, member_digest),
            (8, b"unverified".as_slice(), digest, crate::sdef::DIGEST_NONE),
            (9, b"legacy".as_slice(), crate::sdef::DIGEST_NONE, crate::sdef::DIGEST_NONE),
        ] {
            image.archive(archive, source.len(), &archive_uri(archive), &archive_digest, b"");
            image.member(ImageBuilder::ROOT, name, 0o600, size as u64, archive, b"large", &file_digest);
        }
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let before = statfs(b"/").unwrap();
        // The host hashed each archive as it arrived.
        for archive in [7, 8] {
            crate::resolved::record_digest_for_test(&archive_uri(archive),
                crate::resolved::Arrival { length: source.len(), digest });
        }
        let mut transport = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Deferred { offset, .. } => {
                assert!(bytes.len() <= crate::verified_read_cache::CHUNK_BYTES);
                source.read_exact_at(offset, bytes)?;
                Ok(bytes.len())
            }
            _ => Err(Errno::EIO),
        };
        for path in [b"/verified".as_slice(), b"/unverified", b"/legacy"] {
            let handle = open(path, O_RDONLY, 0, 0, 0).unwrap();
            prefetch_range(handle, size as i64 - 100, 100, &mut transport).unwrap();
            let mut bytes = [0; 100];
            assert_eq!(read(handle, size as i64 - 100, &mut bytes, &mut transport), Ok(100));
            assert_eq!(bytes, [86; 100]);
            release_handle(handle);
        }
        assert_eq!(statfs(b"/").unwrap().f_bfree, before.f_bfree);
        ROOTFS.with(|state| {
            assert_eq!(state.archive_readers.len(), 2);
            for archive in state.archives.values() {
                assert!(archive.members.is_empty());
            }
        });
    }

    #[test]
    fn archive_directory_cache_evicts_old_metadata() {
        use crate::block_source::BlockSource;
        let _guard = TestGuard::acquire();
        let source = crate::zip_stream::fixtures::Archive::new(b"file", 100, None);
        for archive in 1..=70 {
            assert_eq!(streamed_archive_entry(archive, source.len(), b"file", &source).unwrap().uncompressed_size, 100);
        }
        ROOTFS.with(|state| {
            assert_eq!(state.archive_directories.len(), 64);
            assert_eq!(state.archive_directories[0].0, 7);
            assert!(state.archive_directories.iter().map(|(_, directory)| directory.retained_bytes()).sum::<usize>()
                <= crate::zip_stream::DIRECTORY_CACHE_BYTES);
        });
    }

    #[test]
    fn saved_disk_archive_rejection_invalidates_decoder_and_raw_proofs() {
        let _guard = TestGuard::acquire();
        let directory = crate::zip::read_central_directory(TINY_ZIP).unwrap();
        let entry = directory.iter().find(|entry| entry.name == b"bin/big.txt").unwrap();
        let member = crate::zip::extract(TINY_ZIP, entry).unwrap();
        let mut image = ImageBuilder::new();
        image.archive(7, TINY_ZIP.len() as u64, &archive_uri(7), &crate::sdef::digest_of(TINY_ZIP), b"");
        for (name, expected) in [(b"good".as_slice(), crate::sdef::digest_of(&member)), (b"bad".as_slice(), crate::sdef::digest_of(&member))] {
            image.member(ImageBuilder::ROOT, name, 0o600, member.len() as u64, 7, b"bin/big.txt", &expected);
        }
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let ready = core::cell::Cell::new(true);
        let discards = core::cell::Cell::new(0);
        let mut transport = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Deferred { offset, .. } if ready.get() => {
                let offset = offset as usize;
                let count = bytes.len().min(TINY_ZIP.len().saturating_sub(offset));
                bytes[..count].copy_from_slice(&TINY_ZIP[offset..offset + count]);
                Ok(count)
            }
            ByteReq::Deferred { .. } => Err(Errno::EAGAIN),
            ByteReq::DiscardDeferred { uri } => { let _ = crate::resolved::forget(&uri, 0); ready.set(false); discards.set(discards.get() + 1); Ok(0) }
            _ => Err(Errno::EIO),
        };
        crate::resolved::record_for_test(&archive_uri(7), TINY_ZIP);
        let good = open(b"/good", O_RDONLY, 0, 0, 0).unwrap();
        let bad = open(b"/bad", O_RDONLY, 0, 0, 0).unwrap();
        prefetch_range(good, 0, 1, &mut transport).unwrap();
        ROOTFS.with(|state| assert!(!state.archive_readers.is_empty()));
        // Discarding the archive's bytes drops its decoders, directory,
        // cached chunks and arrival record with them.
        ROOTFS.with(|state| state.invalidate_verified_uri(&archive_uri(7)));
        let _ = crate::resolved::forget(&archive_uri(7), 0);
        ROOTFS.with(|state| {
            assert!(state.archive_readers.is_empty());
            assert!(state.archive_directories.is_empty());
            assert!(state.archive_verified_reads.copy_at(7, crate::sdef::digest_of(TINY_ZIP), TINY_ZIP.len() as u64, 0, &mut [0]).is_none());
        });
        assert_eq!(crate::resolved::arrival(&archive_uri(7)), None);
        // The next transfer delivers other bytes: refused, and discarded.
        crate::resolved::record_digest_for_test(&archive_uri(7),
            crate::resolved::Arrival { length: TINY_ZIP.len() as u64, digest: [8; 32] });
        assert_eq!(read(bad, 0, &mut [0xaa; 1], &mut transport), Err(Errno::EIO));
        assert_eq!(discards.get(), 1);
        assert_eq!(crate::resolved::arrival(&archive_uri(7)), None);
        assert_eq!(prefetch_range(good, 0, 1, &mut transport), Err(Errno::EAGAIN));
        release_handle(good);
        release_handle(bad);
    }

    #[test]
    fn saved_disk_verified_uri_rejection_invalidates_other_file_prefetch_proofs() {
        let _guard = TestGuard::acquire();
        let size = 8192;
        let uri = blob_uri(321);
        let mut image = ImageBuilder::new();
        for (name, byte) in [(b"good".as_slice(), 7), (b"bad".as_slice(), 8)] {
            image.deferred(ImageBuilder::ROOT, name, 0o600, size as u64, &uri, &crate::sdef::digest_of(&vec![byte; size]));
        }
        let image = image.finish();
        load_image(image.len() as u64, &mut image_host(&image)).unwrap();
        mount_loaded_image(&image);
        let ready = core::cell::Cell::new(true);
        let mut source = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Deferred { uri, offset, .. } if ready.get() => {
                arrive(&uri, &vec![7; size]);
                let count = bytes.len().min(size.saturating_sub(offset as usize));
                bytes[..count].fill(7);
                Ok(count)
            }
            ByteReq::Deferred { .. } => Err(Errno::EAGAIN),
            ByteReq::DiscardDeferred { .. } => { ready.set(false); Ok(0) }
            _ => Err(Errno::EIO),
        };
        let good = open(b"/good", O_RDONLY, 0, 0, 0).unwrap();
        let bad = open(b"/bad", O_RDONLY, 0, 0, 0).unwrap();
        assert_eq!(read(good, 0, &mut [0; 1], &mut source), Ok(1));
        assert_eq!(read(bad, 0, &mut [0; 1], &mut source), Err(Errno::EIO));
        assert_eq!(prefetch_range(good, 0, 1, &mut source), Err(Errno::EAGAIN));
        ready.set(true);
        prefetch_range(good, 0, 1, &mut source).unwrap();
        assert_eq!(read(good, 0, &mut [0; 1], &mut source), Ok(1));
        release_handle(good);
        release_handle(bad);
    }

    #[test]
    fn chmod_chown_and_symlink_creation() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        chmod(b"/usr/bin/hello", 0o600).unwrap();
        assert_eq!(lstat(b"/usr/bin/hello").unwrap().st_mode & 0o7777, 0o600);
        chown(b"/usr/bin/hello", 5, 6, false).unwrap();
        let st = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!((st.st_uid, st.st_gid), (5, 6));
        // -1 leaves a field unchanged.
        chown(b"/usr/bin/hello", u32::MAX, 9, false).unwrap();
        let st = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!((st.st_uid, st.st_gid), (5, 9));
        // chown clears set-uid when asked.
        chmod(b"/usr/bin/hello", 0o4755).unwrap();
        chown(b"/usr/bin/hello", 1, 1, true).unwrap();
        assert_eq!(lstat(b"/usr/bin/hello").unwrap().st_mode & 0o7777, 0o0755);

        symlink(b"../lib/x", b"/usr/bin/newlink", 7, 8).unwrap();
        let mut buf = [0u8; 32];
        let n = readlink(b"/usr/bin/newlink", &mut buf).unwrap();
        assert_eq!(&buf[..n], b"../lib/x");
        // A symlink's OWN metadata, which nothing asserted before: mutation
        // testing showed `symlink` could hand out any mode and the whole suite
        // stayed green. Modes were checked for directories and files and never
        // for a symlink. It matters beyond tidiness -- VFS image builders
        // create symlinks in bulk (the shipped shell image carries thousands),
        // so an unasserted mode is a silent difference in a published image.
        let st = lstat(b"/usr/bin/newlink").unwrap();
        assert_eq!(
            st.st_mode & 0o7777,
            0o777,
            "a symlink is lrwxrwxrwx; its mode is not the creator's umask business",
        );
        assert_eq!((st.st_uid, st.st_gid), (7, 8), "symlink ownership comes from the caller");
        assert_eq!(symlink(b"y", b"/usr/bin/newlink", 0, 0).unwrap_err(), Errno::EEXIST);
    }

    #[test]
    fn open_o_trunc_on_a_lazy_member_truncates_it_like_any_other_file() {
        let _g = TestGuard::acquire();
        // A lazy member `/g` of archive 7, 999 bytes, placed directly.
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        declare_archive(7, 1234).unwrap();
        insert_lazy_file(b"/g", 7, b"bin/g", 999, 0o644, 0, 0, 2, b"", b"", b"").unwrap();

        // This once asserted `ENOSYS`, on the grounds that
        // truncating would "silently convert it into an empty writable file
        // ... and hand back fabricated success". That is a description of what
        // `O_TRUNC` MEANS: the file becomes empty, and what its bytes used to
        // be backed by stops mattering the moment they stop existing. Nothing
        // is fabricated, because nothing was promised -- a truncating open
        // never needed the content.
        //
        // It cost the derived image builders. Replacing `/usr/bin/node` with
        // eager bytes is a whole-file replace, and it failed `ENOSYS` in a
        // product build. It was also a host/kernel DIVERGENCE: the TypeScript
        // filesystem that used to serve `/` allowed the same truncate, so two
        // implementations of one filesystem disagreed about a POSIX operation.
        //
        // The case that genuinely cannot be served is a PARTIAL write, which
        // needs the old bytes, does not set `O_TRUNC`, and still reaches the
        // materialization path that cannot fetch them.
        let handle = open(b"/g", O_WRONLY | O_TRUNC, 0, 0, 0).expect("truncate succeeds");
        release_handle(handle);

        // It is now an ordinary empty file, and no longer claims a backing it
        // does not have.
        let st = lstat(b"/g").unwrap();
        assert_eq!(st.st_mode & S_IFMT, S_IFREG);
        assert_eq!(st.st_size, 0, "truncated to nothing");
        assert!(
            lazy_member_source(b"/g").is_err(),
            "a truncated file no longer names an archive member",
        );
    }

    #[test]
    fn special_socket_and_fifo_nodes() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/run", 0o755, 0, 0, 2).unwrap();
        mknod_special(b"/run/s.sock", 0o755, 7, 8, S_IFSOCK).unwrap();
        mknod_special(b"/run/f.fifo", 0o644, 0, 0, wasm_posix_shared::mode::S_IFIFO).unwrap();

        let s = lstat(b"/run/s.sock").unwrap();
        assert_eq!(s.st_mode & S_IFMT, S_IFSOCK);
        assert_eq!((s.st_uid, s.st_gid), (7, 8));
        assert_eq!(s.st_size, 0);
        let f = lstat(b"/run/f.fifo").unwrap();
        assert_eq!(f.st_mode & S_IFMT, wasm_posix_shared::mode::S_IFIFO);

        // A special node cannot be opened as a regular file.
        assert_eq!(open(b"/run/s.sock", O_RDONLY, 0, 0, 0).unwrap_err(), Errno::ENXIO);
        // Duplicate mknod is EEXIST.
        assert_eq!(
            mknod_special(b"/run/s.sock", 0o755, 0, 0, S_IFSOCK).unwrap_err(),
            Errno::EEXIST
        );

        // getdents lists both nodes.
        let mut buf = [0u8; 512];
        let (n, _c, _d) = getdents64(b"/run", &mut buf, 0, &[]).unwrap();
        assert!(buf[..n].windows(6).any(|w| w == b"s.sock"));
        assert!(buf[..n].windows(6).any(|w| w == b"f.fifo"));

        unlink(b"/run/s.sock").unwrap();
        assert_eq!(lstat(b"/run/s.sock").unwrap_err(), Errno::ENOENT);
    }

    #[test]
    fn utimensat_sets_times() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        utimensat(b"/usr/bin/hello", 100, 1, 200, 2, 300, 3).unwrap();
        let st = lstat(b"/usr/bin/hello").unwrap();
        assert_eq!((st.st_atime_sec, st.st_atime_nsec), (100, 1));
        assert_eq!((st.st_mtime_sec, st.st_mtime_nsec), (200, 2));
        assert_eq!((st.st_ctime_sec, st.st_ctime_nsec), (300, 3));
    }

    #[test]
    fn opendir_readdir_lists_children() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let h = opendir(b"/usr/bin").unwrap();
        assert!(is_rootfs_dir_handle(h));
        let mut names: alloc::vec::Vec<alloc::vec::Vec<u8>> = alloc::vec::Vec::new();
        let mut namebuf = [0u8; 256];
        while let Some((_ino, _dt, n)) = readdir(h, &mut namebuf).unwrap() {
            names.push(namebuf[..n].to_vec());
        }
        names.sort();
        assert_eq!(names, alloc::vec![b"hello".to_vec(), b"hi".to_vec()]);
        closedir(h).unwrap();
        assert_eq!(readdir(h, &mut namebuf).unwrap_err(), Errno::EBADF);
    }

    #[test]
    fn opendir_readdir_pages_a_wide_directory() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/wide", 0o755, 0, 0, 2).unwrap();
        for entry in 0..1024 {
            let path = alloc::format!("/wide/file-{entry:04}");
            insert_host_file(path.as_bytes(), entry, 0, 0o644, 0, 0, entry + 3).unwrap();
        }

        let handle = opendir(b"/wide").unwrap();
        let mut short = [0u8; 3];
        assert_eq!(readdir(handle, &mut short).unwrap_err(), Errno::EINVAL);
        let mut name = [0u8; 32];
        for entry in 0..1024 {
            let (ino, d_type, length) = readdir(handle, &mut name).unwrap().unwrap();
            assert_eq!(ino, entry + 3);
            assert_eq!(d_type, DT_REG);
            assert_eq!(&name[..length], alloc::format!("file-{entry:04}").as_bytes());
        }
        assert_eq!(readdir(handle, &mut name).unwrap(), None);
        assert_eq!(readdir(handle, &mut name).unwrap(), None);
        closedir(handle).unwrap();
    }

    #[test]
    fn opendir_keeps_an_unlinked_directory_alive_until_close() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/empty", 0o755, 0, 0, 2).unwrap();
        let inode_idx = ROOTFS.with(|state| {
            state.walk(state.root.unwrap(), &[b"empty".as_slice()]).unwrap()
        });
        let handle = opendir(b"/empty").unwrap();
        rmdir(b"/empty").unwrap();
        assert_eq!(lstat(b"/empty").unwrap_err(), Errno::ENOENT);
        assert!(ROOTFS.with(|state| state.get(inode_idx).is_some()));
        assert_eq!(readdir(handle, &mut [0u8; 32]).unwrap(), None);
        closedir(handle).unwrap();
        assert!(!ROOTFS.with(|state| state.get(inode_idx).is_some()));
    }

    #[test]
    fn getdents64_injects_dot_entries() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let mut buf = [0u8; 512];
        let (written, _cookie, _done) = getdents64(b"/usr/bin", &mut buf, 0, &[]).unwrap();
        assert!(written > 0);
        // The listing starts with "." and "..", each with its own inode.
        let inode = |record: usize| u64::from_le_bytes(buf[record..record + 8].try_into().unwrap());
        assert_eq!(inode(0), lstat(b"/usr/bin").unwrap().st_ino);
        assert_eq!(inode(24), lstat(b"/usr").unwrap().st_ino);
        assert_ne!(inode(0), inode(24));
        // The raw buffer should contain the child names too.
        let hay = &buf[..written];
        assert!(hay.windows(5).any(|w| w == b"hello"));
        assert!(hay.windows(2).any(|w| w == b"hi"));
    }

    #[test]
    fn getdents64_injects_and_dedups_root_virtuals() {
        let _g = TestGuard::acquire();
        // A root with a real `bin` dir but no `dev`/`proc` (those are synthetic
        // kernel mounts, injected via `extra`), plus a name that collides with an
        // injected virtual to exercise dedup.
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/bin", 0o755, 0, 0, 2).unwrap();
        insert_base_dir(b"/dev", 0o755, 0, 0, 3).unwrap(); // already present
        let extra: &[(&[u8], u8, u64)] = &[(b"dev", 4, 2), (b"proc", 4, 2)];
        let mut buf = [0u8; 512];
        let (written, _c, _d) = getdents64(b"/", &mut buf, 0, extra).unwrap();
        let hay = &buf[..written];
        assert!(hay.windows(3).any(|w| w == b"bin"));
        assert!(hay.windows(4).any(|w| w == b"proc")); // injected
        // `dev` present exactly once (the base entry; the injected one is deduped).
        let dev_hits = (0..hay.len().saturating_sub(2))
            .filter(|&i| &hay[i..i + 3] == b"dev")
            .count();
        assert_eq!(dev_hits, 1, "dev should appear once, not duplicated");
    }

    #[test]
    fn getdents64_removing_returned_entries_does_not_skip_survivors() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/removing", 0o755, 0, 0, 2).unwrap();
        for entry in 0..128 {
            let path = alloc::format!("/removing/file-{entry:04}");
            insert_host_file(path.as_bytes(), entry, 0, 0o644, 0, 0, entry + 3).unwrap();
        }
        let mut cookie = 0;
        let mut removed = Vec::new();
        loop {
            let mut buffer = [0; 80];
            let (length, next, done) = getdents64(b"/removing", &mut buffer, cookie, &[]).unwrap();
            let mut position = 0;
            while position < length {
                let record = &buffer[position..length];
                let size = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
                let name = &record[19..size];
                let name = &name[..name.iter().position(|&byte| byte == 0).unwrap()];
                if name != b"." && name != b".." {
                    let mut path = b"/removing/".to_vec();
                    path.extend_from_slice(name);
                    unlink(&path).unwrap();
                    removed.push(name.to_vec());
                }
                position += size;
            }
            cookie = next;
            if done { break; }
        }
        assert_eq!(removed.len(), 128, "every unchanged survivor must be returned");
        rmdir(b"/removing").unwrap();
    }

    #[test]
    fn getdents64_pages_a_wide_directory_without_losing_cookies() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/wide", 0o755, 0, 0, 2).unwrap();
        for entry in 0..1024 {
            let path = alloc::format!("/wide/file-{entry:04}");
            insert_host_file(path.as_bytes(), entry, 0, 0o644, 0, 0, entry + 3).unwrap();
        }

        let mut short = [0u8; 16];
        assert_eq!(
            getdents64(b"/wide", &mut short, 0, &[]).unwrap_err(),
            Errno::EINVAL
        );
        let mut buf = [0u8; 80];
        let mut cookie = 0;
        let mut names = Vec::new();
        loop {
            let (written, next_cookie, exhausted) =
                getdents64(b"/wide", &mut buf, cookie, &[]).unwrap();
            assert!(written > 0);
            assert!(next_cookie > cookie);
            let mut position = 0;
            while position < written {
                let record = &buf[position..written];
                let record_cookie = i64::from_le_bytes(record[8..16].try_into().unwrap());
                let record_len = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
                assert_eq!(record_cookie, names.len() as i64 + 1);
                assert!(record_len <= record.len());
                let name_len = record[19..record_len]
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap();
                names.push(record[19..19 + name_len].to_vec());
                position += record_len;
            }
            assert_eq!(position, written);
            cookie = next_cookie;
            if exhausted {
                break;
            }
        }
        assert_eq!(cookie, 1026);
        assert_eq!(names[0], b".");
        assert_eq!(names[1], b"..");
        for entry in 0..1024 {
            assert_eq!(names[entry + 2], alloc::format!("file-{entry:04}").as_bytes());
        }
        assert_eq!(
            getdents64(b"/wide", &mut buf, cookie, &[]).unwrap(),
            (0, cookie, true)
        );
        assert_eq!(
            getdents64(b"/wide", &mut buf, i64::MAX, &[]).unwrap(),
            (0, i64::MAX, true)
        );
    }

    /// List a mounted KIFS directory through one open description with a
    /// small buffer, calling `listed` with each name between calls. Returns
    /// every name and the entry lookups it took.
    fn page_kifs_directory(path: &[u8], buffer: usize, listed: impl Fn(&[u8])) -> (Vec<Vec<u8>>, usize) {
        use core::sync::atomic::Ordering;
        let before = crate::kifs_v3::NEXT_DIRENT_CALLS.load(Ordering::Relaxed);
        let mut buf = alloc::vec![0u8; buffer];
        let mut cookie = 0;
        let mut names = Vec::new();
        let handle = open_directory_handle(&crate::ofd::OfdPath::copy_from(path).unwrap()).unwrap();
        let mut resume = crate::ofd::DirectoryResume::new();
        loop {
            let (written, next, exhausted) =
                getdents_for_handle(handle, &mut buf, cookie, &[], &mut resume).unwrap();
            let seen = names.len();
            let mut position = 0;
            while position < written {
                let record = &buf[position..written];
                assert_eq!(i64::from_le_bytes(record[8..16].try_into().unwrap()), names.len() as i64 + 1);
                let size = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
                let name = &record[19..size];
                names.push(name[..name.iter().position(|&byte| byte == 0).unwrap()].to_vec());
                position += size;
            }
            cookie = next;
            names[seen..].iter().for_each(|name| listed(name));
            if exhausted { break; }
        }
        release_handle(handle);
        let lookups = crate::kifs_v3::NEXT_DIRENT_CALLS.load(Ordering::Relaxed) - before;
        (names, lookups)
    }

    #[test]
    fn kifs_getdents64_resumes_where_it_stopped_instead_of_rewalking() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        mkdir(b"/wide", 0o755, 0, 0).unwrap();
        let entries = 1024;
        for entry in 0..entries {
            let path = alloc::format!("/wide/file-{entry:04}");
            release_handle(create(path.as_bytes()));
        }
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let identity = [23; 32];
        stage_kifs_v3(storage.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS, identity, no_bytes()).unwrap();
        mount_kifs_v3(Box::new(storage), identity).unwrap();

        // Two or three entries per call: hundreds of calls over one directory.
        let (names, lookups) = page_kifs_directory(b"/wide", 80, |_| {});
        assert_eq!(names.len(), entries as usize + 2);
        assert_eq!(names[0], b".");
        assert_eq!(names[1], b"..");
        for entry in 0..entries as usize {
            assert_eq!(names[entry + 2], alloc::format!("file-{entry:04}").as_bytes());
        }
        // Each call resumes at its cookie: a lookup per entry and one per
        // call, not a walk from the first entry (about N^2/4 here).
        assert!(lookups <= 2 * entries as usize, "{lookups} lookups for {entries} entries");

        // Seeking back to an earlier cookie still walks to it.
        let mut buf = [0u8; 80];
        let (written, _, _) = getdents64(b"/wide", &mut buf, 500, &[]).unwrap();
        assert!(written > 0);
        let size = u16::from_le_bytes(buf[16..18].try_into().unwrap()) as usize;
        assert_eq!(&buf[19..19 + 9], b"file-0498");
        assert!(size <= written);

        // Removing the files as they are listed skips none, whatever else
        // lists the directory meanwhile.
        let (names, _) = page_kifs_directory(b"/wide", 80, |name| {
            if name.starts_with(b".") { return; }
            unlink(&[b"/wide/", name].concat()).unwrap();
            page_kifs_directory(b"/wide", 4096, |_| {});
        });
        assert_eq!(names.len(), entries as usize + 2);
        let (names, _) = page_kifs_directory(b"/wide", 80, |_| {});
        assert_eq!(names.len(), 2);
    }

    /// One open directory of a mounted volume. `next` gives the entries of one
    /// call, each with the position after it.
    struct OpenDirectory {
        handle: i64,
        resume: crate::ofd::DirectoryResume,
        position: i64,
    }

    impl OpenDirectory {
        fn open(path: &[u8]) -> Self {
            let path = crate::ofd::OfdPath::copy_from(path).unwrap();
            let handle = open_directory_handle(&path).unwrap();
            Self { handle, resume: crate::ofd::DirectoryResume::new(), position: 0 }
        }

        fn next(&mut self, buffer: usize) -> Vec<(Vec<u8>, i64)> {
            let mut buf = alloc::vec![0u8; buffer];
            let (written, next, exhausted) =
                getdents_for_handle(self.handle, &mut buf, self.position, &[], &mut self.resume).unwrap();
            assert!(written > 0 || exhausted);
            self.position = next;
            let mut entries = Vec::new();
            let mut record = &buf[..written];
            while !record.is_empty() {
                let size = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
                let name = record[19..size].split(|&byte| byte == 0).next().unwrap();
                entries.push((name.to_vec(), i64::from_le_bytes(record[8..16].try_into().unwrap())));
                record = &record[size..];
            }
            entries
        }

        fn rest(&mut self) -> Vec<Vec<u8>> {
            let mut names = Vec::new();
            loop {
                let entries = self.next(4096);
                if entries.is_empty() { return names; }
                names.extend(entries.into_iter().map(|(name, _)| name));
            }
        }
    }

    fn mount_kifs_directory(entries: usize) {
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        mkdir(b"/wide", 0o755, 0, 0).unwrap();
        for entry in 0..entries {
            release_handle(create(alloc::format!("/wide/{entry:05}").as_bytes()));
        }
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        stage_kifs_v3(storage.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS, [23; 32], no_bytes()).unwrap();
        mount_kifs_v3(Box::new(storage), [23; 32]).unwrap();
    }

    /// `seekdir` to any position that `telldir` gave goes on after the name the
    /// position belongs to, whatever was removed or added since.
    #[test]
    fn kifs_directory_positions_stay_valid_while_the_directory_changes() {
        let _guard = TestGuard::acquire();
        mount_kifs_directory(60);
        let mut random = 0x9e37_79b9u32;
        let mut below = |limit: usize| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random as usize % limit
        };
        let mut present: alloc::collections::BTreeSet<Vec<u8>> =
            (0..60).map(|entry| alloc::format!("{entry:05}").into_bytes()).collect();
        let mut directory = OpenDirectory::open(b"/wide");
        // Positions, and the name each follows. All real names sort after "..".
        let mut told = alloc::vec![(2, b"..".to_vec())];
        assert_eq!(directory.next(48).last().unwrap().1, 2);
        let mut after = b"..".to_vec();
        for step in 0..4000 {
            match below(8) {
                0 => {
                    let name = alloc::format!("{:05}", below(60)).into_bytes();
                    if present.remove(&name) { unlink(&[b"/wide/", &name[..]].concat()).unwrap(); }
                }
                1 => {
                    let name = alloc::format!("{:05}", below(60)).into_bytes();
                    if present.insert(name.clone()) { release_handle(create(&[b"/wide/", &name[..]].concat())); }
                }
                2 => {
                    let (position, name) = told[below(told.len())].clone();
                    directory.position = position;
                    after = name;
                }
                _ => {
                    let entries = directory.next(32 * (1 + below(5)));
                    let expected: Vec<_> =
                        present.iter().filter(|name| **name > after).take(entries.len().max(1)).cloned().collect();
                    let names: Vec<_> = entries.iter().map(|(name, _)| name.clone()).collect();
                    assert_eq!(names, expected, "step {step}, after {after:?}");
                    if let Some((name, position)) = entries.last() {
                        assert_eq!(*position, directory.position);
                        after = name.clone();
                    }
                    told.extend(entries.into_iter().map(|(name, position)| (position, name)));
                }
            }
        }
        release_handle(directory.handle);
    }

    #[test]
    fn kifs_directory_positions_count_entries_where_too_many_names_were_listed() {
        let _guard = TestGuard::acquire();
        let entries = 6_000;
        mount_kifs_directory(entries);
        let mut directory = OpenDirectory::open(b"/wide");
        assert_eq!(directory.rest().len(), entries + 2);
        // The directory did not change, so counting is exact.
        for entry in [0, 1, 777, 3_001, 5_998, entries - 1] {
            directory.position = entry as i64 + 2;
            assert_eq!(directory.next(32)[0].0, alloc::format!("{entry:05}").as_bytes());
        }
        // After removals every name that is left is still listed once.
        for entry in (0..entries).step_by(2) {
            unlink(alloc::format!("/wide/{entry:05}").as_bytes()).unwrap();
        }
        directory.position = 0;
        assert_eq!(directory.rest().len(), entries / 2 + 2);
        directory.position = 0;
        assert_eq!(directory.rest().len(), entries / 2 + 2);
        release_handle(directory.handle);
    }

    #[test]
    fn getdents64_virtual_cookies_survive_real_root_mutation() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/alpha", 0, 0, 0o644, 0, 0, 2).unwrap();
        insert_base_file(b"/dev", 0, 0, 0o644, 0, 0, 3).unwrap();
        let extra: &[(&[u8], u8, u64)] = &[
            (b"dev", DT_DIR as u8, 50),
            (b"proc", DT_DIR as u8, 51),
            (b"proc", DT_DIR as u8, 52),
            (b"tmp", DT_DIR as u8, 53),
        ];
        let mut buffer = [0; 256];
        let mut cookie = 0;
        let mut records = Vec::new();
        loop {
            let (length, next, done) = getdents64(b"/", &mut buffer, cookie, extra).unwrap();
            let mut position = 0;
            while position < length {
                let record = &buffer[position..length];
                let size = u16::from_le_bytes(record[16..18].try_into().unwrap()) as usize;
                let name = &record[19..size];
                let name = &name[..name.iter().position(|&byte| byte == 0).unwrap()];
                records.push((name.to_vec(), i64::from_le_bytes(record[8..16].try_into().unwrap()), u64::from_le_bytes(record[..8].try_into().unwrap())));
                position += size;
            }
            cookie = next;
            if done { break; }
        }
        assert_eq!(records.iter().map(|entry| entry.0.as_slice()).collect::<Vec<_>>(), [b".".as_slice(), b"..", b"proc", b"tmp", b"alpha", b"dev"]);
        assert_eq!(records[2].2, 51);
        assert_eq!(records[3].2, 53);
        assert_eq!(records[5].2, 3, "real entry wins over a synthetic mount name");
        let resume = records[2].1;
        unlink(b"/alpha").unwrap();
        insert_base_file(b"/new", 0, 0, 0o644, 0, 0, 4).unwrap();
        let (length, _, _) = getdents64(b"/", &mut buffer, resume, extra).unwrap();
        assert!(length >= 24);
        assert_eq!(&buffer[19..23], b"tmp\0");
    }

    #[test]
    fn getdents64_matches_shared_formatter_for_real_entries() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_file(b"/alpha", 0, 0, 0o644, 0, 0, 2).unwrap();
        insert_base_file(b"/dev", 0, 0, 0o644, 0, 0, 3).unwrap();
        insert_base_file(b"/omega", 0, 0, 0o644, 0, 0, 4).unwrap();
        let entries = alloc::vec![
            (b"alpha".to_vec(), DT_REG as u8, 2),
            (b"dev".to_vec(), DT_REG as u8, 3),
            (b"omega".to_vec(), DT_REG as u8, 4),
        ];
        for offset in 0..9 {
            for capacity in [0, 16, 24, 48, 72, 128, 256] {
                let mut actual = alloc::vec![0u8; capacity];
                let mut expected = alloc::vec![0u8; capacity];
                let actual_result = getdents64(b"/", &mut actual, offset, &[]);
                let expected_result = crate::procfs::write_virtual_dirents64(
                    &mut expected,
                    offset,
                    1,
                    1,
                    &entries,
                );
                assert_eq!(
                    actual_result, expected_result,
                    "offset={offset}, capacity={capacity}"
                );
                assert_eq!(actual, expected, "offset={offset}, capacity={capacity}");
            }
        }
    }

    #[test]
    fn is_dir_predicate() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        assert!(is_dir(b"/usr/bin"));
        assert!(!is_dir(b"/usr/bin/hello"));
        assert!(!is_dir(b"/nope"));
    }

    #[test]
    fn duplicate_insert_is_eexist_and_missing_parent_enoent() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/a", 0o755, 0, 0, 2).unwrap();
        assert_eq!(insert_base_dir(b"/a", 0o755, 0, 0, 9).unwrap_err(), Errno::EEXIST);
        assert_eq!(
            insert_base_file(b"/missing/child", 1, 1, 0o644, 0, 0, 9).unwrap_err(),
            Errno::ENOENT
        );
    }

    #[test]
    fn handle_bands_disjoint_from_tmpfs() {
        // A rootfs file/dir handle must not be misread as a tmpfs handle, and
        // vice versa, now that is_tmpfs_dir_handle is bounded.
        let rootfs_file = inode_to_file_handle(0);
        let rootfs_dir = iter_to_dir_handle(0);
        assert!(is_rootfs_file_handle(rootfs_file));
        assert!(is_rootfs_dir_handle(rootfs_dir));
        assert!(!crate::tmpfs::is_tmpfs_file_handle(rootfs_file));
        assert!(!crate::tmpfs::is_tmpfs_dir_handle(rootfs_file));
        assert!(!crate::tmpfs::is_tmpfs_file_handle(rootfs_dir));
        assert!(!crate::tmpfs::is_tmpfs_dir_handle(rootfs_dir));
    }

    #[test]
    fn read_file_at_reads_base_bytes_by_path() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        let mut buf = [0u8; 32];
        let n = read_file_at(b"/usr/bin/hello", 0, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"hello world");
        // Positioned read.
        let n = read_file_at(b"/usr/bin/hello", 6, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"world");
    }

    #[test]
    fn write_file_at_truncate_replaces_bytes_and_mode() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        let n = write_file_at(b"/usr/bin/hello", 0, b"NEW", 0o600, true, &mut blob).unwrap();
        assert_eq!(n, 3);
        let mut buf = [0u8; 32];
        // A reader that panics proves the replaced file is served from the
        // overlay, never re-fetched from the base blob.
        let mut panic_blob = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> {
            panic!("replaced file must be served from the overlay");
        };
        let n = read_file_at(b"/usr/bin/hello", 0, &mut buf, &mut panic_blob).unwrap();
        assert_eq!(&buf[..n], b"NEW");
        assert_eq!(lstat(b"/usr/bin/hello").unwrap().st_mode & 0o7777, 0o600);
    }

    #[test]
    fn write_file_at_partial_over_base_keeps_untouched_tail() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        // Non-truncating positioned write copies the base file into the overlay
        // and overwrites only the tail, keeping the leading bytes intact.
        let n = write_file_at(b"/usr/bin/hello", 6, b"WORLD", 0o644, false, &mut blob).unwrap();
        assert_eq!(n, 5);
        let mut buf = [0u8; 32];
        let n = read_file_at(b"/usr/bin/hello", 0, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"hello WORLD");
    }

    #[test]
    fn write_file_at_creates_absent_file() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let (mut blob, _) = make_byte_source(alloc::vec![], alloc::vec::Vec::new());
        let n = write_file_at(b"/usr/bin/fresh", 0, b"data", 0o644, true, &mut blob).unwrap();
        assert_eq!(n, 4);
        let mut buf = [0u8; 32];
        let n = read_file_at(b"/usr/bin/fresh", 0, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"data");
        assert_eq!(lstat(b"/usr/bin/fresh").unwrap().st_mode & 0o7777, 0o644);
    }

    #[test]
    fn checked_parent_creation_makes_directories_and_resolves_existing_aliases() {
        let _guard = TestGuard::acquire();
        let image = tiny_image();
        for saved in [false, true] {
            load_image(image.len() as u64, image_host(image)).unwrap();
            if saved { mount_loaded_image(image); }
            assert_eq!(mkdir_parents_checked(b"/etc/ssl/certs/ca", 0o750, 22, 33), Ok(3));
            symlink(b"/etc/ssl/certs", b"/cert-alias", 0, 0).unwrap();
            assert_eq!(mkdir_parents_checked(b"/cert-alias/nested/file", 0o750, 22, 33), Ok(1));
            assert_eq!(mkdir_parents_checked(b"/cert-alias/nested/file", 0o755, 0, 0), Ok(0));
            let metadata = lstat(b"/etc/ssl/certs/nested").unwrap();
            assert_eq!((metadata.st_uid, metadata.st_gid, metadata.st_mode & 0o7777), (22, 33, 0o750));
        }
    }

    #[test]
    fn checked_parent_creation_reports_errors_without_unadmitted_scratch() {
        let _guard = TestGuard::acquire();
        let image = tiny_image();
        load_image(image.len() as u64, image_host(image)).unwrap();
        let before = io_budget_usage().0;
        {
            let _budget = crate::io_buffer::test_budget(before);
            assert_eq!(mkdir_parents_checked(b"/blocked/file", 0o755, 0, 0), Err(Errno::ENOMEM));
            assert_eq!(mkdir_parents(b"/blocked/file", 0o755, 0, 0), 0);
            assert_eq!(mkdir_parents_checked(b"/file", 0o755, 0, 0), Ok(0));
        }
        assert_eq!(io_budget_usage().0, before);
        assert!(!is_dir(b"/blocked"));
        assert_eq!(mkdir_parents_checked(b"/hello.txt/file", 0o755, 0, 0), Err(Errno::ENOTDIR));
        symlink(b"/loop-b", b"/loop-a", 0, 0).unwrap();
        symlink(b"/loop-a", b"/loop-b", 0, 0).unwrap();
        assert_eq!(mkdir_parents_checked(b"/loop-a/file", 0o755, 0, 0), Err(Errno::ELOOP));
    }

    #[test]
    fn write_file_at_needs_its_parents_and_mkdir_parents_supplies_them() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let (mut blob, _) = make_byte_source(alloc::vec![], alloc::vec::Vec::new());

        // The gap, stated as a fact rather than as reasoning.
        assert_eq!(
            write_file_at(
                b"/etc/ssl/certs/ca-certificates.crt",
                0,
                b"-----BEGIN CERTIFICATE-----\n",
                0o644,
                true,
                &mut blob,
            ),
            Err(Errno::ENOENT),
        );

        // And the capability that closes it, from the same code the foreign
        // mount points use.
        assert_eq!(
            mkdir_parents(b"/etc/ssl/certs/ca-certificates.crt", 0o755, 0, 0),
            3,
        );
        let n = write_file_at(
            b"/etc/ssl/certs/ca-certificates.crt",
            0,
            b"-----BEGIN CERTIFICATE-----\n",
            0o644,
            true,
            &mut blob,
        )
        .unwrap();
        assert_eq!(n, 28);
        assert!(is_dir(b"/etc/ssl/certs"));
        assert_eq!(
            lstat(b"/etc/ssl/certs/ca-certificates.crt").unwrap().st_mode & 0o7777,
            0o644,
        );
    }

    /// Minimal RXPT record: (kind, mode, uid, gid, mtime_sec, size, path, target).
    #[allow(clippy::type_complexity)]
    fn parse_export(buf: &[u8]) -> Vec<(u8, u32, u32, u32, u64, u64, Vec<u8>, Vec<u8>)> {
        let mut pos = 0usize;
        let rd_u32 = |b: &[u8], p: &mut usize| {
            let v = u32::from_le_bytes(b[*p..*p + 4].try_into().unwrap());
            *p += 4;
            v
        };
        let rd_u64 = |b: &[u8], p: &mut usize| {
            let v = u64::from_le_bytes(b[*p..*p + 8].try_into().unwrap());
            *p += 8;
            v
        };
        assert_eq!(rd_u32(buf, &mut pos), EXPORT_MAGIC);
        assert_eq!(rd_u32(buf, &mut pos), EXPORT_VERSION);
        let count = rd_u32(buf, &mut pos);
        let mut out = Vec::new();
        for _ in 0..count {
            let kind = buf[pos];
            pos += 1;
            let mode = rd_u32(buf, &mut pos);
            let uid = rd_u32(buf, &mut pos);
            let gid = rd_u32(buf, &mut pos);
            let mtime_sec = rd_u64(buf, &mut pos);
            let _mtime_nsec = rd_u32(buf, &mut pos);
            let size = rd_u64(buf, &mut pos);
            let path_len = rd_u32(buf, &mut pos) as usize;
            let path = buf[pos..pos + path_len].to_vec();
            pos += path_len;
            let target_len = rd_u32(buf, &mut pos) as usize;
            let target = buf[pos..pos + target_len].to_vec();
            pos += target_len;
            out.push((kind, mode, uid, gid, mtime_sec, size, path, target));
        }
        assert_eq!(pos, buf.len(), "export buffer had trailing bytes");
        out
    }

    #[test]
    fn export_tree_serializes_overlay_tree_preorder() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        // Copy-on-write `/usr/bin/hello` so it reports as a COW file, not base.
        let (mut blob, _) =
            make_byte_source(alloc::vec![(42u64, b"hello world".to_vec())], alloc::vec::Vec::new());
        write_file_at(b"/usr/bin/hello", 0, b"NEW", 0o600, true, &mut blob).unwrap();

        let buf = export_tree();
        let records = parse_export(&buf);
        let paths: Vec<&[u8]> = records.iter().map(|r| r.6.as_slice()).collect();
        assert_eq!(
            paths,
            alloc::vec![
                &b"/"[..],
                &b"/etc-issue-blob-empty"[..],
                &b"/usr"[..],
                &b"/usr/bin"[..],
                &b"/usr/bin/hello"[..],
                &b"/usr/bin/hi"[..],
            ]
        );
        // Kinds: root+usr+bin dirs, one base file, the COW file, the symlink.
        assert_eq!(records[0].0, EXPORT_KIND_DIR); // /
        assert_eq!(records[1].0, EXPORT_KIND_BASE_REGULAR); // /etc-issue-blob-empty
        assert_eq!(records[2].0, EXPORT_KIND_DIR); // /usr
        assert_eq!(records[3].0, EXPORT_KIND_DIR); // /usr/bin
        assert_eq!(records[4].0, EXPORT_KIND_COW_REGULAR); // /usr/bin/hello (COW)
        assert_eq!(records[5].0, EXPORT_KIND_SYMLINK); // /usr/bin/hi
        // COW file carries the overlay-authoritative mode (0o600) and size (3).
        assert_eq!(records[4].1, 0o600);
        assert_eq!(records[4].5, 3);
        // Symlink carries its target bytes.
        assert_eq!(records[5].7, b"hello");
        // mtime preserved (TestGuard pins now to 1000s).
        assert_eq!(records[0].4, 1000);
    }

    #[test]
    fn lazy_metadata_enumeration_borrows_a_wide_cohort_and_preserves_wire_bytes() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/nested", 0o755, 0, 0, 2).unwrap();
        declare_archive(7, 999).unwrap();
        set_archive_source(7, b"https://x/archive.zip", &[9; 32]).unwrap();
        set_archive_payload(7, b"archive-description").unwrap();
        insert_lazy_file(b"/nested/member", 7, b"inside", 17, 0o640, 4, 5, 3, b"", &[8; 32], b"member-description").unwrap();
        for index in 0..1000 {
            let path = alloc::format!("/deferred-{index:04}-{}", "n".repeat(180));
            insert_lazy_file(path.as_bytes(), 0, b"", 23, 0o600, 4, 5,
                100 + index, b"https://x/file", &[7; 32], &[6; 64]).unwrap();
        }
        fn bytes(output: &mut Vec<u8>, value: &[u8]) {
            output.extend_from_slice(&(value.len() as u32).to_le_bytes());
            output.extend_from_slice(value);
        }
        let files = lazy_entries();
        let archives = archive_descriptions();
        let mut expected = Vec::new();
        expected.extend_from_slice(&(files.len() as u32).to_le_bytes());
        expected.extend_from_slice(&(archives.len() as u32).to_le_bytes());
        for file in files {
            bytes(&mut expected, &file.path);
            expected.extend_from_slice(&file.ino.to_le_bytes());
            expected.extend_from_slice(&file.size.to_le_bytes());
            expected.extend_from_slice(&file.archive_id.to_le_bytes());
            for value in [&file.source_path[..], &file.payload, &file.uri, &file.digest] { bytes(&mut expected, value); }
        }
        for (id, size, uri, digest, payload) in archives {
            expected.extend_from_slice(&id.to_le_bytes());
            expected.extend_from_slice(&size.to_le_bytes());
            for value in [&payload[..], &uri, &digest] { bytes(&mut expected, value); }
        }
        assert!(expected.len() > 64 * 1024);
        let before = io_budget_usage().0;
        {
            let _budget = crate::io_buffer::test_budget(before + 64 * 1024);
            assert_eq!(serialize_lazy_entries(None), Ok(expected.len()));
            assert_eq!(io_budget_usage().0, before);
            let mut output = vec![0; expected.len()];
            assert_eq!(serialize_lazy_entries(Some(&mut output)), Ok(expected.len()));
            assert_eq!(output, expected);
            assert_eq!(io_budget_usage().0, before);
            let mut small = vec![0xCC; expected.len() - 1];
            assert_eq!(serialize_lazy_entries(Some(&mut small)), Err(Errno::ERANGE));
            assert!(small.iter().all(|byte| *byte == 0xCC));
        }
        let _budget = crate::io_buffer::test_budget(before);
        let mut output = [0xCC; 31];
        assert_eq!(serialize_lazy_entries(None), Err(Errno::ENOMEM));
        assert_eq!(serialize_lazy_entries(Some(&mut output)), Err(Errno::ENOMEM));
        assert_eq!(output, [0xCC; 31]);
        assert_eq!(io_budget_usage().0, before);
    }

    #[test]
    fn archive_payload_cohort_ownership_survives_return_and_releases_its_admission() {
        let _guard = TestGuard::acquire();
        declare_archive(7, 999).unwrap();
        set_archive_payload(7, &[3; 4096]).unwrap();
        let before = io_budget_usage().0;
        let payloads = archive_payloads().unwrap();
        assert_eq!(payloads[0].0, 7);
        assert_eq!(payloads[0].1, [3; 4096]);
        assert!(io_budget_usage().0 >= before + 8192);
        drop(payloads);
        assert_eq!(io_budget_usage().0, before);
        let payload = archive_payload(7).unwrap().unwrap();
        assert_eq!(payload, [3; 4096]);
        assert!(io_budget_usage().0 >= before + 8192);
        drop(payload);
        assert_eq!(io_budget_usage().0, before);
        let _budget = crate::io_buffer::test_budget(before);
        assert_eq!(archive_payloads(), Err(Errno::ENOMEM));
        assert_eq!(archive_payload(7), Err(Errno::ENOMEM));
        assert_eq!(archive_payload(8), Ok(None));
        assert_eq!(archive_size(7), Some(999));
        assert_eq!(io_budget_usage().0, before);
    }

    #[test]
    fn metadata_export_streams_a_wide_tree_without_retaining_the_encoded_namespace() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        mkdir(b"/wide", 0o755, 0, 0).unwrap();
        for index in 0..1000 {
            let path = alloc::format!("/wide/{index:04}-{}", "n".repeat(200));
            write_file_at(path.as_bytes(), 0, b"", 0o640, true, no_bytes()).unwrap();
        }
        let expected = export_tree();
        assert!(expected.len() > 64 * 1024);
        let before = io_budget_usage().0;
        let _budget = crate::io_buffer::test_budget(before + 64 * 1024);
        let mut actual = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let count = export_tree_read(actual.len() as i64, &mut chunk).unwrap();
            assert_eq!(io_budget_usage().0, before);
            if count == 0 { break; }
            actual.extend_from_slice(&chunk[..count]);
            assert!(actual.len() <= expected.len());
        }
        assert_eq!(actual, expected);
        assert!(EXPORT_CACHE.with(|slot| slot.is_none()));
        assert!(core::mem::size_of::<metadata_export::TreeSummary>() <= 3 * core::mem::size_of::<usize>());
    }

    #[test]
    fn metadata_export_refusal_preserves_output_and_releases_stream_authority() {
        let _guard = TestGuard::acquire();
        build_sample_tree();
        let before = io_budget_usage().0;
        let mut output = [0xCC; 17];
        {
            let _budget = crate::io_buffer::test_budget(before);
            assert_eq!(export_tree_read(0, &mut output), Err(Errno::ENOMEM));
            assert_eq!(output, [0xCC; 17]);
            assert!(EXPORT_CACHE.with(|slot| slot.is_none()));
            assert_eq!(io_budget_usage().0, before);
        }
        assert_eq!(export_tree_read(0, &mut output), Ok(output.len()));
        reset_image_export();
        output.fill(0xCC);
        assert_eq!(export_tree_read(1, &mut output), Ok(0));
        assert_eq!(output, [0xCC; 17]);
        assert_eq!(export_tree_read(0, &mut output), Ok(output.len()));
        assert_eq!(export_tree_read((1i64 << 32) + 17, &mut output), Ok(0));
        assert!(EXPORT_CACHE.with(|slot| slot.is_none()));
    }

    #[test]
    fn export_tree_read_chunks_match_whole_buffer() {
        let _g = TestGuard::acquire();
        build_sample_tree();
        let whole = export_tree();
        // Read the same bytes back in tiny chunks through the cached reader.
        let mut reassembled = Vec::new();
        let mut offset = 0i64;
        loop {
            let mut chunk = [0u8; 7];
            let n = export_tree_read(offset, &mut chunk).unwrap();
            if n == 0 {
                break;
            }
            reassembled.extend_from_slice(&chunk[..n]);
            offset += n as i64;
        }
        assert_eq!(reassembled, whole);
    }

    #[test]
    fn read_file_at_follows_final_symlink() {
        // /bin/dash is a real base file; /bin/sh -> dash (relative). A
        // host-facing read of the symlink must serve dash's bytes, not ELOOP.
        // This is the popen("/bin/sh") exec-materialize path (gap G7).
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/bin", 0o755, 0, 0, 2).unwrap();
        insert_host_file(b"/bin/dash", 50, 5, 0o755, 0, 0, 3).unwrap();
        insert_base_symlink(b"/bin/sh", b"dash", 0o777, 0, 0, 4).unwrap();
        let (mut blob, _) = make_byte_source(alloc::vec![(50u64, b"DASH!".to_vec())], alloc::vec::Vec::new());
        let mut buf = [0u8; 32];
        let n = read_file_at(b"/bin/sh", 0, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"DASH!");
    }

    #[test]
    fn read_file_at_follows_symlink_chain_and_absolute_target() {
        // /a -> /b (absolute) -> c (relative to /) -> file. Every hop must be
        // followed to the terminal regular file.
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/c", 60, 3, 0o644, 0, 0, 2).unwrap();
        insert_base_symlink(b"/b", b"c", 0o777, 0, 0, 3).unwrap();
        insert_base_symlink(b"/a", b"/b", 0o777, 0, 0, 4).unwrap();
        let (mut blob, _) = make_byte_source(alloc::vec![(60u64, b"XYZ".to_vec())], alloc::vec::Vec::new());
        let mut buf = [0u8; 32];
        let n = read_file_at(b"/a", 0, &mut buf, &mut blob).unwrap();
        assert_eq!(&buf[..n], b"XYZ");
    }

    #[test]
    fn a_dangling_symlink_is_itself_a_file_even_though_its_target_is_not() {
        // PORTED from a host symlink test ("lstat on dangling symlink
        // succeeds") that asserted it against the TypeScript filesystem this
        // module replaced. The kernel had every other symlink claim that test
        // made and not this one.
        //
        // The asymmetry is the whole of it: `lstat` answers about the LINK, so
        // a link to nothing is still a link and reports itself; anything that
        // follows the link reaches nothing and says ENOENT. A reader that
        // conflated them would make a broken alias invisible to `ls -l`, which
        // is exactly the state a user needs to see in order to fix it.
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_symlink(b"/dangling", b"/nonexistent", 0o777, 0, 0, 2).unwrap();

        let st = lstat(b"/dangling").expect("the link itself exists");
        assert_eq!(st.st_mode & S_IFMT, S_IFLNK);

        let (mut blob, _) = make_byte_source(alloc::vec::Vec::new(), alloc::vec::Vec::new());
        let mut buf = [0u8; 8];
        assert_eq!(
            read_file_at(b"/dangling", 0, &mut buf, &mut blob).unwrap_err(),
            Errno::ENOENT,
            "following it reaches nothing",
        );
    }

    #[test]
    fn unlink_removes_the_symlink_and_not_what_it_points_at() {
        // PORTED from a host symlink test ("unlink removes a dangling symlink
        // itself"). POSIX `unlink(2)` removes the directory entry the
        // path names; when that entry is a symlink it removes the LINK and
        // never follows it. The opposite behaviour is the dangerous one --
        // deleting an alias would silently delete the file it aliases -- and
        // nothing in the kernel asserted which way it goes.
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/target.txt", 70, 5, 0o644, 0, 0, 2).unwrap();
        insert_base_symlink(b"/link.txt", b"target.txt", 0o777, 0, 0, 3).unwrap();

        unlink(b"/link.txt").expect("unlink the alias");
        assert!(lstat(b"/link.txt").is_err(), "the alias is gone");
        assert_eq!(
            lstat(b"/target.txt").expect("the target survives").st_mode & S_IFMT,
            S_IFREG,
            "and it is still the file it always was",
        );

        // THE OTHER DIRECTION, which is what makes this about the link rather
        // than about unlink working at all: removing the TARGET leaves the
        // alias in place as a link, now dangling.
        insert_base_symlink(b"/link2.txt", b"target.txt", 0o777, 0, 0, 4).unwrap();
        unlink(b"/target.txt").expect("unlink the target");
        assert_eq!(
            lstat(b"/link2.txt").expect("the alias survives").st_mode & S_IFMT,
            S_IFLNK,
        );
    }

    #[test]
    fn read_file_at_self_loop_symlink_is_eloop() {
        // /loop -> loop resolves forever; the bounded resolver returns ELOOP
        // rather than spinning.
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_symlink(b"/loop", b"loop", 0o777, 0, 0, 2).unwrap();
        let (mut blob, _) = make_byte_source(alloc::vec::Vec::new(), alloc::vec::Vec::new());
        let mut buf = [0u8; 32];
        assert_eq!(
            read_file_at(b"/loop", 0, &mut buf, &mut blob).unwrap_err(),
            Errno::ELOOP
        );
    }

    // -- LazyMember materialization -------------------------------------------

    #[test]
    fn lazy_member_read_fetches_decodes_and_serves_bytes() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let h = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 4096];
        let n = read(h, 0, &mut buf, &mut fetch).unwrap();
        assert_eq!(n, 4096);
        assert!(buf.iter().all(|&b| b == b'a'));
        assert_eq!(calls.get(), 1);
        release_handle(h);
    }

    #[test]
    fn lazy_member_second_read_served_from_cache() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let h = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 4096];
        read(h, 0, &mut buf, &mut fetch).unwrap();
        let first_calls = calls.get();
        assert_eq!(first_calls, 1);

        let mut buf2 = [0u8; 4096];
        let n = read(h, 0, &mut buf2, &mut fetch).unwrap();
        assert_eq!(n, 4096);
        assert!(buf2.iter().all(|&b| b == b'a'));
        // Served from the archive's `members` cache: no second fetch.
        assert_eq!(calls.get(), first_calls);
        release_handle(h);
    }

    /// Set archive `archive_id`'s expected digest, as an image would.
    fn set_archive_digest(archive_id: u32, digest: [u8; crate::sdef::DIGEST_LEN]) {
        ROOTFS.with(|state| {
            if let Some(entry) = state.archives.get_mut(&archive_id) {
                entry.digest = digest;
            }
        });
    }

    #[test]
    fn an_archive_whose_bytes_fail_their_digest_is_refused_and_not_cached() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        // The image says the archive hashes to this. The host is about to serve
        // something else — a substituted, corrupted or truncated fetch, which
        // before v5 reached the filesystem as file contents nobody questioned.
        set_archive_digest(7, crate::sdef::digest_of(TINY_ZIP));

        let mut tampered = TINY_ZIP.to_vec();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        let (mut bad, bad_calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, tampered)]);

        let h = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 4096];
        assert_eq!(
            read(h, 0, &mut buf, &mut bad),
            Err(Errno::EIO),
            "bytes that fail their digest are an I/O error, not contents",
        );
        assert_eq!(bad_calls.get(), 1, "it did fetch, and then rejected");
        // Nothing was retained: not a member, a parsed directory or a
        // decoder. A cached bad archive would make one bad fetch permanent
        // and serve every later member of it out of the same bytes.
        ROOTFS.with(|state| {
            let entry = state.archives.get(&7).expect("still declared");
            assert!(entry.members.is_empty(), "no member of the failing archive was cached");
            assert!(state.archive_directories.is_empty(), "nor its parsed directory");
            assert!(state.archive_readers.is_empty(), "nor a decoder over it");
        });
        // And the file is still lazy rather than a half-materialized regular
        // file, so the retry below is a real retry.
        assert!(lazy_info(b"/lazy/f").expect("still described").0);

        // The proof that only the digest rejected it: the SAME read against a
        // host serving the right bytes now succeeds. Without this the test
        // could pass because the fetch path was broken in some other way.
        let (mut good, good_calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let n = read(h, 0, &mut buf, &mut good).expect("the right bytes are accepted");
        assert_eq!(n, 4096);
        assert!(buf.iter().all(|&b| b == b'a'));
        assert!(good_calls.get() > 0, "the refused fetch left nothing behind, so this one had to happen");
        release_handle(h);
    }

    #[test]
    fn a_verified_file_the_guest_has_written_is_not_re_verified() {
        let _g = TestGuard::acquire();
        // A digest describes the bytes the IMAGE declared, not the bytes the
        // file has. Once it is materialized and the guest writes to it, the
        // contents are deliberately something else — re-checking them would
        // turn every write to a verified file into an EIO on the next read.
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let real: &[u8] = b"the bytes the image described";
        insert_host_file(b"/fetched.bin", 9, real.len() as u64, 0o644, 0, 0, 9).unwrap();
        mark_deferred_base(b"/fetched.bin").unwrap();
        set_deferred_source(
            b"/fetched.bin",
            &blob_uri(9),
            &crate::sdef::digest_of(real),
        )
        .expect("declare it");

        let (mut fetch, _) =
            make_byte_source(alloc::vec![(9u64, real.to_vec())], alloc::vec::Vec::new());
        let h = open(b"/fetched.bin", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(
            read(h, 0, &mut buf, &mut fetch).expect("verified once"),
            real.len()
        );
        write(h, 0, b"THE", &mut fetch).expect("the guest replaces three bytes");
        let n = read(h, 0, &mut buf, &mut fetch).expect("still readable after a write");
        assert_eq!(&buf[..3], b"THE");
        assert_eq!(n, real.len());
        release_handle(h);
    }

    #[test]
    fn an_archive_that_declares_no_digest_is_still_served() {
        let _g = TestGuard::acquire();
        // "No digest declared" accepts. Whether an image may declare none is a
        // question for whoever decides it may be loaded.
        build_lazy_tree();
        let (mut fetch, _) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let h = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 4096];
        assert_eq!(read(h, 0, &mut buf, &mut fetch), Ok(4096));
        release_handle(h);
    }

    #[test]
    fn a_short_deferred_file_cannot_become_a_truncated_overlay() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_host_file(b"/short", 9, 4, 0o644, 0, 0, 9).unwrap();
        mark_deferred_base(b"/short").unwrap();
        let uri = blob_uri(9);
        set_deferred_source(b"/short", &uri, &crate::sdef::DIGEST_NONE).unwrap();
        let before = lstat(b"/short").unwrap();
        let h = open(b"/short", O_WRONLY, 0, 0, 0).unwrap();
        let mut discarded = 0;
        let mut short = |req: ByteReq, buf: &mut [u8]| match req {
            ByteReq::Deferred { offset: 0, .. } => {
                buf[..2].copy_from_slice(b"ab");
                Ok(2)
            }
            ByteReq::Deferred { .. } => Ok(0),
            ByteReq::DiscardDeferred { uri: rejected } => {
                assert_eq!(rejected, uri);
                discarded += 1;
                // A cache-cleanup error must not hide the original EIO.
                Err(Errno::ENOSYS)
            }
            ByteReq::Image { .. } => Err(Errno::ENOSYS),
        };
        assert_eq!(write(h, 0, b"Z", &mut short), Err(Errno::EIO));
        assert_eq!(discarded, 1);
        let after = lstat(b"/short").unwrap();
        assert_eq!(after.st_size, before.st_size);
        assert_eq!(after.st_mode, before.st_mode);
        assert_eq!(after.st_mtime_sec, before.st_mtime_sec);
        assert!(lazy_info(b"/short").unwrap().0);
        let (mut complete, _) = make_byte_source(alloc::vec![(9, b"abcd".to_vec())], alloc::vec![]);
        assert_eq!(write(h, 0, b"Z", &mut complete), Ok(1));
        let mut bytes = [0; 4];
        assert_eq!(read(h, 0, &mut bytes, &mut complete), Ok(4));
        assert_eq!(&bytes, b"Zbcd");
        release_handle(h);
    }

    #[test]
    fn a_standalone_file_whose_bytes_fail_their_digest_is_refused() {
        let _g = TestGuard::acquire();
        // The other kind of deferred file: no archive, one URI, and a digest
        // over the bytes that URI serves.
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let real: &[u8] = b"the bytes the image described";
        insert_host_file(b"/fetched.bin", 9, real.len() as u64, 0o644, 0, 0, 9).unwrap();
        mark_deferred_base(b"/fetched.bin").unwrap();
        set_deferred_source(
            b"/fetched.bin",
            &blob_uri(9),
            &crate::sdef::digest_of(real),
        )
        .expect("declare where it is and what it must be");

        // EXACTLY as long as the real thing, because length is the check that
        // already passed: `fetchArchive` compares byte counts today, and the
        // whole reason a digest was needed is that same-length substitution
        // sails through it. A shorter forgery would be refused by the size
        // clamp and this test would prove nothing.
        let forged: &[u8] = b"the bytes a substituting host";
        assert_eq!(forged.len(), real.len(), "the forgery must not be caught by length");
        let (mut bad, _) = make_byte_source(
            alloc::vec![(9u64, forged.to_vec())],
            alloc::vec::Vec::new(),
        );
        let h = open(b"/fetched.bin", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(read(h, 0, &mut buf, &mut bad), Err(Errno::EIO));
        // Not materialized, so the wrong bytes are not this file's contents and
        // a later read re-fetches rather than serving them from the overlay.
        assert!(lazy_info(b"/fetched.bin").expect("still described").0);

        // A WINDOW of it is refused too, which is the case the whole-file
        // materialization gate exists for: a digest covers the whole object, so
        // a four-byte read has nothing to check itself against and must not be
        // the one read that escapes verification.
        let (mut bad_window, _) = make_byte_source(
            alloc::vec![(9u64, forged.to_vec())],
            alloc::vec::Vec::new(),
        );
        let mut window = [0u8; 4];
        assert_eq!(read(h, 5, &mut window, &mut bad_window), Err(Errno::EIO));

        let (mut good, _) =
            make_byte_source(alloc::vec![(9u64, real.to_vec())], alloc::vec::Vec::new());
        let n = read(h, 0, &mut buf, &mut good).expect("the right bytes are accepted");
        assert_eq!(&buf[..n], real);
        release_handle(h);
    }

    /// Two DIFFERENT members of the SAME archive: the archive bytes read for
    /// one serve the other, not read again per member.
    #[test]
    fn lazy_member_second_different_member_reuses_archive_fetch() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_base_dir(b"/lazy", 0o755, 0, 0, 2).unwrap();
        insert_lazy_file(
            b"/lazy/big",
            7,
            b"bin/big.txt",
            4096,
            0o644,
            0,
            0,
            3,
            b"",
            b"",
            b"",
        )
        .unwrap();
        insert_lazy_file(
            b"/lazy/small",
            7,
            b"etc/small.txt",
            6,
            0o644,
            0,
            0,
            4,
            b"",
            b"",
            b"",
        )
        .unwrap();
        insert_archive_entry(7, TINY_ZIP.len() as u64);
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);

        let h1 = open(b"/lazy/big", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf1 = [0u8; 4096];
        let n1 = read(h1, 0, &mut buf1, &mut fetch).unwrap();
        assert_eq!(n1, 4096);
        assert!(buf1.iter().all(|&b| b == b'a'));
        assert_eq!(calls.get(), 1);
        release_handle(h1);

        let h2 = open(b"/lazy/small", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf2 = [0u8; 6];
        let n2 = read(h2, 0, &mut buf2, &mut fetch).unwrap();
        assert_eq!(n2, 6);
        assert_eq!(&buf2, b"hello\n");
        // A different member of the SAME archive reuses the cached archive
        // chunk: the total stays 1, not 2.
        assert_eq!(calls.get(), 1);
        release_handle(h2);
    }

    #[test]
    fn lazy_member_fetch_eagain_is_idempotent_restart() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let h = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 4096];
        let mut failing =
            |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> { Err(Errno::EAGAIN) };
        assert_eq!(
            read(h, 0, &mut buf, &mut failing).unwrap_err(),
            Errno::EAGAIN
        );

        // Nothing partial was cached by the failed attempt: a working fetcher
        // on the very next call reads the archive from scratch and succeeds.
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let n = read(h, 0, &mut buf, &mut fetch).unwrap();
        assert_eq!(n, 4096);
        assert!(buf.iter().all(|&b| b == b'a'));
        assert_eq!(calls.get(), 1);
        release_handle(h);
    }

    #[test]
    fn lazy_member_missing_source_path_is_enoent() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_lazy_file(b"/g", 7, b"bin/nope", 10, 0o644, 0, 0, 2, b"", b"", b"").unwrap();
        insert_archive_entry(7, TINY_ZIP.len() as u64);
        let (mut fetch, _calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let h = open(b"/g", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(
            read(h, 0, &mut buf, &mut fetch).unwrap_err(),
            Errno::ENOENT
        );
        release_handle(h);
    }

    #[test]
    fn lazy_member_missing_archive_registration_is_enoent() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        insert_lazy_file(
            b"/g",
            42,
            b"bin/big.txt",
            4096,
            0o644,
            0,
            0,
            2,
            b"",
            b"",
            b"",
        )
        .unwrap();
        // No insert_archive_entry(42, ..): archive_id 42 is not registered.
        let (mut fetch, _calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let h = open(b"/g", O_RDONLY, 0, 0, 0).unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(
            read(h, 0, &mut buf, &mut fetch).unwrap_err(),
            Errno::ENOENT
        );
        release_handle(h);
    }

    #[test]
    fn inspecting_lazy_members_does_not_cache_whole_archives() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, _) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let mut output = [0u8; 8];
        assert_eq!(read_file_at(b"/lazy/f", 2048, &mut output, &mut fetch), Ok(8));
        assert_eq!(&output, b"aaaaaaaa");
        ROOTFS.with(|state| {
            let archive = state.archives.get(&7).unwrap();
            assert!(archive.members.is_empty());
        });
    }

    fn cached_members(archive_id: u32) -> Vec<Vec<u8>> {
        ROOTFS.with(|state| state.archives[&archive_id].members.keys().cloned().collect())
    }

    #[test]
    fn decoded_members_leave_least_recently_read_first() {
        let _g = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        for (path, archive, member, size) in [
            (b"/big", 7, b"bin/big.txt".as_slice(), 4096),
            (b"/one", 7, b"etc/small.txt", 6),
            (b"/two", 8, b"etc/small.txt", 6),
        ] {
            insert_lazy_file(path, archive, member, size, 0o644, 0, 0, 2, b"", b"", b"").unwrap();
        }
        insert_archive_entry(7, TINY_ZIP.len() as u64);
        insert_archive_entry(8, TINY_ZIP.len() as u64);
        // Room for the big member and one small one.
        ROOTFS.with(|state| state.decoded_member_limit = Some(4096 + 6));
        let (mut fetch, _) =
            make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec()), (8, TINY_ZIP.to_vec())]);
        let mut check = |path: &[u8], expected: &[u8]| {
            let handle = open(path, O_RDONLY, 0, 0, 0).unwrap();
            let mut bytes = vec![0; expected.len()];
            assert_eq!(read(handle, 0, &mut bytes, &mut fetch), Ok(expected.len()));
            assert_eq!(bytes, expected);
            release_handle(handle);
        };
        check(b"/big", &[b'a'; 4096]);
        check(b"/one", b"hello\n");
        check(b"/big", &[b'a'; 4096]);
        assert_eq!(cached_members(7).len(), 2);

        // The big member was read more recently, so the small one goes.
        check(b"/two", b"hello\n");
        assert_eq!(cached_members(7), [b"bin/big.txt".to_vec()]);
        assert_eq!(cached_members(8), [b"etc/small.txt".to_vec()]);

        // A member that was dropped is decoded again.
        check(b"/one", b"hello\n");
        assert_eq!(cached_members(7), [b"etc/small.txt".to_vec()]);
        check(b"/big", &[b'a'; 4096]);
    }

    #[test]
    fn a_member_larger_than_the_cache_is_read_without_keeping_it() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        ROOTFS.with(|state| state.decoded_member_limit = Some(4095));
        let (mut fetch, _) = make_byte_source(Vec::new(), vec![(7, TINY_ZIP.to_vec())]);
        let handle = open(b"/lazy/f", O_RDWR, 0, 0, 0).unwrap();
        prefetch_range(handle, 0, 4096, &mut fetch).unwrap();
        for offset in [4000, 0] {
            let mut bytes = [0; 200];
            let expected = (4096 - offset as usize).min(200);
            assert_eq!(read(handle, offset, &mut bytes, &mut fetch), Ok(expected));
            assert!(bytes[..expected].iter().all(|&byte| byte == b'a'));
        }
        assert!(cached_members(7).is_empty());
        // Writing it still turns it into an ordinary file.
        assert_eq!(write(handle, 0, b"XYZ", &mut fetch), Ok(3));
        let mut bytes = [0; 4];
        assert_eq!(read(handle, 0, &mut bytes, &mut fetch), Ok(4));
        assert_eq!(&bytes, b"XYZa");
        release_handle(handle);
    }

    #[test]
    fn inspecting_lazy_members_reuses_verified_bytes_without_transport() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, _) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        let handle = open(b"/lazy/f", O_RDONLY, 0, 0, 0).unwrap();
        let mut output = [0u8; 8];
        assert_eq!(read(handle, 2048, &mut output, &mut fetch), Ok(8));
        release_handle(handle);

        let mut unavailable = |_, _: &mut [u8]| -> Result<usize, Errno> {
            panic!("inspection must reuse verified bytes when the source is unavailable");
        };
        output.fill(0);
        assert_eq!(read_file_at(b"/lazy/f", 2048, &mut output, &mut unavailable), Ok(8));
        assert_eq!(&output, b"aaaaaaaa");

        // Exercise the cached archive chunk independently of the inflated member.
        ROOTFS.with(|state| state.archives.get_mut(&7).unwrap().members.clear());
        output.fill(0);
        assert_eq!(read_file_at(b"/lazy/f", 2048, &mut output, &mut unavailable), Ok(8));
        assert_eq!(&output, b"aaaaaaaa");
        ROOTFS.with(|state| assert!(state.archives.get(&7).unwrap().members.is_empty()));
    }

    #[test]
    fn lazy_member_write_materializes_then_overwrites() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        // O_RDWR == 2.
        let h = open(b"/lazy/f", 2, 0, 0, 0).unwrap();
        assert_eq!(write(h, 0, b"XYZ", &mut fetch).unwrap(), 3);
        assert_eq!(calls.get(), 1);

        // A fetcher that panics proves the post-materialization node is a
        // Regular overlay file, never re-touching the archive.
        let mut panic_fetch = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> {
            panic!("post-materialization read must be served from the overlay");
        };
        let mut buf = [0u8; 4096];
        let n = read(h, 0, &mut buf, &mut panic_fetch).unwrap();
        assert_eq!(n, 4096);
        assert_eq!(&buf[..3], b"XYZ");
        assert!(buf[3..].iter().all(|&b| b == b'a'));
        assert_eq!(lstat(b"/lazy/f").unwrap().st_size, 4096);
        release_handle(h);
    }

    #[test]
    fn materializing_one_deferred_file_leaves_every_other_file_untouched() {
        // PORTED from a host test that asserted it about the TypeScript
        // filesystem's `SharedArrayBuffer`, which is gone. THE HAZARD OUTLIVED THE MECHANISM.
        //
        // There, the host served the kernel's image window out of the same
        // buffer a materialization wrote into, so a materialization that moved
        // or clobbered blocks would make the kernel read a wrong tree with no
        // error anywhere. The buffer is gone -- the kernel reads the image
        // through `imageRead` and materializes into its own overlay -- but the
        // shape of the failure is identical: one file's arrival must not
        // disturb another's bytes, and nothing here asserted that.
        //
        // A BASE file beside the deferred one, because a base file is the one
        // whose content does not live in the overlay at all: it is read back
        // out of the image, which is the read a wrongly-placed overlay block
        // would corrupt.
        let _g = TestGuard::acquire();
        build_lazy_tree();
        insert_host_file(b"/lazy/plain", 90, 5, 0o644, 0, 0, 4).unwrap();

        let (mut fetch, _calls) = make_byte_source(
            alloc::vec![(90u64, b"PLAIN".to_vec())],
            alloc::vec![(7u32, TINY_ZIP.to_vec())],
        );

        let mut before = [0u8; 8];
        let n = read_file_at(b"/lazy/plain", 0, &mut before, &mut fetch).unwrap();
        assert_eq!(&before[..n], b"PLAIN");

        // O_RDWR == 2: writing a lazy member MATERIALIZES it, which is the
        // mutation that allocates.
        let h = open(b"/lazy/f", 2, 0, 0, 0).unwrap();
        assert_eq!(write(h, 0, b"XYZ", &mut fetch).unwrap(), 3);
        release_handle(h);

        // The mutation really happened -- otherwise the assertion below is
        // vacuous, which is exactly how the version of this claim being
        // retired could have passed without proving anything.
        assert_eq!(lstat(b"/lazy/f").unwrap().st_size, 4096);

        let mut after = [0u8; 8];
        let n = read_file_at(b"/lazy/plain", 0, &mut after, &mut fetch).unwrap();
        assert_eq!(&after[..n], b"PLAIN", "the base file came through untouched");
        assert_eq!(
            lstat(b"/lazy/plain").unwrap().st_size,
            5,
            "and it is still the size it was",
        );
    }

    #[test]
    fn lazy_member_truncate_to_zero_converts_to_empty_regular() {
        let _g = TestGuard::acquire();
        build_lazy_tree();
        let (mut fetch, calls) =
            make_byte_source(alloc::vec::Vec::new(), alloc::vec![(7u32, TINY_ZIP.to_vec())]);
        // O_RDWR == 2.
        let h = open(b"/lazy/f", 2, 0, 0, 0).unwrap();
        truncate_handle(h, 0, &mut fetch).unwrap();
        // Truncating to 0 needs no archive bytes.
        assert_eq!(calls.get(), 0);
        assert_eq!(size(h).unwrap(), 0);
        assert_eq!(lstat(b"/lazy/f").unwrap().st_size, 0);
        release_handle(h);
    }

    // -----------------------------------------------------------------------
    // load_image: the kernel parsing its own `/` image.
    // -----------------------------------------------------------------------

    mod image_build;
    mod image_directories;
    mod kifs_image;
    mod kifs_install;

    /// A host that owns `image` and serves only [`ByteReq::Image`]. Blob and
    /// archive requests are `ENOSYS`, so a test that accidentally reaches for
    /// them fails loudly instead of reading image bytes by another name.
    fn image_host(image: &[u8]) -> impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno> + '_ {
        move |req, buf| match req {
            ByteReq::Image { offset } => {
                let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
                if start >= image.len() {
                    return Ok(0);
                }
                let n = core::cmp::min(buf.len(), image.len() - start);
                buf[..n].copy_from_slice(&image[start..start + n]);
                Ok(n)
            }
            _ => Err(Errno::ENOSYS),
        }
    }

    /// The production function, for an image that a test serves with a closure:
    /// the store keeps a copy to read its directories from.
    fn load_image<F>(image_len: u64, byte_source: F) -> Result<usize, Errno>
    where
        F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
    {
        load_copied(image_len, byte_source, |length, source, image| super::load_image(length, source, image))
    }

    fn load_image_for_composition<F>(image_len: u64, byte_source: F) -> Result<usize, Errno>
    where
        F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
    {
        load_copied(image_len, byte_source, |length, source, image| {
            super::load_image_for_composition(length, source, image)
        })
    }

    fn load_copied<F>(
        image_len: u64,
        mut byte_source: F,
        load: impl FnOnce(u64, &mut F, Box<dyn crate::positioned_storage::PositionedStorage + Send>) -> Result<usize, Errno>,
    ) -> Result<usize, Errno>
    where
        F: FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
    {
        reset();
        let mut image = alloc::vec![0; image_len as usize];
        let mut copied = 0;
        while copied < image.len() {
            match byte_source(ByteReq::Image { offset: copied as u64 }, &mut image[copied..])? {
                0 => break,
                count => copied += count,
            }
        }
        load(image_len, &mut byte_source, Box::new(SharedJournalStorage(Arc::new(Mutex::new(image)))))
    }

    #[test]
    fn load_image_builds_the_base_tree_from_a_real_vfs_image() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        let count = load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(count, 6, "root + 4 root entries + 1 file under /dir");

        let root = lstat(b"/").expect("/ stat");
        assert_eq!(root.st_mode & 0xf000, S_IFDIR);
        assert_eq!(root.st_mode & 0o7777, 0o755);
        assert_eq!(root.st_ino, 1);

        let big = lstat(b"/big.txt").expect("/big.txt stat");
        assert_eq!(big.st_mode & 0xf000, S_IFREG);
        assert_eq!(big.st_mode & 0o7777, 0o644);
        assert_eq!(big.st_size, 45_000);
        assert_eq!(big.st_ino, 6);
        // The image's own mtime, in whole seconds plus nanoseconds — not the
        // store's create-time stamp, which `TestGuard` pinned at 1,000s.
        assert_eq!(big.st_mtime_sec, 1_788_130_661);
        assert_eq!(big.st_mtime_nsec, 647_000_000);

        assert_eq!(lstat(b"/hello.txt").expect("hello").st_size, 11);
        assert_eq!(lstat(b"/dir").expect("dir").st_mode & 0xf000, S_IFDIR);

        let link = lstat(b"/link").expect("/link stat");
        assert_eq!(link.st_mode & 0xf000, S_IFLNK);
        let mut target = [0u8; 64];
        let n = readlink(b"/link", &mut target).expect("readlink");
        assert_eq!(n, link.st_size as usize);
        assert!(!target[..n].is_empty());
    }

    #[test]
    fn load_image_keeps_hardlinks_across_wide_and_deep_directories() {
        let _guard = TestGuard::acquire();
        let mut image = ImageBuilder::new();
        let shared = image.file(ImageBuilder::ROOT, b"shared", 0o640, b"shared bytes");
        let mut deepest = Vec::new();
        for index in (0..240).rev() {
            let name = alloc::format!("{index:04}-{}", "n".repeat(200));
            let directory = image.mkdir(ImageBuilder::ROOT, name.as_bytes(), 0o751);
            image.file(directory, b"file", 0o600, b"payload");
            if index == 0 {
                deepest.push(b'/');
                deepest.extend_from_slice(name.as_bytes());
                let mut parent = directory;
                for _ in 0..40 {
                    parent = image.mkdir(parent, b"deep", 0o700);
                    deepest.extend_from_slice(b"/deep");
                }
                image.link(parent, b"alias", shared);
            }
            if index == 239 {
                image.link(directory, b"alias", shared);
            }
        }
        deepest.extend_from_slice(b"/alias");
        let image = image.finish();
        let mut source = image_host(&image);
        assert_eq!(load_image(image.len() as u64, &mut source), Ok(524));
        let original = lstat(b"/shared").unwrap();
        assert_eq!(original.st_nlink, 3);
        assert_eq!(lstat(&deepest).unwrap().st_ino, original.st_ino);
        for index in [0, 137, 239] {
            let path = alloc::format!("/{index:04}-{}/file", "n".repeat(200));
            let mut bytes = [0; 7];
            assert_eq!(read_file_at(path.as_bytes(), 0, &mut bytes, &mut source), Ok(7));
            assert_eq!(&bytes, b"payload");
        }
        let copy = exported(&mut source);
        let fs = ImageReader::open(&copy).unwrap();
        let shared = fs.resolve(b"/shared", false).unwrap();
        assert_eq!(fs.resolve(&deepest, false), Ok(shared));
        assert_eq!(fs.stat(shared).unwrap().links, 3);
    }

    #[test]
    fn load_image_resets_and_retries_after_any_failed_read() {
        let _guard = TestGuard::acquire();
        let image = tiny_image();
        for error in [Errno::EAGAIN, Errno::ENOMEM, Errno::EIO, Errno::ENOSPC] {
            for allowed in 0.. {
                let mut source = image_host(image);
                let mut left = allowed;
                let result = load_image(image.len() as u64, |request, destination| {
                    if left == 0 { return Err(error); }
                    left -= 1;
                    source(request, destination)
                });
                if result.is_ok() {
                    assert!(allowed > 2, "nothing was read");
                    break;
                }
                assert_eq!(result, Err(error));
                ROOTFS.with(|state| {
                    assert!(state.image.is_none());
                    assert!(state.root.is_none());
                    assert!(state.inodes.is_empty());
                });
            }
            assert_eq!(lstat(b"/dir/nested.txt").unwrap().st_mode & S_IFMT, S_IFREG);
        }
    }

    /// The point of the whole item: after `load_image`, an ordinary file's
    /// BYTES come out of the image too, not out of a host byte store.
    ///
    /// `image_host` answers `ByteReq::Base` with `ENOSYS`, so this test cannot
    /// pass by accident — a read that still reached for the host blob store
    /// would fail rather than quietly return the same bytes by another route.
    #[test]
    fn image_backed_file_bytes_are_served_from_the_image() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        let mut host = image_host(&image);
        load_image(image.len() as u64, &mut host).expect("load image");

        let handle = open(b"/hello.txt", O_RDONLY, 0, 0, 0).expect("open");
        let mut buf = [0u8; 32];
        let n = read(handle, 0, &mut buf, &mut host).expect("read");
        assert_eq!(n, 11);
        assert_eq!(&buf[..n], b"hello sffs\n");

        // Positioned read inside the file, and the EOF clamp.
        let mut tail = [0u8; 32];
        let n = read(handle, 6, &mut tail, &mut host).expect("read at 6");
        assert_eq!(&tail[..n], b"sffs\n");
        assert_eq!(read(handle, 11, &mut tail, &mut host).expect("read at EOF"), 0);
        release_handle(handle);
    }

    #[test]
    fn image_backed_read_spans_blocks() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        let mut host = image_host(&image);
        load_image(image.len() as u64, &mut host).expect("load image");

        let handle = open(b"/big.txt", O_RDONLY, 0, 0, 0).expect("open");
        let mut whole = alloc::vec![0u8; 45_000];
        let mut filled = 0usize;
        while filled < whole.len() {
            let n = read(handle, filled as i64, &mut whole[filled..], &mut host).expect("read");
            assert_ne!(n, 0, "short read at {filled}");
            filled += n;
        }
        assert_eq!(filled, 45_000);

        let expected: Vec<u8> = (0..45_000).map(|i| (i % 251) as u8).collect();
        assert_eq!(whole, expected);
        // Reading past the last block stops at the file size, not at a block
        // boundary.
        let mut past = [0u8; 8];
        assert_eq!(read(handle, 45_000, &mut past, &mut host).expect("EOF"), 0);
        release_handle(handle);
    }

    /// Copy-on-write of an image-backed file pulls the base bytes from the
    /// image, not from the host.
    #[test]
    fn image_backed_copy_on_write_materializes_from_the_image() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        let mut host = image_host(&image);
        load_image(image.len() as u64, &mut host).expect("load image");

        // O_RDWR == 2.
        let handle = open(b"/hello.txt", 2, 0, 0, 0).expect("open");
        assert_eq!(write(handle, 0, b"HELLO", &mut host).expect("write"), 5);
        let mut buf = [0u8; 32];
        let n = read(handle, 0, &mut buf, &mut host).expect("read");
        assert_eq!(&buf[..n], b"HELLO sffs\n", "the un-overwritten tail is the image's");
        release_handle(handle);
    }

    /// Release-and-recreate: a second build after `reset` must be
    /// indistinguishable from the first.
    ///
    /// This is the property the image builders actually need, and it
    /// was an open question rather than a fact. The measured finding is that
    /// no production builder path holds two live filesystems -- the one
    /// apparent case builds sequentially and `rebaseToNewFileSystem` has only
    /// test callers -- so the requirement is one live instance at a time with
    /// an explicit teardown, NOT an instance handle threaded through every
    /// call site.
    ///
    /// The tree is built with ALLOCATING operations on purpose. The existing
    /// sample tree passes explicit inode numbers, so it would sail through a
    /// `next_ino` counter that survived the reset; `mkdir` and `symlink` call
    /// `alloc_ino`, so a leaked counter shows up immediately as different
    /// inode numbers on the second pass.
    #[test]
    fn reset_gives_a_second_build_a_clean_slate() {
        let _guard = TestGuard::acquire();
        fn build() -> alloc::vec::Vec<(u64, u32, u32, u32)> {
            insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
            mkdir(b"/a", 0o755, 1, 2).unwrap();
            mkdir(b"/a/b", 0o700, 3, 4).unwrap();
            symlink(b"../x", b"/a/link", 5, 6).unwrap();
            [b"/a".as_ref(), b"/a/b".as_ref(), b"/a/link".as_ref()]
                .iter()
                .map(|p| {
                    let st = lstat(p).unwrap();
                    (st.st_ino, st.st_mode & 0o7777, st.st_uid, st.st_gid)
                })
                .collect()
        }
        let first = build();
        reset();
        let second = build();
        assert_eq!(
            first, second,
            "a build after reset must not inherit inode numbers or metadata \
             from the previous one -- sequential image builds in one process \
             would otherwise differ for no reason the recipe explains",
        );
    }

    #[test]
    fn reset_drops_the_image_geometry_with_the_tree() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        load_image(image.len() as u64, image_host(&image)).expect("load image");
        ROOTFS.with(|state| assert!(state.image.is_some()));
        reset();
        ROOTFS.with(|state| assert!(state.image.is_none()));
    }

    #[test]
    fn load_image_rejects_an_image_shorter_than_the_host_declared() {
        let _guard = TestGuard::acquire();
        // The host claims a longer image than it can serve.
        let image = tiny_image().to_vec();
        for cut in [13_000usize] {
            assert_eq!(
                load_image(image.len() as u64, image_host(&image[..cut])).unwrap_err(),
                Errno::EINVAL,
                "truncated at {cut}"
            );
            assert_eq!(lstat(b"/big.txt").unwrap_err(), Errno::ENOENT);
        }
    }

    #[test]
    fn load_image_propagates_enosys_when_no_image_source_is_installed() {
        let _guard = TestGuard::acquire();
        // This is the dormant case: every host declares `host_image_read`, and a
        // host with no image source answers ENOSYS. It must surface as ENOSYS,
        // not as a corrupt-image EINVAL, so a misconfigured host is legible.
        let mut none = |_req: ByteReq, _buf: &mut [u8]| -> Result<usize, Errno> { Err(Errno::ENOSYS) };
        assert_eq!(
            load_image(1_024, &mut none).unwrap_err(),
            Errno::ENOSYS
        );
    }

    #[test]
    fn load_image_never_asks_the_host_beyond_the_declared_image_length() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        let limit = image.len() as u64;
        let mut highest = 0u64;
        let mut source = |req: ByteReq, buf: &mut [u8]| -> Result<usize, Errno> {
            let ByteReq::Image { offset } = req else {
                return Err(Errno::ENOSYS);
            };
            let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
            if start >= image.len() {
                return Ok(0);
            }
            let n = core::cmp::min(buf.len(), image.len() - start);
            highest = highest.max(offset + n as u64);
            buf[..n].copy_from_slice(&image[start..start + n]);
            Ok(n)
        };
        load_image(limit, &mut source).expect("load image");
        assert!(highest <= limit, "read past the declared image length");
        // And it reads far less than the whole image: the point of the cursor is
        // that a 16-256 MiB image is never made resident in kernel memory.
        assert!(highest > 0);
    }

    // -- Image export -------------------------------------------------------

    /// A byte source that refuses everything. Correct for a tree with no
    /// image-backed files: if the export reaches for host bytes anyway, the
    /// test fails loudly instead of quietly succeeding.
    fn no_bytes() -> impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno> {
        |_, _| Err(Errno::ENOSYS)
    }

    /// The tree as an image.
    pub(super) fn exported(byte_source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>) -> Vec<u8> {
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        export_volume(storage.clone(), None, byte_source).unwrap();
        let bytes = storage.0.lock().clone();
        bytes
    }

    /// An empty redo journal for the volume in `checkpoint`.
    fn create_journal(checkpoint: &SharedJournalStorage, journal: &SharedJournalStorage, identity: [u8; 32]) {
        use crate::kifs_v3::{KifsVolume, redo_journal::{RedoJournal, checkpoint_identity}};
        let checkpoint = KifsVolume::open(checkpoint.clone(), identity).unwrap();
        RedoJournal::create(journal.clone(), checkpoint_identity(&checkpoint)).unwrap();
    }

    /// Run with an empty saved disk at `/`.
    pub(crate) fn with_saved_disk(run: impl FnOnce()) {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        let storage = || SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let (volume, journal) = (storage(), storage());
        stage_kifs_v3(volume.clone(), crate::kifs_v3::DEFAULT_VOLUME_BLOCKS, [7; 32], no_bytes()).unwrap();
        mount_kifs_v3_journaled(Box::new(volume), Box::new(journal), [7; 32], true).unwrap();
        run();
    }

    /// Make a saved computer's disk of the loaded image and mount it.
    fn mount_loaded_image(image: &[u8]) {
        let storage = || SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let (volume, journal) = (storage(), storage());
        install_image(volume.clone(), journal.clone(), [1; 32], image_host(image)).unwrap();
        mount_kifs_v3_journaled(Box::new(volume), Box::new(journal), [1; 32], false).unwrap();
    }

    /// A computer keeps edits in memory until they are 4 MiB of journal or
    /// 8 MiB of tail. One with less memory writes them into its disk earlier,
    /// and opens the disk of one that had more.
    #[test]
    fn a_disk_takes_more_than_the_memory_for_edits_holds() {
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        load_image(image.len() as u64, image_host(&image)).unwrap();
        let storage = || SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        let (volume, journal) = (storage(), storage());
        install_image(volume.clone(), journal.clone(), [1; 32], image_host(&image)).unwrap();
        let mount = || mount_kifs_v3_journaled(
            Box::new(volume.clone()), Box::new(journal.clone()), [1; 32], false,
        );
        mount().unwrap();
        let chunk = |index: usize| vec![index as u8 | 1; 60_000];
        let fill = |chunks: core::ops::Range<usize>| {
            for index in chunks {
                let bytes = chunk(index);
                let written = write_file_at(b"/filled", index as i64 * 60_000, &bytes, 0o644, false, no_bytes());
                assert_eq!(written, Ok(bytes.len()), "chunk {index}");
                let name = format!("/note-{index}");
                assert_eq!(write_file_at(name.as_bytes(), 0, b"note", 0o644, false, no_bytes()), Ok(4));
            }
        };
        // Each byte is charged twice, so this is 1 MiB of buffers.
        let small = 2 * 1024 * 1024;
        let used = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(used + small);
            fill(0..200);
        }
        // 3 MiB in the journal, and less than that for its replay.
        fill(200..250);
        sync_persistence().unwrap();
        reset();
        let used = crate::io_buffer::IO_MEMORY.usage().0;
        let _limit = crate::io_buffer::test_budget(used + small);
        mount().unwrap();
        for index in 0..250 {
            let mut bytes = vec![0; 60_000];
            assert_eq!(read_file_at(b"/filled", index as i64 * 60_000, &mut bytes, no_bytes()), Ok(60_000));
            assert!(bytes == chunk(index), "chunk {index}");
        }
        assert_eq!(lstat(b"/note-249").unwrap().st_size, 4);
        reset();
    }

    fn build_small_overlay() {
        mkdir(b"/etc", 0o755, 0, 0).expect("mkdir /etc");
        write_file_at(b"/etc/passwd", 0, b"root:x:0:0\n", 0o644, true, no_bytes())
            .expect("write passwd");
        mkdir(b"/opt", 0o700, 7, 9).expect("mkdir /opt");
        // Crosses the ten direct blocks into the single indirect block, so the
        // export exercises indirect allocation with streamed content.
        let big: Vec<u8> = (0..45_000usize).map(|i| (i % 251) as u8).collect();
        write_file_at(b"/opt/big.bin", 0, &big, 0o600, true, no_bytes()).expect("write big");
        symlink(b"/etc/passwd", b"/pw", 0, 0).expect("symlink");
        symlink(
            b"/opt/a-target-path-long-enough-to-need-its-own-data-block",
            b"/longpw",
            0,
            0,
        )
        .expect("long symlink");
    }

    /// An image with a deferred file that has an address of its own.
    fn url_backed_image(url: &[u8], real_size: u64) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        image.deferred(ImageBuilder::ROOT, b"big.bin", 0o644, real_size, url, b"");
        image.finish()
    }

    const ARCHIVE_URI: &[u8] = b"https://example.invalid/php-8.3.zip";
    const ARCHIVE_DIGEST: [u8; crate::sdef::DIGEST_LEN] =
        [0xA1; crate::sdef::DIGEST_LEN];
    const FILE_DIGEST: [u8; crate::sdef::DIGEST_LEN] =
        [0xF1; crate::sdef::DIGEST_LEN];
    const MEMBER_DIGEST: [u8; crate::sdef::DIGEST_LEN] =
        [0x3D; crate::sdef::DIGEST_LEN];

    /// The payload of an archive that is in no sealed set.
    fn unsealed_payload(descriptor: &[u8]) -> Vec<u8> {
        crate::seal::encode(&crate::seal::ArchivePayload {
            descriptor: descriptor.to_vec(),
            seal: crate::seal::SealState::None,
        })
        .unwrap()
    }

    /// An image with a file that has an address of its own, and one in an
    /// archive.
    fn image_with_deferred_files(url: &[u8], real_size: u64) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        image.archive(3, 8_000_000, ARCHIVE_URI, &ARCHIVE_DIGEST, &unsealed_payload(b"sha256:feed"));
        image.deferred(ImageBuilder::ROOT, b"big.bin", 0o644, real_size, url, &FILE_DIGEST);
        image.member(ImageBuilder::ROOT, b"php", 0o755, 4_242, 3, b"usr/bin/php", &MEMBER_DIGEST);
        image.finish()
    }

    #[test]
    fn a_load_leaves_the_image_it_was_handed_byte_for_byte_unchanged() {
        let _guard = TestGuard::acquire();
        // PORTED from a host test that asserted this of the host's restore — the gigabyte materialization
        // that no longer happens. The claim belongs to whoever reads the
        // image, and that is now this loader.
        //
        // The kernel builds its tree from these bytes and keeps reading them
        // afterwards: every base file is a promise that the image can be asked
        // again. A loader that amended what it was handed would make the tree
        // and the artifact disagree, and the disagreement would surface later,
        // somewhere else, as a wrong file rather than as a failed load.
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        mkdir(b"/usr", 0o755, 0, 0).expect("mkdir /usr");
        write_file_at(b"/usr/thing", 0, b"ordinary bytes", 0o644, true, no_bytes())
            .expect("a file, so the image is not empty");
        let image = exported(&mut no_bytes());
        let pristine = image.clone();

        reset();
        let count = load_image(image.len() as u64, image_host(&image)).expect("load");
        assert_eq!(count, 3, "root, /usr, /usr/thing");
        assert_eq!(image, pristine, "the loader wrote into the image it was given");

        // NOT VACUOUS: the tree really was built from those bytes, so the
        // comparison is about a loader that read them rather than one that
        // ignored them.
        assert_eq!(lstat(b"/usr/thing").expect("stat").st_size, 14);
    }

    #[test]
    fn a_load_refuses_an_image_whose_cohorts_do_not_authenticate() {
        let _guard = TestGuard::acquire();
        // THE BOOT-TIME BOUNDARY, tested where it now lives.
        //
        // This check ran only in the image module's `sm_load_image`, so a
        // builder authenticated and a booting kernel did not; the host stood
        // in for it by restoring the whole `/` image into a second filesystem
        // to call `verifyImportedLazyAtomicGroupSeals` on it. Two trials --
        // the check removed, and the check made advisory -- both SURVIVED
        // when the guard first moved here, because every test that exercised
        // it verifies against the other crate.
        //
        // The archive declares a cohort of two and supplies one, which is the
        // partial activation atomic cohorts exist to forbid.
        let descriptor: &[u8] = b"{\"url\":\"https://example.invalid/tools.zip\"}";
        let mut identity = alloc::vec![
            (b"tools".to_vec(), crate::seal::sha256(descriptor)),
            (b"docs".to_vec(), crate::seal::sha256(b"{}")),
        ];
        let cohort = crate::seal::sha256(
            &crate::seal::cohort_identity(b"shell", &mut identity).expect("identity"),
        );
        let payload = crate::seal::encode(&crate::seal::ArchivePayload {
            descriptor: descriptor.to_vec(),
            seal: crate::seal::SealState::Sealed(crate::seal::ArchiveSeal {
                id: b"shell".to_vec(),
                member: b"tools".to_vec(),
                expected_count: 2,
                cohort_digest: cohort,
                descriptor_digest: crate::seal::sha256(descriptor),
            }),
        })
        .expect("encode");

        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        mkdir(b"/opt", 0o755, 0, 0).expect("mkdir /opt");
        declare_archive(3, 8_000_000).expect("declare archive");
        set_archive_payload(3, &payload).expect("seal it short of its count");
        insert_lazy_file(
            b"/opt/tools", 3, b"opt/tools", 4_242, 0o755, 0, 0, 100, b"", b"", b"",
        )
        .expect("archive member");
        let tampered = exported(&mut no_bytes());

        assert_eq!(
            load_image(tampered.len() as u64, image_host(&tampered)).unwrap_err(),
            Errno::EPERM,
            "a cohort short of its count",
        );
        // The refusal UNLOADS. `load_image` resets on error, and an image that
        // failed to authenticate must not be left mounted for the next call to
        // build on.
        assert!(lstat(b"/opt/tools").is_err(), "and its tree is gone");

        // THE NEGATIVE CONTROL, and it is what makes the refusal about the
        // cohort rather than about anything else this image happens to carry.
        // The same tree, the same archive, the same descriptor -- sealed to a
        // cohort of ONE, which is complete -- must load.
        reset();
        let mut whole = alloc::vec![(b"tools".to_vec(), crate::seal::sha256(descriptor))];
        let one = crate::seal::sha256(
            &crate::seal::cohort_identity(b"shell", &mut whole).expect("identity"),
        );
        let sealed = crate::seal::encode(&crate::seal::ArchivePayload {
            descriptor: descriptor.to_vec(),
            seal: crate::seal::SealState::Sealed(crate::seal::ArchiveSeal {
                id: b"shell".to_vec(),
                member: b"tools".to_vec(),
                expected_count: 1,
                cohort_digest: one,
                descriptor_digest: crate::seal::sha256(descriptor),
            }),
        })
        .expect("encode");
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        mkdir(b"/opt", 0o755, 0, 0).expect("mkdir /opt");
        declare_archive(3, 8_000_000).expect("declare archive");
        set_archive_payload(3, &sealed).expect("seal it whole");
        insert_lazy_file(
            b"/opt/tools", 3, b"opt/tools", 4_242, 0o755, 0, 0, 100, b"", b"", b"",
        )
        .expect("archive member");
        let honest = exported(&mut no_bytes());
        assert!(
            load_image(honest.len() as u64, image_host(&honest)).is_ok(),
            "a complete cohort loads, so the refusal above is the cohort's",
        );
    }

    #[test]
    fn an_image_the_kernel_exported_is_one_the_kernel_can_load() {
        let _guard = TestGuard::acquire();
        // The round trip that makes the kernel the image's only author: an
        // exported image must load back with nothing lost. Several separate
        // holes each broke it -- the archive member exported as an empty file,
        // the URL-backed file lost its description, the section could not name
        // an archive, the loader refused a body-described image -- and any one
        // still open breaks this.
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        mkdir(b"/usr", 0o755, 0, 0).expect("mkdir /usr");
        declare_archive(3, 8_000_000).expect("declare archive");
        set_archive_payload(3, &unsealed_payload(b"sha256:abc")).expect("describe it");
        insert_lazy_file(
            b"/usr/php",
            3,
            b"usr/bin/php",
            4_242,
            0o755,
            0,
            0,
            100,
            b"",
            b"",
            b"",
        )
        .expect("archive member");
        write_file_at(b"/etc-ish", 0, b"ordinary bytes", 0o644, true, no_bytes())
            .expect("an ordinary file, so the tree is not all deferred");

        // Through the call a builder actually makes, not a container this test
        // assembles: if the kernel emits the container, a test that assembles
        // its own is checking a path nothing ships.
        let image = exported(&mut no_bytes());

        let count = load_image(image.len() as u64, image_host(&image)).expect("load it back");
        assert_eq!(count, 4, "root, /usr, /usr/php, /etc-ish");

        // The lazy member survived the whole round trip: real size, linkage,
        // and an archive length to bound its fetch.
        assert_eq!(lstat(b"/usr/php").expect("stat").st_size, 4_242);
        assert_eq!(lstat(b"/usr/php").expect("stat").st_mode & 0o7777, 0o755);
        assert_eq!(
            lazy_member_source(b"/usr/php").expect("linkage"),
            (3, b"usr/bin/php".to_vec()),
        );
        assert_eq!(archive_size(3), Some(8_000_000));

        // The archive's own fetch description survives too. Without it
        // the round trip would preserve everything EXCEPT the integrity data
        // every production image's archives carry -- a loss that shows up only
        // when something is fetched.
        let carried = ROOTFS.with(|state| {
            state.archives.get(&3).map(|entry| entry.payload.clone())
        });
        assert_eq!(carried, Some(unsealed_payload(b"sha256:abc")));

        // And the ordinary file is still ordinary -- not swept up as deferred.
        assert_eq!(lstat(b"/etc-ish").expect("stat").st_size, 14);
    }

    #[test]
    fn a_loaded_image_describes_its_deferred_files() {
        let _guard = TestGuard::acquire();
        let url: &[u8] = b"https://example.invalid/big.bin";
        let image = image_with_deferred_files(url, 45_000);
        let count = load_image(image.len() as u64, image_host(&image)).expect("load image");
        assert_eq!(count, 3, "root + two deferred files");

        // Both kinds of deferred file get their REAL size from the body, not
        // the zero-length stub the body inode holds.
        assert_eq!(lstat(b"/big.bin").expect("stat").st_size, 45_000);
        assert_eq!(lstat(b"/php").expect("stat").st_size, 4_242);

        // The archive member's linkage came through too, and the archive's
        // length with it -- so the fetch it will need is bounded.
        assert_eq!(
            lazy_member_source(b"/php").expect("linkage"),
            (3, b"usr/bin/php".to_vec()),
        );
        assert_eq!(archive_size(3), Some(8_000_000));
        // And its descriptor.
        assert_eq!(
            ROOTFS.with(|state| state.archives.get(&3).map(|e| e.payload.clone())),
            Some(unsealed_payload(b"sha256:feed")),
        );
        // ... along with the two fields that the kernel itself reads,
        // which the kernel does not merely carry: the address it will hand the
        // host, and the digest it will check the arriving bytes against.
        assert_eq!(
            archive_source(3),
            Some((ARCHIVE_URI.to_vec(), ARCHIVE_DIGEST)),
        );
        assert_eq!(
            deferred_source(b"/big.bin").expect("the standalone file's source"),
            (url.to_vec(), FILE_DIGEST),
        );
        // An archive member has no address of its own -- its archive's is the
        // one answer -- but it does have a digest, because the archive's covers
        // the ARCHIVE and this one covers the inflated member.
        assert_eq!(
            deferred_source(b"/php").expect("the member's source"),
            (Vec::new(), MEMBER_DIGEST),
        );
    }

    #[test]
    fn an_address_and_digest_survive_a_load_and_re_export() {
        let _guard = TestGuard::acquire();
        // A deferred file written again without its address is one nothing can
        // ever fetch, and one without its digest is one nothing checks.
        let url: &[u8] = b"https://example.invalid/big.bin";
        let image = image_with_deferred_files(url, 45_000);
        load_image(image.len() as u64, image_host(&image)).expect("load image");

        let image = exported(no_bytes());
        let fs = ImageReader::open(&image).unwrap();
        let [archive] = fs.archives() else { panic!("one archive") };
        assert_eq!((archive.id, archive.size, &archive.uri[..]), (3, 8_000_000, ARCHIVE_URI));
        let file = |path| fs.deferred_file(fs.resolve(path, true).unwrap()).unwrap();
        let standalone = file(b"/big.bin");
        assert_eq!((standalone.size, &standalone.uri[..], standalone.digest), (45_000, url, FILE_DIGEST));
        let member = file(b"/php");
        assert_eq!((member.size, member.archive, member.digest), (4_242, 3, MEMBER_DIGEST));
        assert!(member.uri.is_empty(), "a member is addressed by its archive");
        load_image(image.len() as u64, image_host(&image)).unwrap();
        assert_eq!(archive_source(3), Some((ARCHIVE_URI.to_vec(), ARCHIVE_DIGEST)));
    }

    /// A loadable image whose metadata declares `abi`, or declares nothing
    /// when `abi` is `None`.
    fn image_declaring(abi: Option<u32>) -> Vec<u8> {
        let mut image = ImageBuilder::new();
        image.file(ImageBuilder::ROOT, b"plain", 0o644, b"hi");
        if let Some(abi) = abi {
            image.metadata(alloc::format!(r#"{{"version":1,"kernelAbi":{abi}}}"#).as_bytes());
        }
        image.finish()
    }

    /// The calling thread's log as `(level, ts_nsec, text)`.
    fn kernel_log() -> Vec<(u8, u64, alloc::string::String)> {
        crate::kmsg::with_ring(|ring| {
            (ring.oldest_seq()..ring.head_seq())
                .map(|seq| {
                    let record = ring.read_at(seq).unwrap();
                    (record.level, record.ts_nsec, alloc::string::String::from_utf8_lossy(record.text).into_owned())
                })
                .collect()
        })
    }

    #[test]
    fn boot_records_abi_version_wasm_width_memory_budget_and_rootfs_identity() {
        let _guard = TestGuard::acquire();
        crate::kmsg::reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(1_000_000_000));
        let image = image_declaring(Some(wasm_posix_shared::ABI_VERSION));
        let entries = load_image(image.len() as u64, image_host(&image)).expect("load");
        let mut host = crate::test_fixtures::ClockHost::at(3, 500_000_000);
        record_root_image_loaded(&mut host, entries);

        let width = if cfg!(target_pointer_width = "64") { "wasm64" } else { "wasm32" };
        let log = kernel_log();
        assert_eq!(log.len(), 2, "one boot record and one mount record: {log:?}");
        // The kernel's own identity, and the budgets it will refuse against.
        assert_eq!(
            log[0],
            (
                crate::kmsg::LOG_INFO,
                2_500_000_000,
                alloc::format!(
                    "kernel ABI {}, {width}; memory budgets: rootfs metadata {} B, I/O {} B",
                    wasm_posix_shared::ABI_VERSION,
                    metadata_budget_usage().1,
                    io_budget_usage().1,
                )
            )
        );
        // The rootfs identity: what image, and which kernel it says it is for.
        assert!(
            log[1].2.contains(&alloc::format!("{} bytes", image.len()))
                && log[1].2.contains(&alloc::format!("built for kernel ABI {}", wasm_posix_shared::ABI_VERSION)),
            "{log:?}"
        );
    }

    #[test]
    fn mounting_a_vfs_image_records_the_mount() {
        let _guard = TestGuard::acquire();
        crate::kmsg::reset_test_ring();
        crate::kmsg::with_ring(|ring| ring.set_clock_baseline(500_000_000));
        let image = image_declaring(Some(wasm_posix_shared::ABI_VERSION));
        let entries = load_image(image.len() as u64, image_host(&image)).expect("load");
        let mut host = crate::test_fixtures::ClockHost::at(1, 0);
        record_root_image_loaded(&mut host, entries);
        assert_eq!(
            kernel_log()[1],
            (
                crate::kmsg::LOG_INFO,
                500_000_000,
                alloc::format!(
                    "rootfs: mounted VFS image of {} bytes, {entries} entries, built for kernel ABI {}",
                    image.len(),
                    wasm_posix_shared::ABI_VERSION,
                )
            )
        );

        // An image that declares no ABI says so, rather than claiming this
        // kernel's number for it.
        crate::kmsg::reset_test_ring();
        let silent = image_declaring(None);
        let entries = load_image(silent.len() as u64, image_host(&silent)).expect("load");
        record_root_image_loaded(&mut host, entries);
        assert!(kernel_log()[1].2.ends_with("declares no kernel ABI"), "{:?}", kernel_log());
    }

    #[test]
    fn a_root_image_record_needs_a_clock_and_a_loaded_image() {
        let _guard = TestGuard::acquire();
        crate::kmsg::reset_test_ring();
        let image = image_declaring(None);
        let entries = load_image(image.len() as u64, image_host(&image)).expect("load");
        // No clock, no records: neither is stamped with a guess.
        let mut broken = crate::test_fixtures::ClockHost { monotonic: Err(Errno::EIO), realtime: None, clock_reads: 0 };
        record_root_image_loaded(&mut broken, entries);
        assert!(kernel_log().is_empty());
        // Nothing loaded, nothing to say about it.
        reset();
        let mut host = crate::test_fixtures::ClockHost::at(1, 0);
        record_root_image_loaded(&mut host, 0);
        assert!(kernel_log().is_empty());
    }

    #[test]
    fn an_image_built_for_another_kernel_abi_is_refused_at_load() {
        let _guard = TestGuard::acquire();
        // An image is built once and outlives every ABI bump after it, so this
        // is the ordinary consequence of not rebuilding. It fails loudly.
        let load = |abi| {
            let image = image_declaring(abi);
            load_image(image.len() as u64, image_host(&image))
        };
        // EPROTO and not EINVAL: the image is well-formed.
        assert_eq!(load(Some(1)), Err(Errno::EPROTO));
        assert!(load(Some(wasm_posix_shared::ABI_VERSION)).is_ok());
        // An image that declares nothing makes no claim to contradict.
        assert!(load(None).is_ok());
    }

    /// An image from before KIFS v3 is named as what it is. It is not damaged:
    /// it has to be built again.
    #[test]
    fn an_image_in_an_older_format_is_refused() {
        let _guard = TestGuard::acquire();
        let mut image = b"VFSI\x01\0\0\0".to_vec();
        image.resize(8192, 0);
        assert_eq!(load_image(image.len() as u64, image_host(&image)), Err(Errno::EOPNOTSUPP));
        // The filesystem that was inside it had the same magic as a volume.
        let mut body = b"KIFS\x02\0\0\0".to_vec();
        body.resize(8192, 0);
        assert!(load_image(body.len() as u64, image_host(&body)).is_err());
        assert!(ROOTFS.with(|state| state.root.is_none()));
    }

    #[test]
    fn registering_a_half_specified_linkage_is_refused_at_the_call() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");

        // An archive with no member to extract from it.
        assert_eq!(
            insert_lazy_file(b"/a", 4, b"", 10, 0o644, 0, 0, 2, b"", b"", b""),
            Err(Errno::EINVAL),
        );
        // A member with no archive to extract it from.
        assert_eq!(
            insert_lazy_file(b"/b", 0, b"members/x", 10, 0o644, 0, 0, 3, b"", b"", b""),
            Err(Errno::EINVAL),
        );

        // Refused at the CALL, not later at the export. Neither name exists, so
        // the tree is not left holding a file it cannot describe — which is the
        // whole point of checking here rather than in `create_deferred_file`.
        assert!(lstat(b"/a").is_err());
        assert!(lstat(b"/b").is_err());

        // And both whole forms are accepted, so the refusals above are the
        // half-specification and not something else about these calls.
        insert_lazy_file(
            b"/member",
            4,
            b"members/x",
            10,
            0o644,
            0,
            0,
            4,
            b"",
            b"",
            b"",
        )
        .expect("an archive member");
        insert_lazy_file(
            b"/solo",
            0,
            b"",
            10,
            0o644,
            0,
            0,
            5,
            b"",
            b"",
            b"https://example.invalid/x",
        )
        .expect("a standalone fetch");
    }

    #[test]
    fn registering_an_oversized_fetch_description_is_refused() {
        let _guard = TestGuard::acquire();
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        let too_long = alloc::vec![b'x'; crate::sdef::MAX_PAYLOAD_LEN as usize + 1];
        assert_eq!(
            insert_lazy_file(b"/a", 0, b"", 10, 0o644, 0, 0, 2, b"", b"", &too_long),
            Err(Errno::EINVAL),
        );
        assert!(lstat(b"/a").is_err(), "and nothing was created");
    }

    #[test]
    fn exporting_a_member_of_an_archive_with_no_known_length_fails_loudly() {
        let _guard = TestGuard::acquire();
        // `insert_lazy_file` places a member; nothing here declares how long
        // archive 3 is. The export must refuse rather than leave it out.
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        insert_lazy_file(b"/big", 3, b"members/big.bin", 99_999, 0o644, 0, 0, 2, b"", b"", b"")
            .expect("the member itself is well-formed");
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        assert_eq!(export_volume(storage, None, no_bytes()), Err(Errno::EIO));

        // Declaring the length makes the same tree exportable.
        declare_archive(3, 8_000_000).expect("declare");
        let image = exported(no_bytes());
        assert_eq!(ImageReader::open(&image).unwrap().archives()[0].size, 8_000_000);
    }

    #[test]
    fn a_host_write_to_a_symlinked_path_lands_in_the_file_it_names() {
        let _g = TestGuard::acquire();
        // `open` refuses a symlinked final component with ELOOP on purpose:
        // the GUEST's namespace resolver pre-resolves, so a symlink arriving
        // there means `O_NOFOLLOW`. A host-facing raw-path writer does not
        // pre-resolve, and `write_file_at` never closed that gap even though
        // `read_file_at` beside it does.
        //
        // The result was that READING `/bin/bash` through a symlink worked and
        // WRITING it failed ELOOP. It surfaced building the shell package,
        // where the composer materialises bash over a path the rootfs carries
        // as a symlink -- a product build, not a test.
        mkdir(b"/bin", 0o755, 0, 0).expect("mkdir /bin");
        mkdir(b"/usr", 0o755, 0, 0).expect("mkdir /usr");
        mkdir(b"/usr/bin", 0o755, 0, 0).expect("mkdir /usr/bin");
        // A DIFFERENT initial mode, so the chmod a truncating replace performs
        // is observable. With both at 0o755 the write could set the mode of the
        // LINK and nothing would notice -- which is exactly what a surviving
        // mutant showed.
        write_file_at(b"/usr/bin/bash", 0, b"old", 0o600, true, no_bytes())
            .expect("the real file");
        symlink(b"/usr/bin/bash", b"/bin/bash", 0, 0).expect("the alias");

        write_file_at(b"/bin/bash", 0, b"new bytes", 0o755, true, no_bytes())
            .expect("writing through the symlink must not fail ELOOP");

        // The bytes landed in the file the NAME refers to, and the link is
        // still a link rather than having been replaced by a regular file.
        let mut buf = [0u8; 16];
        let n = read_file_at(b"/usr/bin/bash", 0, &mut buf, no_bytes()).expect("read target");
        assert_eq!(&buf[..n], b"new bytes");
        assert_eq!(
            lstat(b"/bin/bash").expect("lstat").st_mode & S_IFMT,
            S_IFLNK,
            "the alias is still a symlink",
        );

        // The MODE landed on the target too. A truncating replace sets the mode
        // explicitly, and it must set it on the file the name refers to --
        // `chmod` here walks directories without following a final symlink, so
        // handing it the raw path would silently re-mode the link instead.
        assert_eq!(
            lstat(b"/usr/bin/bash").expect("lstat").st_mode & 0o7777,
            0o755,
            "the replaced file carries the mode the write asked for",
        );
    }

    #[test]
    fn a_host_write_still_creates_a_file_that_does_not_exist_yet() {
        let _g = TestGuard::acquire();
        // The negative control for the resolution above. A path that does not
        // RESOLVE is one the caller may be about to create, so the raw path
        // stands in -- without this, following symlinks would have turned every
        // creating write into ENOENT, which is exactly what it did on the first
        // attempt and what sixteen tests caught.
        mkdir(b"/etc", 0o755, 0, 0).expect("mkdir /etc");
        write_file_at(b"/etc/fresh", 0, b"created", 0o644, true, no_bytes())
            .expect("a creating write still creates");
        let mut buf = [0u8; 16];
        let n = read_file_at(b"/etc/fresh", 0, &mut buf, no_bytes()).expect("read it back");
        assert_eq!(&buf[..n], b"created");

        // And a missing PARENT is still the caller's error, not a silent
        // creation somewhere else.
        assert_eq!(
            write_file_at(b"/nope/deep", 0, b"x", 0o644, true, no_bytes()).unwrap_err(),
            Errno::ENOENT,
        );
    }

    #[test]
    fn a_deferred_file_with_no_description_exports_as_deferred() {
        let _guard = TestGuard::acquire();
        // Not as an empty file: the image says how big it is, and that its
        // bytes are elsewhere.
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        insert_host_file(b"/php", 77, 4_242, 0o755, 0, 0, 2).expect("base file");
        mark_deferred_base(b"/php").expect("deferred, description unknown");
        let image = exported(no_bytes());
        let fs = ImageReader::open(&image).unwrap();
        let [file] = fs.deferred_files() else { panic!("one deferred file") };
        assert_eq!((file.size, file.archive, file.payload.len()), (4_242, 0, 0));
    }

    #[test]
    fn a_host_file_with_no_description_is_not_exported() {
        let _guard = TestGuard::acquire();
        // Its bytes are ordinary host files, and nothing could fetch them for
        // another computer.
        insert_base_dir(b"/", 0o755, 0, 0, 1).expect("root");
        insert_host_file(b"/walked.bin", 77, 4096, 0o644, 0, 0, 2).expect("base file");
        let storage = SharedJournalStorage(Arc::new(Mutex::new(Vec::new())));
        assert_eq!(export_volume(storage, None, no_bytes()), Err(Errno::ENOTSUP));
    }

    #[test]
    fn an_exported_image_mounts_and_round_trips_the_overlay() {
        let _guard = TestGuard::acquire();
        build_small_overlay();

        let bytes = exported(&mut no_bytes());
        let fs = ImageReader::open(&bytes).unwrap();

        // Directory structure and metadata.
        let etc = fs.resolve(b"/etc", true).expect("/etc");
        assert_eq!(fs.stat(etc).unwrap().mode, S_IFDIR | 0o755);
        let opt = fs.resolve(b"/opt", true).expect("/opt");
        let opt_stat = fs.stat(opt).unwrap();
        assert_eq!(opt_stat.mode, S_IFDIR | 0o700);
        assert_eq!((opt_stat.uid, opt_stat.gid), (7, 9));

        // Overlay-owned bytes.
        let passwd = fs.resolve(b"/etc/passwd", true).expect("/etc/passwd");
        let size = fs.stat(passwd).unwrap().size as usize;
        let mut buf = alloc::vec![0u8; size];
        assert_eq!(fs.read_at(passwd, 0, &mut buf).unwrap(), size);
        assert_eq!(buf, b"root:x:0:0\n");

        // A file large enough to need the single indirect block.
        let big = fs.resolve(b"/opt/big.bin", true).expect("/opt/big.bin");
        let size = fs.stat(big).unwrap().size as usize;
        assert_eq!(size, 45_000);
        let mut buf = alloc::vec![0u8; size];
        assert_eq!(fs.read_at(big, 0, &mut buf).unwrap(), size);
        for (i, b) in buf.iter().enumerate() {
            assert_eq!(*b, (i % 251) as u8, "byte {i}");
        }
        assert_eq!(fs.stat(big).unwrap().mode, S_IFREG | 0o600);

        // Both symlink encodings.
        let link = fs.resolve(b"/pw", false).expect("/pw");
        assert_eq!(fs.read_link(link).unwrap(), b"/etc/passwd");
        let long = fs.resolve(b"/longpw", false).expect("/longpw");
        assert_eq!(
            fs.read_link(long).unwrap(),
            b"/opt/a-target-path-long-enough-to-need-its-own-data-block"
        );
    }

    #[test]
    fn an_exported_image_carries_the_overlay_timestamps() {
        let _guard = TestGuard::acquire();
        set_now(1_700_000_123, 456_000_000);
        write_file_at(b"/stamped", 0, b"x", 0o644, true, no_bytes()).expect("write");
        utimensat(b"/stamped", 12, 125_000_001, -2, 500_000_000, 1_700_000_123, 456_000_000)
            .expect("set signed timestamps");

        let image = exported(no_bytes());
        load_image(image.len() as u64, image_host(&image)).unwrap();
        let stat = lstat(b"/stamped").unwrap();
        assert_eq!((stat.st_atime_sec, stat.st_atime_nsec), (12, 125_000_001));
        assert_eq!((stat.st_mtime_sec, stat.st_mtime_nsec), (-2, 500_000_000));
        assert_eq!((stat.st_ctime_sec, stat.st_ctime_nsec), (1_700_000_123, 456_000_000));
    }

    #[test]
    fn a_setuid_file_survives_the_export() {
        // Both the write and the chown clear a regular file's set-user bit, so
        // this only holds because the export applies ownership before mode.
        let _guard = TestGuard::acquire();
        write_file_at(b"/su", 0, b"#!/bin/sh\n", 0o4755, true, no_bytes()).expect("write");
        chown(b"/su", 0, 0, false).expect("chown");

        let bytes = exported(&mut no_bytes());
        let fs = ImageReader::open(&bytes).unwrap();
        let ino = fs.resolve(b"/su", true).expect("resolve");
        assert_eq!(fs.stat(ino).unwrap().mode & 0o7777, 0o4755);
    }

    #[test]
    fn hard_links_export_as_one_inode_with_two_names() {
        let _guard = TestGuard::acquire();
        write_file_at(b"/a", 0, b"shared", 0o644, true, no_bytes()).expect("write");
        link(b"/a", b"/b").expect("link");

        let bytes = exported(&mut no_bytes());
        let fs = ImageReader::open(&bytes).unwrap();
        let a = fs.resolve(b"/a", true).expect("/a");
        let b = fs.resolve(b"/b", true).expect("/b");
        assert_eq!(a, b, "one inode, not a second copy");
        assert_eq!(fs.stat(a).unwrap().links, 2);
        let mut buf = [0u8; 16];
        let n = fs.read_at(a, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"shared");
    }

    #[test]
    fn special_nodes_survive_image_export_and_reload() {
        let _guard = TestGuard::acquire();
        write_file_at(b"/keep", 0, b"k", 0o644, true, no_bytes()).expect("write");
        mknod_special(b"/sock", 0o755, 0, 0, S_IFSOCK).expect("special");
        mknod_special(b"/fifo", 0o640, 7, 8, S_IFIFO).expect("fifo");

        let bytes = exported(&mut no_bytes());
        let fs = ImageReader::open(&bytes).unwrap();
        assert!(fs.resolve(b"/keep", true).is_ok());
        assert_eq!(fs.stat(fs.resolve(b"/sock", false).unwrap()).unwrap().mode, S_IFSOCK | 0o755);
        let fifo = fs.stat(fs.resolve(b"/fifo", false).unwrap()).unwrap();
        assert_eq!(fifo.mode, S_IFIFO | 0o640);
        assert_eq!((fifo.uid, fifo.gid), (7, 8));

        let container = exported(&mut no_bytes());
        reset();
        load_image(container.len() as u64, image_host(&container)).unwrap();
        assert_eq!(lstat(b"/sock").unwrap().st_mode & S_IFMT, S_IFSOCK);
        assert_eq!(lstat(b"/fifo").unwrap().st_mode & S_IFMT, S_IFIFO);
    }

    #[test]
    fn export_is_deterministic_for_the_same_tree() {
        // Two exports of an unchanged tree must be identical. Without this the
        // image could not be compared to anything, including itself.
        let _guard = TestGuard::acquire();
        build_small_overlay();
        let first = exported(&mut no_bytes());
        let second = exported(&mut no_bytes());
        assert_eq!(first, second);
    }

    #[test]
    fn overlay_mutations_reach_the_exported_image() {
        // The whole reason export moved off the frozen base image: the export
        // must reflect runtime state, not the image the session booted from.
        let _guard = TestGuard::acquire();
        build_small_overlay();
        let before = exported(&mut no_bytes());

        unlink(b"/etc/passwd").expect("unlink");
        write_file_at(b"/etc/group", 0, b"root:x:0:\n", 0o640, true, no_bytes())
            .expect("write group");
        chmod(b"/opt", 0o751).expect("chmod");

        let after = exported(&mut no_bytes());
        assert_ne!(before, after, "a mutated tree must export differently");

        let fs = ImageReader::open(&after).unwrap();
        assert!(fs.resolve(b"/etc/passwd", true).is_err(), "deleted file is gone");
        let group = fs.resolve(b"/etc/group", true).expect("/etc/group");
        assert_eq!(fs.stat(group).unwrap().mode, S_IFREG | 0o640);
        let opt = fs.resolve(b"/opt", true).expect("/opt");
        assert_eq!(fs.stat(opt).unwrap().mode, S_IFDIR | 0o751);
    }

    #[test]
    fn image_backed_files_stream_out_of_the_loaded_image() {
        // The end-to-end shape of image-backed export: the kernel reads a base
        // file's bytes out of the `/` image it mounted, and writes them into a
        // new image, without either image being resident in kernel memory.
        let _guard = TestGuard::acquire();
        let image = tiny_image().to_vec();
        load_image(image.len() as u64, image_host(&image)).expect("load image");

        let exported = exported(&mut image_host(&image));
        let fs = ImageReader::open(&exported).unwrap();

        // Same tree as the source image, read back out of the EXPORTED one.
        let hello = fs.resolve(b"/hello.txt", true).expect("/hello.txt");
        let size = fs.stat(hello).unwrap().size as usize;
        let mut buf = alloc::vec![0u8; size];
        assert_eq!(fs.read_at(hello, 0, &mut buf).unwrap(), size);
        assert_eq!(buf, b"hello sffs\n");

        // The 45000-byte file crosses into the single indirect block on BOTH
        // sides: streamed out of the source image's indirect blocks and written
        // into the exported image's.
        let big = fs.resolve(b"/big.txt", true).expect("/big.txt");
        let size = fs.stat(big).unwrap().size as usize;
        assert_eq!(size, 45_000);
        let mut buf = alloc::vec![0u8; size];
        assert_eq!(fs.read_at(big, 0, &mut buf).unwrap(), size);
        for (i, b) in buf.iter().enumerate() {
            assert_eq!(*b, (i % 251) as u8, "byte {i}");
        }

        let nested = fs.resolve(b"/dir/nested.txt", true).expect("/dir/nested.txt");
        let size = fs.stat(nested).unwrap().size as usize;
        let mut buf = alloc::vec![0u8; size];
        assert_eq!(fs.read_at(nested, 0, &mut buf).unwrap(), size);
        assert_eq!(buf, b"nested\n");

        let link = fs.resolve(b"/link", false).expect("/link");
        assert_eq!(fs.read_link(link).unwrap(), b"hello.txt");
    }

    #[test]
    fn export_reclaims_warmed_clean_read_caches_without_losing_live_contents() {
        let _guard = TestGuard::acquire();
        build_small_overlay();
        let expected = exported(&mut no_bytes());
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let length = 512 * 1024;
        let digest: [u8; 32] = Sha256::digest(vec![7; length]).into();
        ROOTFS.with(|state| {
            for archive in [false, true] {
                let cache = if archive { &mut state.archive_verified_reads } else { &mut state.verified_reads };
                for key in [11, 12] {
                    let mut bytes = cache.allocate_chunk(length).unwrap();
                    bytes.fill(7);
                    cache.install_chunk(key, digest, length as u64, 0, bytes).unwrap();
                }
            }
        });
        let retained = crate::io_buffer::IO_MEMORY.usage().0;
        assert!(retained > baseline + 4 * 1024 * 1024);
        let _limit = crate::io_buffer::test_budget(retained);
        assert_eq!(exported(&mut no_bytes()), expected);
        assert!(crate::io_buffer::IO_MEMORY.usage().0 <= retained - 4 * 1024 * 1024);
    }

}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct StatStamp {
    pub route: u64,
    pub pathname: u64,
    pub inode: u64,
}

static STAT_ROUTE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn revoke_stat_routes() {
    let _ = STAT_ROUTE.try_update(Ordering::AcqRel, Ordering::Acquire, |route| route.checked_add(1));
}

pub(crate) fn stat_stamp(inode: u64) -> Option<StatStamp> {
    if !is_enabled() { return None; }
    let route = STAT_ROUTE.load(Ordering::Acquire);
    if route == u64::MAX { return None; }
    ROOTFS.with(|state| state.mounted_filesystem().stat_stamp(route, inode))
}

pub(crate) fn write_stat_lease_buckets(
    inode: u64, expected: StatStamp, out: &mut [u8],
) -> Option<usize> {
    let route = STAT_ROUTE.load(Ordering::Acquire);
    if route == u64::MAX || route != expected.route || !is_enabled() { return None; }
    ROOTFS.with(|state| state.mounted_filesystem().write_stat_lease_buckets(inode, expected, out))
}
