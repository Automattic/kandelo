//! Positioned storage for a frozen checkpoint and the mounted journal's live tree.
use super::checkpoint_identity;
use crate::IoBuffer;
use crate::kifs_v3::{BLOCK_BYTES, KifsNamespace, KifsVolume, SUPERBLOCK_BYTES, offset};
use crate::positioned_storage::PositionedStorage;
use alloc::boxed::Box;
use wasm_posix_shared::Errno;

const LIVE_TAIL_LIMIT: usize = 8 * 1024 * 1024;
/// A tail this long is worth a checkpoint when memory refuses its growth.
/// A shorter one frees too little: asking again could loop without progress.
const RECLAIMABLE_TAIL_BYTES: usize = 1024 * 1024;

// 2026-11-30: Let KIFS validate and expose buffered operations using its
// normal tree. Its new pages and root slots stay in admitted memory.
// The separate journal is the only storage that sync acknowledges.
struct LiveStorage {
    base: Box<dyn PositionedStorage + Send>,
    base_end: u64,
    tail: IoBuffer<u8>,
    roots: [Option<[u8; SUPERBLOCK_BYTES]>; 2],
}

pub(crate) fn open_frozen_checkpoint(
    base: KifsVolume<Box<dyn PositionedStorage + Send>>,
) -> Result<(KifsNamespace<Box<dyn PositionedStorage + Send>>, [u8; 32]), Errno> {
    if base.pending_operations != 0
        || base.publication_error.is_some()
        || base.handoff_pending
        || base.journal_tail_start.is_some()
    {
        return Err(Errno::EBUSY);
    }
    let binding = checkpoint_identity(&base);
    let committed = base.live;
    let first_write_slot = base.first_write_slot;
    let base_end = offset(committed.end)?;
    let storage: Box<dyn PositionedStorage + Send> = Box::new(LiveStorage {
        base: base.into_storage(),
        base_end,
        tail: IoBuffer::new(),
        roots: [None; 2],
    });
    // 2026-12-02: Open or build already selected the checkpoint's committed
    // roots under this owner's handle. The empty overlay retains that exact
    // commit, so wrapping it needs no second read of the root replicas.
    let mut volume = KifsVolume::from_committed(storage, committed, first_write_slot);
    volume.verify_root()?;
    // 2026-11-30: Only the wrapper created here owns every byte after
    // the verified checkpoint. Scope the in-memory references to it.
    volume.journal_tail_start = Some(committed.end);
    let mut namespace = KifsNamespace::open(volume)?;
    namespace.enable_lookup_cache();
    namespace.enable_group_commit();
    Ok((namespace, binding))
}

/// Route an already validated, empty live namespace to its future handle.
/// The caller must keep it inert until that handle serves the same checkpoint.
pub(crate) fn rebind_frozen_checkpoint(
    namespace: &mut KifsNamespace<Box<dyn PositionedStorage + Send>>,
    active: Box<dyn PositionedStorage + Send>,
) -> Result<(), Errno> {
    let tail_start = namespace.volume.journal_tail_start.ok_or(Errno::EIO)?;
    if namespace.volume.live.end != tail_start {
        return Err(Errno::EBUSY);
    }
    let base_end = offset(tail_start)?;
    namespace.volume.storage = Box::try_new(LiveStorage {
        base: active,
        base_end,
        tail: IoBuffer::new(),
        roots: [None; 2],
    })
    .map_err(|_| Errno::ENOMEM)?;
    Ok(())
}

