//! EGLImages of dma-bufs (`EGL_KHR_image_base`,
//! `EGL_EXT_image_dma_buf_import(_modifiers)`; Rust GPU slice 5 ruling G9)
//! and their GL siblings (`GL_OES_EGL_image`).
//!
//! Ownership: an image is a reference to a kgpu BO in the driver's own DRM
//! file (`drm::Handles`): `eglCreateImage` imports the dma-buf's PRIME fd
//! there, so the caller may close its fd at once, and the image holds one
//! handle reference until `eglDestroyImage`. A sibling made from it holds
//! its own, so the image may be destroyed while siblings use the BO.
//!
//! Only kgpu BOs make images: one plane at offset 0, LINEAR (or no
//! modifier), of one of the four 32-bit formats a kgpu BO stores (G9). A
//! dma-buf of a CPU-tier BO is `EGL_BAD_MATCH` with one diagnostic (G10:
//! the executor cannot sample guest memory without a re-upload in every
//! submission that lists it). Images of GL textures and renderbuffers are
//! not offered (`EGL_BAD_PARAMETER`).
//!
//! Siblings are not y-flipped (Open decision 8): row 0 of the BO is t = 0,
//! as a dma-buf imported as a texture samples on Linux.

use super::{
    Driver, EGL_BAD_ACCESS, EGL_BAD_MATCH, EGL_BAD_PARAMETER, EGL_FALSE, EGL_HEIGHT, EGL_NONE, EGL_TRUE, EGL_WIDTH, EGLAttrib,
    EGLBoolean, EGLint, NO_HANDLE, Result, thread,
};
use crate::kgpu::Device;

pub const EGL_LINUX_DMA_BUF_EXT: EGLint = 0x3270;
pub const EGL_LINUX_DRM_FOURCC_EXT: EGLint = 0x3271;
pub const EGL_DMA_BUF_PLANE0_FD_EXT: EGLint = 0x3272;
pub const EGL_DMA_BUF_PLANE0_OFFSET_EXT: EGLint = 0x3273;
pub const EGL_DMA_BUF_PLANE0_PITCH_EXT: EGLint = 0x3274;
pub const EGL_DMA_BUF_PLANE1_FD_EXT: EGLint = 0x3275;
pub const EGL_DMA_BUF_PLANE2_FD_EXT: EGLint = 0x3278;
pub const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: EGLint = 0x3443;
pub const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: EGLint = 0x3444;
pub const EGL_IMAGE_PRESERVED_KHR: EGLint = 0x30D2;
/// `DRM_FORMAT_MOD_LINEAR`.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// The formats a kgpu BO stores (G9), as `eglQueryDmaBufFormatsEXT` lists
/// them: `ARGB8888`, `ABGR8888`, `XRGB8888`, `XBGR8888`.
pub const DMABUF_FORMATS: [u32; 4] = [0x3432_5241, 0x3432_4241, 0x3432_5258, 0x3432_4258];

/// One EGLImage: the BO's handle in the driver's file, and its size and
/// format as the dma-buf's attributes give them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    /// The display it was created on.
    pub display: usize,
    pub handle: u32,
    pub width: i32,
    pub height: i32,
    pub fourcc: u32,
    /// RGB8 storage (`XRGB8888`, `XBGR8888`): a sibling is RGB.
    pub rgb_only: bool,
}

impl Driver {
    /// `eglCreateImage` / `eglCreateImageKHR` (EGL 1.5 §3.9,
    /// EGL_EXT_image_dma_buf_import).
    pub fn create_image(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        ctx: usize,
        target: EGLenum,
        buffer: usize,
        attribs: &[EGLAttrib],
    ) -> usize {
        let result = self.create_image_inner(dev, dpy, ctx, target, buffer, attribs);
        thread::report(result, NO_HANDLE)
    }

