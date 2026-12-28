//! A file in this module's memory: the disk of an image that is small enough,
//! and an image until it has been read out.
use alloc::boxed::Box;
use alloc::vec::Vec;
use runtime_core::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;

/// Growing one buffer would copy the bytes and need room for both copies.
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct MemoryDisk {
    chunks: Vec<Box<[u8]>>,
    length: u64,
}

struct ImageSlot(core::cell::UnsafeCell<Option<MemoryDisk>>);

// SAFETY: one builder drives this module on one thread, as for the allocator.
unsafe impl Sync for ImageSlot {}

/// The image a builder is saving. The default module imports nothing, so it
/// cannot hand the bytes to a file as it writes them, and a volume's
/// superblocks are written after everything they cover.
static SAVED: ImageSlot = ImageSlot(core::cell::UnsafeCell::new(None));

fn saved() -> &'static mut Option<MemoryDisk> {
    // SAFETY: as above, and no caller in this file holds one across another.
    unsafe { &mut *SAVED.0.get() }
}

pub(super) fn release_saved() {
    *saved() = None;
}

/// Write the tree as an image and return its length.
pub(super) fn save() -> Result<u64, Errno> {
    release_saved();
    super::seal_export_archives()?;
    let mut image = MemoryDisk::default();
    runtime_core::rootfs::export_volume(&mut image, None, super::no_source)?;
    let length = image.length;
    *saved() = Some(image);
    Ok(length)
}

pub(super) fn read_saved(offset: u64, output: &mut [u8]) -> Result<usize, Errno> {
    let image = saved().as_mut().ok_or(Errno::EINVAL)?;
    let count = image.length.saturating_sub(offset).min(output.len() as u64) as usize;
    image.read_exact_at(offset, &mut output[..count])?;
    Ok(count)
}

impl MemoryDisk {
    #[cfg(test)]
    pub(super) fn into_bytes(self) -> Vec<u8> {
        let mut bytes = self.chunks.concat();
        bytes.truncate(self.length as usize);
        bytes
    }

    fn each_part(
        &mut self,
        offset: u64,
        length: usize,
        mut visit: impl FnMut(&mut [u8], core::ops::Range<usize>),
    ) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EFBIG)?;
        let mut done = 0;
        while done < length {
            let at = start + done;
            let from = at % CHUNK_BYTES;
            let count = (CHUNK_BYTES - from).min(length - done);
            let chunk = self.chunks.get_mut(at / CHUNK_BYTES).ok_or(Errno::EIO)?;
            visit(&mut chunk[from..from + count], done..done + count);
            done += count;
        }
        Ok(())
    }
}

impl PositionedStorage for MemoryDisk {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.length)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        if offset.checked_add(bytes.len() as u64).is_none_or(|end| end > self.length) {
            return Err(Errno::EIO);
        }
        self.each_part(offset, bytes.len(), |part, at| bytes[at].copy_from_slice(part))
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let end = offset.checked_add(bytes.len() as u64).ok_or(Errno::EFBIG)?;
        if end > self.length {
            self.truncate(end)?;
        }
        self.each_part(offset, bytes.len(), |part, at| part.copy_from_slice(&bytes[at]))
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        let chunks = usize::try_from(length).map_err(|_| Errno::EFBIG)?.div_ceil(CHUNK_BYTES);
        while self.chunks.len() < chunks {
            let mut chunk = Vec::new();
            chunk.try_reserve_exact(CHUNK_BYTES).map_err(|_| Errno::ENOMEM)?;
            chunk.resize(CHUNK_BYTES, 0);
            self.chunks.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            self.chunks.push(chunk.into_boxed_slice());
        }
        self.chunks.truncate(chunks);
        if length < self.length {
            // What is written here later must not find the old bytes after it.
            let from = (length % CHUNK_BYTES as u64) as usize;
            if from != 0 && let Some(last) = self.chunks.last_mut() {
                last[from..].fill(0);
            }
        }
        self.length = length;
        Ok(())
    }
}
