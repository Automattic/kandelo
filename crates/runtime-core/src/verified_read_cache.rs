//! Recently read 1 MiB chunks of image files, deferred files and archive
//! members on positioned mounts, and of lazy archives on every mount.
//!
//! Nothing here hashes. A downloaded resource's SHA-256 is computed as it
//! arrives (`crate::deferred_digest`) and compared once per read with the
//! image's declaration; image files are covered by the image's own block
//! checks. A chunk is keyed by the file version (key, declared digest and
//! size) so a changed description never reads another version's bytes.
//!
//! The chunks are not charged to the kernel's I/O budget, for the reason that
//! `crate::page_cache` gives: what is kept only for speed must not make a
//! program's request fail with `ENOMEM`. They have a bound of their own.

use alloc::vec::Vec;
use wasm_posix_shared::Errno;

pub(crate) const CHUNK_BYTES: usize = 1024 * 1024;
const MAX_CHUNKS: usize = 4;

/// How many bytes one cache may keep, from the kernel's I/O limit. A kernel
/// with little memory keeps one whole chunk, or a few small files.
fn most_bytes() -> usize {
    if crate::page_cache::has_full_io_limit() { MAX_CHUNKS * CHUNK_BYTES } else { CHUNK_BYTES }
}

struct CachedChunk {
    key: u64,
    digest: [u8; 32],
    size: u64,
    chunk: usize,
    bytes: Vec<u8>,
}

pub(crate) struct VerifiedReadCache {
    /// The one used last comes last.
    chunks: Vec<CachedChunk>,
}

impl VerifiedReadCache {
    pub(crate) const fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    pub(crate) fn invalidate(&mut self, key: u64) {
        self.chunks.retain(|chunk| chunk.key != key);
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Release every cached chunk.
    pub(crate) fn clear(&mut self) {
        self.chunks.clear();
    }

    /// Forget what was used longest ago until there is room for one more
    /// chunk of `length` bytes.
    fn make_room(&mut self, length: usize) {
        let held: usize = self.chunks.iter().map(|chunk| chunk.bytes.len()).sum();
        let mut over = (held + length).saturating_sub(most_bytes());
        while !self.chunks.is_empty() && (over > 0 || self.chunks.len() >= MAX_CHUNKS) {
            over = over.saturating_sub(self.chunks.remove(0).bytes.len());
        }
    }

    pub(crate) fn allocate_chunk(&mut self, length: usize) -> Result<Vec<u8>, Errno> {
        if length > CHUNK_BYTES { return Err(Errno::EINVAL); }
        self.make_room(length);
        let mut bytes = Vec::new();
        while bytes.try_reserve_exact(length).is_err() {
            if self.chunks.is_empty() { return Err(Errno::ENOMEM); }
            self.chunks.remove(0);
        }
        bytes.resize(length, 0);
        Ok(bytes)
    }

    /// Copy cached bytes of this exact file version at `offset`, if its chunk
    /// is cached.
    pub(crate) fn copy_at(
        &mut self,
        key: u64,
        digest: [u8; 32],
        size: u64,
        offset: u64,
        target: &mut [u8],
    ) -> Option<usize> {
        let chunk = usize::try_from(offset / CHUNK_BYTES as u64).ok()?;
        let index = self.chunks.iter().position(|entry| {
            entry.key == key && entry.digest == digest && entry.size == size && entry.chunk == chunk
        })?;
        let start = (offset % CHUNK_BYTES as u64) as usize;
        let page = self.chunks.remove(index);
        let count = target.len().min(page.bytes.len().checked_sub(start)?);
        target[..count].copy_from_slice(&page.bytes[start..start + count]);
        self.chunks.push(page);
        Some(count)
    }

    /// Keep one chunk for later reads.
    pub(crate) fn install_chunk(
        &mut self,
        key: u64,
        digest: [u8; 32],
        size: u64,
        chunk: usize,
        bytes: Vec<u8>,
    ) -> Result<(), Errno> {
        let start = (chunk as u64).checked_mul(CHUNK_BYTES as u64).ok_or(Errno::EIO)?;
        let length = size.checked_sub(start).ok_or(Errno::EIO)?.min(CHUNK_BYTES as u64);
        if bytes.len() as u64 != length || bytes.capacity() > CHUNK_BYTES {
            return Err(Errno::EIO);
        }
        self.chunks.retain(|entry| entry.key != key || entry.chunk != chunk);
        self.make_room(bytes.len());
        self.chunks.try_reserve_exact(1).map_err(|_| Errno::ENOMEM)?;
        self.chunks.push(CachedChunk { key, digest, size, chunk, bytes });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn chunk_cache_checks_identity_and_lru_bounds() {
        let _budget = crate::io_buffer::test_budget(crate::page_cache::FULL_IO_LIMIT);
        let mut cache = VerifiedReadCache::new();
        let data = vec![7; CHUNK_BYTES];
        let digest = [9; 32];
        let size = data.len() as u64;
        for key in 1..=6 {
            cache.install_chunk(key, digest, size, 0, data.clone()).unwrap();
        }
        assert_eq!(cache.chunks.len(), MAX_CHUNKS);
        assert!(cache.copy_at(1, digest, size, 0, &mut [0; 1]).is_none());
        assert_eq!(cache.copy_at(3, digest, size, 0, &mut [0; 1]), Some(1));
        cache.install_chunk(1, digest, size, 0, data.clone()).unwrap();
        assert!(cache.chunks.iter().any(|entry| entry.key == 3));
        assert!(!cache.chunks.iter().any(|entry| entry.key == 4));
        // Another version of the same file does not see these bytes.
        assert!(cache.copy_at(3, [0; 32], size, 0, &mut [0; 1]).is_none());
        assert!(cache.copy_at(3, digest, size + 1, 0, &mut [0; 1]).is_none());
        // A chunk of the wrong length is refused.
        assert_eq!(cache.install_chunk(3, digest, size, 0, vec![7; 16]), Err(Errno::EIO));
        cache.invalidate(3);
        assert!(cache.copy_at(3, digest, size, 0, &mut [0; 1]).is_none());
    }

    #[test]
    fn a_small_kernel_keeps_one_whole_chunk_or_a_few_small_files() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let _budget = crate::io_buffer::test_budget(crate::page_cache::FULL_IO_LIMIT - 1);
        let digest = [9; 32];
        let mut cache = VerifiedReadCache::new();
        let mut keep = |key: u64, length: usize| {
            let bytes = cache.allocate_chunk(length).unwrap();
            cache.install_chunk(key, digest, length as u64, 0, bytes).unwrap();
            cache.chunks.iter().map(|chunk| chunk.key).collect::<Vec<_>>()
        };
        assert_eq!(keep(1, CHUNK_BYTES), [1]);
        assert_eq!(keep(2, CHUNK_BYTES), [2]);
        for key in 3..=6 {
            keep(key, 1000);
        }
        assert_eq!(keep(7, 1000), [4, 5, 6, 7]);
        // Together with the others it would be too much.
        assert_eq!(keep(8, CHUNK_BYTES - 1500), [7, 8]);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline, "nobody else has less room");
    }
}