    fn create_image_inner(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        ctx: usize,
        target: EGLenum,
        buffer: usize,
        attribs: &[EGLAttrib],
    ) -> Result<usize> {
        self.initialized_display(dpy)?;
        if target as EGLint != EGL_LINUX_DMA_BUF_EXT {
            return Err(EGL_BAD_PARAMETER);
        }
        // EXT_image_dma_buf_import: the context must be EGL_NO_CONTEXT and
        // the client buffer NULL.
        if ctx != NO_HANDLE {
            return Err(super::EGL_BAD_CONTEXT);
        }
        if buffer != 0 {
            return Err(EGL_BAD_PARAMETER);
        }
        let (mut width, mut height, mut fourcc, mut fd) = (None, None, None, None);
        let (mut offset, mut pitch, mut lo, mut hi) = (None, None, None, None);
        let mut i = 0;
        while i < attribs.len() && attribs[i] != EGL_NONE as EGLAttrib {
            let value = *attribs.get(i + 1).ok_or(super::EGL_BAD_ATTRIBUTE)?;
            match attribs[i] as EGLint {
                EGL_WIDTH => width = Some(value),
                EGL_HEIGHT => height = Some(value),
                EGL_LINUX_DRM_FOURCC_EXT => fourcc = Some(value as u32),
                EGL_DMA_BUF_PLANE0_FD_EXT => fd = Some(value as i32),
                EGL_DMA_BUF_PLANE0_OFFSET_EXT => offset = Some(value),
                EGL_DMA_BUF_PLANE0_PITCH_EXT => pitch = Some(value),
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT => lo = Some(value as u32),
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT => hi = Some(value as u32),
                EGL_IMAGE_PRESERVED_KHR => {}
                // A second or third plane: kgpu BOs have one.
                n if (EGL_DMA_BUF_PLANE1_FD_EXT..=EGL_DMA_BUF_PLANE2_FD_EXT + 2).contains(&n) => {
                    return Err(EGL_BAD_MATCH);
                }
                _ => return Err(EGL_BAD_PARAMETER),
            }
            i += 2;
        }
        // EXT_image_dma_buf_import: plane 0's fd, offset and pitch are
        // required with the size and format.
        let (Some(width), Some(height), Some(fourcc), Some(fd), Some(offset), Some(pitch)) =
            (width, height, fourcc, fd, offset, pitch)
        else {
            return Err(EGL_BAD_PARAMETER);
        };
        let max = kgpu_stream::limits::MAX_TEXTURE_SIZE as EGLAttrib;
        if !(1..=max).contains(&width) || !(1..=max).contains(&height) {
            return Err(EGL_BAD_PARAMETER);
        }
        let modifier = match (lo, hi) {
            (None, None) => DRM_FORMAT_MOD_LINEAR,
            (lo, hi) => u64::from(lo.unwrap_or(0)) | u64::from(hi.unwrap_or(0)) << 32,
        };
        let rgb_only = match wasm_posix_shared::kgpu::kgpu_bo_rgb_only(fourcc) {
            Some(rgb) if DMABUF_FORMATS.contains(&fourcc) => rgb,
            _ => return Err(EGL_BAD_MATCH),
        };
        // As Mesa checks a plane (`dri2_check_dma_buf_attribs`, then the
        // driver's import): a pitch or offset that cannot describe the
        // buffer is EGL_BAD_ACCESS, the plane must lie inside the dma-buf
        // (its size from `lseek`, Task 7 review M1), and a layout the
        // storage does not have is EGL_BAD_MATCH. A kgpu BO is device
        // storage with no byte layout: the image is the whole BO, rows of
        // exactly `width * 4` bytes from offset 0. Its width and height are
        // checked only through the size: the kernel reports no other
        // geometry of a dma-buf, so a 32x128 claim of a 64x64 BO passes
        // here and samples the BO as its own 64x64 texture.
        if pitch <= 0 || offset < 0 {
            return Err(EGL_BAD_ACCESS);
        }
        let row = width as u64 * 4;
        let size = dev.dmabuf_size(fd).map_err(|_| EGL_BAD_PARAMETER)?;
        let pitch = pitch as u64;
        if pitch < row || (offset as u64).saturating_add(pitch.saturating_mul(height as u64 - 1)).saturating_add(row) > size {
            return Err(EGL_BAD_ACCESS);
        }
        if offset != 0 || modifier != DRM_FORMAT_MOD_LINEAR || pitch != row || pitch * height as u64 != size {
            return Err(EGL_BAD_MATCH);
        }
        let handle = self.drm.import(dev, fd).map_err(|_| EGL_BAD_PARAMETER)?;
        let drm = self.drm.fd().expect("an import opened the file");
        if dev.bo_is_cpu(drm, handle) {
            self.drm.release(dev, handle);
            crate::diag(format_args!(
                "eglCreateImage: a dma-buf of a CPU buffer cannot be a kgpu EGLImage (only GPU buffers are; slice 5 G10)"
            ));
            return Err(EGL_BAD_MATCH);
        }
        if dev.bo_check_format(drm, handle, fourcc).is_err() {
            self.drm.release(dev, handle);
            return Err(EGL_BAD_MATCH);
        }
        let image = Image { display: dpy, handle, width: width as i32, height: height as i32, fourcc, rgb_only };
        let handle = super::next_handle(&mut self.next_sync, super::TAG_SYNC)?;
        self.images.insert(handle, image);
        Ok(handle)
    }

