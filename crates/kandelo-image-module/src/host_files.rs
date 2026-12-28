//! Files that the host holds, for images that are too large to keep here.
use alloc::boxed::Box;
use runtime_core::positioned_storage::PositionedStorage;
use wasm_posix_shared::Errno;

unsafe extern "C" {
    fn host_image_target_size(target: u32) -> i64;
    fn host_image_target_write(target: u32, offset: i64, pointer: *const u8, length: u32) -> i32;
    fn host_image_target_read(target: u32, offset: i64, pointer: *mut u8, length: u32) -> i32;
    fn host_image_target_flush(target: u32) -> i32;
}

/// The most the host moves in one call.
const TRANSFER_BYTES: usize = 64 * 1024;

/// A file that the host attached, by its number.
pub(super) struct HostFile(pub u32);

fn count(result: i64) -> Result<u64, Errno> {
    u64::try_from(result)
        .map_err(|_| u32::try_from(result.unsigned_abs()).ok().and_then(Errno::from_u32).unwrap_or(Errno::EIO))
}

fn status(result: i32) -> Result<(), Errno> {
    match count(result.into())? {
        0 => Ok(()),
        _ => Err(Errno::EIO),
    }
}

fn position(offset: u64) -> Result<i64, Errno> {
    i64::try_from(offset).map_err(|_| Errno::EOVERFLOW)
}

/// Move `length` bytes in parts, each of which may be cut short.
fn transfer(
    offset: u64,
    length: usize,
    mut part: impl FnMut(i64, usize, usize) -> i32,
) -> Result<(), Errno> {
    let mut done = 0;
    while done < length {
        let wanted = (length - done).min(TRANSFER_BYTES);
        let moved = count(part(position(offset + done as u64)?, done, wanted).into())? as usize;
        if moved == 0 || moved > wanted {
            return Err(Errno::EIO);
        }
        done += moved;
    }
    Ok(())
}

impl PositionedStorage for HostFile {
    fn len(&mut self) -> Result<u64, Errno> {
        count(unsafe { host_image_target_size(self.0) })
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        transfer(offset, bytes.len(), |at, done, wanted| unsafe {
            host_image_target_read(self.0, at, bytes[done..].as_mut_ptr(), wanted as u32)
        })
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        transfer(offset, bytes.len(), |at, done, wanted| unsafe {
            host_image_target_write(self.0, at, bytes[done..].as_ptr(), wanted as u32)
        })
    }

    fn flush(&mut self) -> Result<(), Errno> {
        status(unsafe { host_image_target_flush(self.0) })
    }

    /// A new volume only grows.
    fn truncate(&mut self, _: u64) -> Result<(), Errno> {
        Err(Errno::ENOSYS)
    }
}

/// The image that [`super::sm_load_image_positioned`] loads. It is only read.
pub(super) struct HostImage(pub u64);

impl PositionedStorage for HostImage {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let mut done = 0;
        while done < bytes.len() {
            match super::read_host_image(offset + done as u64, &mut bytes[done..])? {
                0 => return Err(Errno::EIO),
                count => done += count,
            }
        }
        Ok(())
    }

    fn write_all_at(&mut self, _: u64, _: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, _: u64) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
}

struct WorkFile(core::cell::Cell<Option<u32>>);

// SAFETY: one builder drives this module on one thread, as for the allocator.
unsafe impl Sync for WorkFile {}

static WORK: WorkFile = WorkFile(core::cell::Cell::new(None));

/// Build the next image in this file of the host's, which is empty, and not in
/// memory: the next [`super::sm_reset`] or load takes it.
#[unsafe(no_mangle)]
pub extern "C" fn sm_set_work_file(file: u32) {
    WORK.0.set(Some(file));
}

pub(super) fn take_work_file() -> Option<Box<dyn PositionedStorage + Send>> {
    WORK.0.take().map(|file| Box::new(HostFile(file)) as _)
}

/// Write the tree as an image to an empty file of the host's. Returns its
/// length.
#[unsafe(no_mangle)]
pub extern "C" fn sm_export_image_to(file: u32) -> i64 {
    let export = || {
        super::seal_export_archives()?;
        runtime_core::rootfs::export_volume(HostFile(file), None, super::no_source)?;
        position(HostFile(file).len()?)
    };
    export().unwrap_or_else(|error| i64::from(super::err(error)))
}
