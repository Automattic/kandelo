//! Recently read 1 MiB chunks of image files, deferred files and archive
//! members on positioned mounts, and of lazy archives on every mount.
//!
//! Nothing here hashes. A downloaded resource's SHA-256 is computed as it
//! arrives (`crate::deferred_digest`) and compared once per read with the
//! image's declaration; image files are covered by the image's own block
//! checks. A chunk is keyed by the file version (key, declared digest and
//! size) so a changed description never reads another version's bytes.

use crate::io_buffer::IoBuffer;
use wasm_posix_shared::Errno;

pub(crate) const CHUNK_BYTES: usize = 1024 * 1024;
const MAX_CHUNKS: usize = 4;

struct CachedChunk {
    key: u64,
    digest: [u8; 32],
    size: u64,
    chunk: usize,
    bytes: IoBuffer<u8>,
}

pub(crate) struct VerifiedReadCache {
    chunks: IoBuffer<CachedChunk>,
}

impl VerifiedReadCache {
    pub(crate) const fn new() -> Self {
        Self { chunks: IoBuffer::new() }
    }

    pub(crate) fn invalidate(&mut self, key: u64) {
        self.chunks.retain(|chunk| chunk.key != key);
    }

    /// Release every cached chunk under I/O memory pressure.
    pub(crate) fn clear(&mut self) {
        self.chunks.clear();
    }

    pub(crate) fn allocate_chunk(&mut self, length: usize) -> Result<IoBuffer<u8>, Errno> {
        if length > CHUNK_BYTES { return Err(Errno::EINVAL); }
        loop {
            match allocate_buffer(length) {
                Ok(mut bytes) => { bytes.resize(length, 0); return Ok(bytes); }
                Err(Errno::ENOMEM) if !self.chunks.is_empty() => { self.chunks.remove(0); }
                Err(error) => return Err(error),
            }
        }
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
        bytes: IoBuffer<u8>,
    ) -> Result<(), Errno> {
        let start = (chunk as u64).checked_mul(CHUNK_BYTES as u64).ok_or(Errno::EIO)?;
        let length = size.checked_sub(start).ok_or(Errno::EIO)?.min(CHUNK_BYTES as u64);
        if bytes.len() as u64 != length || bytes.capacity() > CHUNK_BYTES {
            return Err(Errno::EIO);
        }
        self.chunks.retain(|entry| entry.key != key || entry.chunk != chunk);
        if self.chunks.len() == MAX_CHUNKS {
            self.chunks.remove(0);
        }
        if self.chunks.capacity() == 0 { self.chunks = allocate_buffer(MAX_CHUNKS)?; }
        self.chunks.push(CachedChunk { key, digest, size, chunk, bytes });
        Ok(())
    }
}

fn allocate_buffer<Value>(capacity: usize) -> Result<IoBuffer<Value>, Errno> {
    IoBuffer::allocate(capacity, false, |values| values.try_reserve_exact(capacity).map_err(|_| Errno::ENOMEM))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn owned(values: &[u8]) -> IoBuffer<u8> {
        let mut result = allocate_buffer(values.len()).unwrap_or_else(|error| {
            panic!("cache fixture allocation failed: {error:?}; budget={:?}", crate::io_buffer::IO_MEMORY.snapshot())
        });
        result.extend_from_slice(values);
        result
    }

    #[test]
    fn chunk_cache_checks_identity_and_lru_bounds() {
        let (retained, limit) = crate::io_buffer::IO_MEMORY.usage();
        let fixture_allowance = 2 * (MAX_CHUNKS + 2) * CHUNK_BYTES;
        let _budget = crate::io_buffer::test_budget(limit.max(retained + fixture_allowance));
        let mut cache = VerifiedReadCache::new();
        let data = vec![7; CHUNK_BYTES];
        let digest = [9; 32];
        let size = data.len() as u64;
        for key in 1..=6 {
            cache.install_chunk(key, digest, size, 0, owned(&data)).unwrap();
        }
        assert_eq!(cache.chunks.len(), MAX_CHUNKS);
        assert!(cache.copy_at(1, digest, size, 0, &mut [0; 1]).is_none());
        assert_eq!(cache.copy_at(3, digest, size, 0, &mut [0; 1]), Some(1));
        cache.install_chunk(1, digest, size, 0, owned(&data)).unwrap();
        assert!(cache.chunks.iter().any(|entry| entry.key == 3));
        assert!(!cache.chunks.iter().any(|entry| entry.key == 4));
        // Another version of the same file does not see these bytes.
        assert!(cache.copy_at(3, [0; 32], size, 0, &mut [0; 1]).is_none());
        assert!(cache.copy_at(3, digest, size + 1, 0, &mut [0; 1]).is_none());
        // A chunk of the wrong length is refused.
        assert_eq!(cache.install_chunk(3, digest, size, 0, owned(&[7; 16])), Err(Errno::EIO));
        cache.invalidate(3);
        assert!(cache.copy_at(3, digest, size, 0, &mut [0; 1]).is_none());
    }

    #[test]
    fn payload_admission_evicts_old_chunks() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut cache = VerifiedReadCache::new();
        let data = vec![7; CHUNK_BYTES];
        let digest = [9; 32];
        cache.install_chunk(7, digest, data.len() as u64, 0, owned(&data)).unwrap();
        let used = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(used);
            let mut replacement = cache.allocate_chunk(CHUNK_BYTES).unwrap();
            replacement.copy_from_slice(&data);
            assert!(cache.chunks.is_empty());
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, used);
            cache.install_chunk(7, digest, data.len() as u64, 0, replacement).unwrap();
            assert_eq!(cache.copy_at(7, digest, data.len() as u64, 0, &mut [0]), Some(1));
        }
        drop(cache);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }
}
