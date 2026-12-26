//! A positioned, read-only source of bytes, such as an image.
use alloc::vec::Vec;
use wasm_posix_shared::Errno;

/// A positioned, read-only byte source for one image.
///
/// Every read must answer synchronously. Resident images use a `memcpy`;
/// browser OPFS images use positioned reads from a worker-owned sync handle.
pub trait BlockSource {
    /// Total length of the image in bytes.
    fn len(&self) -> u64;

    /// Fill `dst` from `offset`. Any range that is not wholly within the
    /// source is `EIO` — the same failure a short slice index produced before
    /// this became a cursor.
    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl BlockSource for [u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        let end = start.checked_add(dst.len()).ok_or(Errno::EIO)?;
        let src = self.get(start..end).ok_or(Errno::EIO)?;
        dst.copy_from_slice(src);
        Ok(())
    }
}

impl BlockSource for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }

    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        <[u8] as BlockSource>::read_exact_at(self.as_slice(), offset, dst)
    }
}

impl<T: BlockSource + ?Sized> BlockSource for &T {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_exact_at(&self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        (**self).read_exact_at(offset, dst)
    }
}