    /// `eglDestroyImage` / `eglDestroyImageKHR`: the image's handle
    /// reference goes; siblings keep theirs.
    pub fn destroy_image(&mut self, dev: &mut impl Device, dpy: usize, image: usize) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.images.get(&image).filter(|i| i.display == dpy).ok_or(EGL_BAD_PARAMETER)?;
            Ok(self.images.remove(&image).expect("checked"))
        });
        match result {
            Ok(image) => {
                self.drm.release(dev, image.handle);
                thread::report(Ok(EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean)
            }
            Err(e) => thread::report(Err(e), EGL_FALSE as EGLBoolean),
        }
    }

    /// The image `image` names, for `GL_OES_EGL_image`.
    pub(crate) fn image(&self, image: usize) -> Option<Image> {
        self.images.get(&image).copied()
    }

    /// `eglTerminate`: every image is destroyed.
    pub(crate) fn terminate_images(&mut self, dev: &mut impl Device, dpy: usize) {
        let handles: alloc::vec::Vec<usize> =
            self.images.iter().filter(|(_, i)| i.display == dpy).map(|(h, _)| *h).collect();
        for handle in handles {
            let image = self.images.remove(&handle).expect("listed");
            self.drm.release(dev, image.handle);
        }
    }

    /// `eglQueryDmaBufFormatsEXT`: the four kgpu formats, answered from the
    /// model with no device call.
    pub fn query_dmabuf_formats(&mut self, dpy: usize, max: EGLint, out: Option<&mut [EGLint]>) -> Result<EGLint> {
        self.initialized_display(dpy)?;
        if max < 0 || (max > 0 && out.is_none()) {
            return Err(EGL_BAD_PARAMETER);
        }
        if let Some(out) = out {
            for (o, f) in out.iter_mut().zip(DMABUF_FORMATS) {
                *o = f as EGLint;
            }
            return Ok((max as usize).min(DMABUF_FORMATS.len()) as EGLint);
        }
        Ok(DMABUF_FORMATS.len() as EGLint)
    }

    /// `eglQueryDmaBufModifiersEXT`: LINEAR, not external-only.
    pub fn query_dmabuf_modifiers(
        &mut self,
        dpy: usize,
        format: EGLint,
        max: EGLint,
        modifiers: Option<&mut [u64]>,
        external: Option<&mut [u32]>,
    ) -> Result<EGLint> {
        self.initialized_display(dpy)?;
        if !DMABUF_FORMATS.contains(&(format as u32)) || max < 0 || (max > 0 && modifiers.is_none()) {
            return Err(EGL_BAD_PARAMETER);
        }
        if max == 0 {
            return Ok(1);
        }
        if let Some(m) = modifiers {
            m[0] = DRM_FORMAT_MOD_LINEAR;
        }
        if let Some(e) = external {
            e[0] = EGL_FALSE as u32;
        }
        Ok(1)
    }
}

use super::EGLenum;
