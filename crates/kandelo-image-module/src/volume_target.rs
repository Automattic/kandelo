//! Write a volume to a file that the host holds, for the builders of volumes
//! that are too large to keep here.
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

struct VolumeTarget(u32);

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

impl PositionedStorage for VolumeTarget {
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

/// Build and verify a standalone KIFS v3 image in an empty target.
///
/// # Safety
/// `identity` addresses 32 readable bytes in the image module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sm_stage_kifs_v3(
    target: u32,
    capacity_blocks: u64,
    identity: *const [u8; 32],
) -> i64 {
    let stage = || {
        let identity = unsafe { identity.as_ref() }.copied().ok_or(Errno::EINVAL)?;
        super::seal_export_archives()?;
        let volume = runtime_core::rootfs::stage_kifs_v3(
            VolumeTarget(target),
            capacity_blocks,
            identity,
            super::image_source,
        )?;
        position(volume.into_volume().into_storage().len()?)
    };
    stage().unwrap_or_else(|error| i64::from(super::err(error)))
}
