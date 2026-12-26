//! The image a builder is saving, held here until it has been read out. The
//! module imports nothing, so it cannot hand the bytes to a file as it writes
//! them, and a volume's superblocks are written after everything they cover.
use alloc::boxed::Box;
use alloc::vec::Vec;
use runtime_core::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;

/// Growing one buffer would copy the image and need room for both copies.
const CHUNK_BYTES: usize = 1 << 20;

pub(super) struct SavedImage {
    chunks: Vec<Box<[u8]>>,
    length: u64,
}

struct SavedImageSlot(core::cell::UnsafeCell<Option<SavedImage>>);

// SAFETY: one builder drives this module on one thread, as for the allocator.
unsafe impl Sync for SavedImageSlot {}

static SAVED: SavedImageSlot = SavedImageSlot(core::cell::UnsafeCell::new(None));

fn slot() -> &'static mut Option<SavedImage> {
    // SAFETY: as above, and no caller in this file holds one across another.
    unsafe { &mut *SAVED.0.get() }
}

pub(super) fn release() {
    *slot() = None;
}

/// Write the tree as an image and return its length.
pub(super) fn write() -> Result<u64, Errno> {
    release();
    super::seal_export_archives()?;
    let mut image = SavedImage::new();
    runtime_core::rootfs::export_volume(&mut image, None, super::image_source)?;
    let length = image.length;
    *slot() = Some(image);
    Ok(length)
}

pub(super) fn read(offset: u64, output: &mut [u8]) -> Result<usize, Errno> {
    let mut image = slot().as_mut().ok_or(Errno::EINVAL)?;
    let count = image.length.saturating_sub(offset).min(output.len() as u64) as usize;
    image.read_exact_at(offset, &mut output[..count])?;
    Ok(count)
}

impl SavedImage {
    pub(super) fn new() -> Self {
        Self { chunks: Vec::new(), length: 0 }
    }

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

impl PositionedStorage for &mut SavedImage {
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