impl PositionedStorage for LiveStorage {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.base_end + self.tail.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let end = offset.checked_add(dst.len() as u64).ok_or(Errno::EIO)?;
        if end > self.len()? {
            return Err(Errno::EIO);
        }
        let base_bytes = self.base_end.saturating_sub(offset).min(dst.len() as u64) as usize;
        if base_bytes != 0 {
            self.base.read_exact_at(offset, &mut dst[..base_bytes])?;
            for (slot, root) in self.roots.iter().enumerate() {
                if let Some(root) = root {
                    let start = (slot * BLOCK_BYTES) as u64;
                    let first = start.max(offset);
                    let last = (start + SUPERBLOCK_BYTES as u64).min(offset + base_bytes as u64);
                    if first < last {
                        dst[(first - offset) as usize..(last - offset) as usize].copy_from_slice(
                            &root[(first - start) as usize..(last - start) as usize],
                        );
                    }
                }
            }
        }
        if base_bytes != dst.len() {
            let start = (offset + base_bytes as u64 - self.base_end) as usize;
            dst[base_bytes..].copy_from_slice(&self.tail[start..(end - self.base_end) as usize]);
        }
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        if offset < self.base_end {
            let slot = match offset {
                0 => 0,
                value if value == BLOCK_BYTES as u64 => 1,
                _ => return Err(Errno::EIO),
            };
            self.roots[slot] = Some(src.try_into().map_err(|_| Errno::EIO)?);
            return Ok(());
        }

        let start = usize::try_from(offset - self.base_end).map_err(|_| Errno::EAGAIN)?;
        if start > self.tail.len() {
            return Err(Errno::EIO);
        }
        let end = start
            .checked_add(src.len())
            .filter(|&end| end <= LIVE_TAIL_LIMIT)
            .ok_or(Errno::EAGAIN)?;
        if end > self.tail.len() {
            if end > self.tail.capacity() {
                let capacity = end.max((2 * self.tail.capacity()).min(LIVE_TAIL_LIMIT));
                // The checkpoint EAGAIN asks for releases the whole tail, so
                // a refused growth is backpressure like a full tail, not the
                // end of memory. Other users can hold most of the I/O budget:
                // a large shared mapping keeps a copy of itself there.
                self.tail.try_reserve_exact(capacity - self.tail.len()).map_err(|error| {
                    if error == Errno::ENOMEM && self.tail.len() >= RECLAIMABLE_TAIL_BYTES { Errno::EAGAIN } else { error }
                })?;
            }
            self.tail.resize(end, 0);
        }
        self.tail[start..end].copy_from_slice(src);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, _len: u64) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io_buffer::{IO_MEMORY, test_budget};

    struct Empty;
    impl PositionedStorage for Empty {
        fn len(&mut self) -> Result<u64, Errno> { Ok(0) }
        fn read_exact_at(&mut self, _: u64, _: &mut [u8]) -> Result<(), Errno> { Err(Errno::EIO) }
        fn write_all_at(&mut self, _: u64, _: &[u8]) -> Result<(), Errno> { Err(Errno::EIO) }
        fn flush(&mut self) -> Result<(), Errno> { Ok(()) }
        fn truncate(&mut self, _: u64) -> Result<(), Errno> { Err(Errno::EOPNOTSUPP) }
    }

    #[test]
    fn a_long_tail_that_memory_refuses_to_grow_asks_for_a_checkpoint() {
        let block = [7; BLOCK_BYTES];
        for (length, refusal) in [
            (RECLAIMABLE_TAIL_BYTES, Errno::EAGAIN),
            (RECLAIMABLE_TAIL_BYTES - BLOCK_BYTES, Errno::ENOMEM),
        ] {
            let _serial = test_budget(IO_MEMORY.usage().1);
            let mut tail = IoBuffer::try_with_capacity(length).unwrap();
            tail.resize(length, 1);
            let mut live = LiveStorage { base: Box::new(Empty), base_end: 0, tail, roots: [None; 2] };
            IO_MEMORY.set_limit(IO_MEMORY.usage().0).unwrap();
            assert_eq!(live.write_all_at(length as u64, &block), Err(refusal));
            // Bytes already accepted are still there and still writable.
            assert_eq!(live.tail.len(), length);
            live.write_all_at(0, &block).unwrap();
            assert_eq!(live.tail[..BLOCK_BYTES], block);
        }
    }
}
