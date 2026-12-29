//! Byte storage and bounded page caching shared by persistent filesystem formats.
use alloc::boxed::Box;
use wasm_posix_shared::Errno;

/// Takes the bytes of an index page up to its free space, those after it, and
/// whether an earlier look found that the page has its checksum. Returns whether
/// it has. A page can also come as a whole, with nothing after it.
pub type LookAtPage<'a> = dyn FnMut(&[u8], &[u8], bool) -> bool + 'a;

pub trait PositionedStorage {
    fn len(&mut self) -> Result<u64, Errno>;
    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno>;
    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno>;
    fn flush(&mut self) -> Result<(), Errno>;
    fn truncate(&mut self, len: u64) -> Result<(), Errno>;
    /// Nobody will read these bytes again.
    fn discard(&mut self, _offset: u64, _length: usize) {}
    /// Get the memory to write over these bytes, if they are in memory.
    fn reserve(&mut self, _offset: u64, _length: usize) -> Result<(), Errno> {
        Ok(())
    }
    /// Show an index page to `look` where it is in memory, if it is. `check` is
    /// the checksum that the page should have.
    fn look_at_page(&mut self, _offset: u64, _check: u32, _look: &mut LookAtPage<'_>) -> bool {
        false
    }
}

impl<T: PositionedStorage + ?Sized> PositionedStorage for Box<T> {
    fn len(&mut self) -> Result<u64, Errno> {
        (**self).len()
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        (**self).read_exact_at(offset, dst)
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        (**self).write_all_at(offset, src)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        (**self).flush()
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        (**self).truncate(len)
    }

    fn discard(&mut self, offset: u64, length: usize) {
        (**self).discard(offset, length)
    }

    fn reserve(&mut self, offset: u64, length: usize) -> Result<(), Errno> {
        (**self).reserve(offset, length)
    }

    fn look_at_page(&mut self, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        (**self).look_at_page(offset, check, look)
    }
}

impl<T: PositionedStorage + ?Sized> PositionedStorage for &mut T {
    fn len(&mut self) -> Result<u64, Errno> {
        (**self).len()
    }

    fn read_exact_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), Errno> {
        (**self).read_exact_at(offset, dst)
    }

    fn write_all_at(&mut self, offset: u64, src: &[u8]) -> Result<(), Errno> {
        (**self).write_all_at(offset, src)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        (**self).flush()
    }

    fn truncate(&mut self, len: u64) -> Result<(), Errno> {
        (**self).truncate(len)
    }

    fn discard(&mut self, offset: u64, length: usize) {
        (**self).discard(offset, length)
    }

    fn reserve(&mut self, offset: u64, length: usize) -> Result<(), Errno> {
        (**self).reserve(offset, length)
    }

    fn look_at_page(&mut self, offset: u64, check: u32, look: &mut LookAtPage<'_>) -> bool {
        (**self).look_at_page(offset, check, look)
    }
}
