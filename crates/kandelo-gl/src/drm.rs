//! The driver's own DRM file and its GEM handles (Rust GPU slice 5 ruling
//! G9, review I4).
//!
//! Ownership: the driver opens `/dev/dri/renderD128` once per process, at
//! first need, on every platform, and imports every dma-buf it is handed
//! there (`EGL_LINUX_DMA_BUF_EXT` images). A GEM handle names a BO within
//! one open file, and Linux gives one BO one handle per file however often
//! it is imported, so the table counts references per handle: an EGLImage
//! holds one, and so does each sibling made from it, until the sibling is
//! destroyed or orphaned. `GEM_CLOSE` happens only when the last reference
//! drops, so `eglDestroyImage` right after `glEGLImageTargetTexture2DOES`
//! keeps the storage the texture uses, and a PRIME reimport of a dma-buf
//! the file holds shares its handle.
//!
//! Window frames from libgbm or libwayland-egl (slice 5 Tasks 9 and 10)
//! belong to that library's file and never enter this table.

use crate::kgpu::Device;
use alloc::collections::BTreeMap;

/// The driver's DRM file and its handles' reference counts.
#[derive(Debug, Default)]
pub struct Handles {
    fd: Option<i32>,
    refs: BTreeMap<u32, u32>,
}

impl Handles {
    pub const fn new() -> Self {
        Handles { fd: None, refs: BTreeMap::new() }
    }

    /// The driver's DRM file, opened at its first need.
    pub fn driver_fd(&mut self, dev: &mut impl Device) -> Result<i32, i32> {
        if let Some(fd) = self.fd {
            return Ok(fd);
        }
        let fd = dev.drm_open()?;
        self.fd = Some(fd);
        Ok(fd)
    }

    /// The driver's file, if it has opened one.
    pub fn fd(&self) -> Option<i32> {
        self.fd
    }

    /// `PRIME_FD_TO_HANDLE` of `prime_fd` on the driver's own file, holding
    /// one reference: a handle already in the table (a PRIME reimport)
    /// gains one instead of a second entry. The caller may close
    /// `prime_fd` at once.
    pub fn import(&mut self, dev: &mut impl Device, prime_fd: i32) -> Result<u32, i32> {
        let fd = self.driver_fd(dev)?;
        let handle = dev.prime_to_handle(fd, prime_fd)?;
        *self.refs.entry(handle).or_insert(0) += 1;
        Ok(handle)
    }

    /// One more reference to `handle`, which the table holds.
    pub fn retain(&mut self, handle: u32) {
        if let Some(refs) = self.refs.get_mut(&handle) {
            *refs += 1;
        }
    }

    /// Drop one reference; `GEM_CLOSE` when the last one goes.
    pub fn release(&mut self, dev: &mut impl Device, handle: u32) {
        let Some(refs) = self.refs.get_mut(&handle) else { return };
        *refs -= 1;
        if *refs == 0 {
            self.refs.remove(&handle);
            if let Some(fd) = self.fd {
                dev.gem_close(fd, handle);
            }
        }
    }

    /// The references `handle` holds, for tests.
    #[cfg(test)]
    pub fn refs(&self, handle: u32) -> u32 {
        self.refs.get(&handle).copied().unwrap_or(0)
    }
}
