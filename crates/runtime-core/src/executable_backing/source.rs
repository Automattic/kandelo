use super::{EXECUTABLES, RawRegular, index};
use crate::process::HostIO;
use sha2::{Digest, Sha256};
use core::num::NonZeroU64;
use wasm_posix_shared::{Errno, WasmStat, WasmStatfs};

/// SHA-256 digests of recently bound source file versions. A kernel file
/// version names one content state: every write or truncate clears it, and
/// an ID is never reused. A digest therefore stays correct for as long as
/// it is kept, and launching the same unchanged program again skips the
/// hash. Slots are reused in order; a miss just hashes the bytes.
const DIGEST_CACHE_SLOTS: usize = 32;

struct DigestCache {
    slots: [(u64, [u8; 32]); DIGEST_CACHE_SLOTS],
    next: usize,
}

impl DigestCache {
    const fn new() -> Self {
        Self { slots: [(0, [0; 32]); DIGEST_CACHE_SLOTS], next: 0 }
    }
}

#[cfg(not(test))]
struct Global(core::cell::UnsafeCell<DigestCache>);
// Production access runs inside a serialized kernel entry, and no borrow
// outlives the call that takes it.
#[cfg(not(test))]
unsafe impl Sync for Global {}
#[cfg(not(test))]
static DIGESTS: Global = Global(core::cell::UnsafeCell::new(DigestCache::new()));
#[cfg(test)]
std::thread_local! {
    static DIGESTS: core::cell::RefCell<DigestCache> = const { core::cell::RefCell::new(DigestCache::new()) };
}

fn with_digests<R>(operation: impl FnOnce(&mut DigestCache) -> R) -> R {
    #[cfg(test)]
    { DIGESTS.with(|cache| operation(&mut cache.borrow_mut())) }
    #[cfg(not(test))]
    { operation(unsafe { &mut *DIGESTS.0.get() }) }
}

fn cached_digest(version: NonZeroU64) -> Option<[u8; 32]> {
    with_digests(|cache| cache.slots.iter().find(|(id, _)| *id == version.get()).map(|(_, digest)| *digest))
}

fn remember_digest(version: NonZeroU64, digest: [u8; 32]) {
    with_digests(|cache| {
        let next = cache.next;
        cache.slots[next] = (version.get(), digest);
        cache.next = (next + 1) % DIGEST_CACHE_SLOTS;
    });
}

#[cfg(test)]
pub(crate) fn has_cached_digest(version: NonZeroU64) -> bool {
    cached_digest(version).is_some()
}

#[derive(Clone, Copy)]
pub(crate) struct SourceBinding {
    device: u64,
    inode: u64,
    length: u64,
    digest: [u8; 32],
    pub(super) expose_source: bool,
}

impl SourceBinding {
    /// `version` is the kernel file version `bytes` were read from, when the
    /// caller has checked that it is still current. Its digest is reused
    /// from an earlier binding of the same version instead of hashed again.
    pub(crate) fn from_observed(
        stat: &WasmStat,
        bytes: &[u8],
        version: Option<NonZeroU64>,
    ) -> Result<Self, Errno> {
        if stat.st_size != bytes.len() as u64 {
            return Err(Errno::ETXTBSY);
        }
        let digest = match version.and_then(cached_digest) {
            Some(digest) => digest,
            None => {
                let mut hash = Sha256::new();
                for chunk in bytes.chunks(64 * 1024) {
                    hash.update(chunk);
                }
                let digest = hash.finalize().into();
                if let Some(version) = version {
                    remember_digest(version, digest);
                }
                digest
            }
        };
        Ok(Self {
            device: stat.st_dev,
            inode: stat.st_ino,
            length: stat.st_size,
            digest,
            expose_source: false,
        })
    }

    pub(crate) fn with_visible_source(mut self) -> Self {
        self.expose_source = true;
        self
    }

    pub(crate) fn matches_digest(&self, digest: &[u8; 32]) -> bool {
        self.digest == *digest
    }

    pub(super) fn check_identity(self, stat: &WasmStat) -> Result<(), Errno> {
        if stat.st_dev != self.device
            || stat.st_ino != self.inode
            || stat.st_size != self.length
            || stat.st_mode & wasm_posix_shared::mode::S_IFMT != wasm_posix_shared::mode::S_IFREG
        {
            return Err(Errno::ETXTBSY);
        }
        Ok(())
    }
}

fn bound_source(handle: i64) -> Result<(RawRegular, SourceBinding), Errno> {
    EXECUTABLES.with(|table| {
        let pair = table.get(index(handle)?).ok_or(Errno::EBADF)?;
        Ok((pair.source, pair.source_binding.ok_or(Errno::ENOTSUP)?))
    })
}

pub(crate) fn source_stat(handle: i64, host: &mut dyn HostIO) -> Result<WasmStat, Errno> {
    let (source, binding) = bound_source(handle)?;
    let stat = source.stat(host)?;
    binding.check_identity(&stat)?;
    Ok(stat)
}

pub(crate) fn source_statfs(handle: i64, host: &mut dyn HostIO) -> Result<WasmStatfs, Errno> {
    let (source, _) = bound_source(handle)?;
    if crate::rootfs::is_rootfs_file_handle(source.handle) {
        crate::rootfs::statfs_for_exec(b"/")
    } else if crate::tmpfs::is_tmpfs_file_handle(source.handle) {
        crate::tmpfs::fstatfs(source.handle)
    } else {
        host.host_fstatfs(source.handle)
    }
}

pub(crate) fn source_generation(handle: i64) -> Result<Option<u64>, Errno> {
    let (source, _) = bound_source(handle)?;
    if crate::rootfs::is_rootfs_file_handle(source.handle) {
        crate::rootfs::content_generation(source.handle).map(Some)
    } else if crate::tmpfs::is_tmpfs_file_handle(source.handle) {
        crate::tmpfs::content_generation(source.handle).map(Some)
    } else {
        Ok(None)
    }
}

pub(crate) fn verify_source(handle: i64, host: &mut dyn HostIO) -> Result<(), Errno> {
    let (source, binding) = bound_source(handle)?;
    binding.check_identity(&source.stat(host)?)?;
    let mut digest = Sha256::new();
    let mut scratch = [0; 64 * 1024];
    let mut offset = 0;
    while offset < binding.length {
        let wanted = scratch
            .len()
            .min(usize::try_from(binding.length - offset).unwrap_or(usize::MAX));
        let count = source.read(
            i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)?,
            &mut scratch[..wanted],
            host,
        )?;
        if count == 0 || count > wanted {
            return Err(Errno::ETXTBSY);
        }
        digest.update(&scratch[..count]);
        offset += count as u64;
    }
    if <[u8; 32]>::from(digest.finalize()) != binding.digest {
        return Err(Errno::ETXTBSY);
    }
    binding.check_identity(&source.stat(host)?)
}
