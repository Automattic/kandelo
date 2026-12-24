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
//! submission that lists it).
//!
//! A GBM display's native pixmap is a `gbm_bo` (`EGL_KHR_image_pixmap`
//! with `EGL_KHR_platform_gbm`, as Mesa takes it): the image is that of
//! the dma-buf libgbm exports for it, with the same rules.
//!
//! Images of GL objects (EGL 1.5 §3.9, `EGL_KHR_gl_texture_2D_image`,
//! `_cubemap_image`, `_renderbuffer_image`; Rust GPU slice 5 Task 12) alias
//! the GPU worker's object: a 2D texture's level, a cube map's face, or a
//! renderbuffer (stream version 19). They are never BO-backed: the driver
//! offers no dma-buf export (`EGL_MESA_image_dma_buf_export` is not
//! listed), so such an image has no fd and cannot leave its process by
//! construction. Within the process, the executor names images per
//! context: `eglCreateImage` queues `ImageCreate` in `ctx`, and a sibling
//! in another context first has a context that holds the image export it
//! (`ImageExport`, flushed at once) and then imports it (`ImageImport`),
//! the handshake that keeps two processes' contexts from aliasing.
//!
//! Every texture pair and renderbuffer format makes an image, red,
//! red-green (`GL_EXT_texture_rg`) and half-float ones included (stream
//! version 23), except a `GL_RGB16F_EXT` renderbuffer, which WebGL 2
//! cannot render to (`EGL_BAD_MATCH` and one diagnostic). An OpenGL ES
//! 3.0 sized image makes one as the GLES 2.0 pair WebGL 2 stores alike;
//! a texture holding a sized image with no such pair makes none
//! (`EGL_BAD_MATCH` and one diagnostic).
//!
//! What WebGL 2 cannot alias is refused with `GL_INVALID_OPERATION` (as
//! OES_EGL_image allows) and one diagnostic: a texture sibling of a cube
//! face or of a level above 0 (WebGL 2 has no texture views), of a depth
//! or stencil renderbuffer, and a renderbuffer sibling of an image that is
//! not color-renderable (luminance or alpha, or a half-float RGB,
//! luminance or alpha one). A color renderbuffer's storage moves into a texture at
//! creation, so texture siblings can share it. An image whose every
//! holding context has been destroyed or lost has no storage left, and a
//! sibling made from it is refused the same way (Known gaps).
//!
//! Error codes follow the EGL 1.5 §3.9.1 text: a resource that is already
//! an EGLImage sibling, an image's source included until it is
//! re-specified or deleted (even after `eglDestroyImage`), is
//! `EGL_BAD_ACCESS`; a texture of the wrong type `EGL_BAD_PARAMETER`; a
//! level that is not a valid mipmap level `EGL_BAD_MATCH`.
//!
//! Siblings are not y-flipped (Open decision 8): row 0 of the BO is t = 0,
//! as a dma-buf imported as a texture samples on Linux.

use super::{
    Driver, EGL_BAD_ACCESS, EGL_BAD_MATCH, EGL_BAD_PARAMETER, EGL_FALSE, EGL_HEIGHT, EGL_NONE, EGL_TRUE, EGL_WIDTH, EGLAttrib,
    EGLBoolean, EGLint, NO_HANDLE, Result, thread,
};
use crate::kgpu::Device;

pub const EGL_NATIVE_PIXMAP_KHR: EGLint = 0x30B0;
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

pub const EGL_GL_TEXTURE_2D: EGLint = 0x30B1;
pub const EGL_GL_TEXTURE_CUBE_MAP_POSITIVE_X: EGLint = 0x30B3;
pub const EGL_GL_TEXTURE_CUBE_MAP_NEGATIVE_Z: EGLint = 0x30B8;
pub const EGL_GL_RENDERBUFFER: EGLint = 0x30B9;
pub const EGL_GL_TEXTURE_LEVEL: EGLint = 0x30BC;
pub const EGL_GL_TEXTURE_ZOFFSET: EGLint = 0x30BD;

/// An EGLImage of a GL object (Task 12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlImage {
    /// The display it was created on.
    pub display: usize,
    /// Its storage's size and format, as stream version 19 describes it.
    pub desc: kgpu_stream::ImageDesc,
    /// A texture sibling can share it: a 2D texture's level 0, or a color
    /// renderbuffer (moved into a texture).
    pub texture_ok: bool,
    /// Its source: the context, whether a renderbuffer, and the GL name.
    pub source: (usize, bool, u32),
    /// Each context whose executor image table holds it, with its name
    /// there.
    pub holders: BTreeMap<usize, u32>,
}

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

/// The one plane of a dma-buf, as the program or libgbm describes it.
struct Plane {
    width: EGLAttrib,
    height: EGLAttrib,
    fourcc: u32,
    offset: EGLAttrib,
    pitch: EGLAttrib,
    modifier: u64,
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
        if matches!(target as EGLint, EGL_GL_TEXTURE_2D | EGL_GL_RENDERBUFFER)
            || (EGL_GL_TEXTURE_CUBE_MAP_POSITIVE_X..=EGL_GL_TEXTURE_CUBE_MAP_NEGATIVE_Z).contains(&(target as EGLint))
        {
            return self.create_gl_image(dev, dpy, ctx, target as EGLint, buffer, attribs);
        }
        if target as EGLint == EGL_NATIVE_PIXMAP_KHR {
            return self.create_pixmap_image(dev, dpy, ctx, buffer, attribs);
        }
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
        let modifier = match (lo, hi) {
            (None, None) => DRM_FORMAT_MOD_LINEAR,
            (lo, hi) => u64::from(lo.unwrap_or(0)) | u64::from(hi.unwrap_or(0)) << 32,
        };
        self.import_dmabuf(dev, dpy, fd, Plane { width, height, fourcc, offset, pitch, modifier })
    }

    /// `eglCreateImage(EGL_NATIVE_PIXMAP_KHR)` of a `gbm_bo`
    /// (`EGL_KHR_image_pixmap`): only a GBM display has native pixmaps.
    fn create_pixmap_image(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        ctx: usize,
        buffer: usize,
        attribs: &[EGLAttrib],
    ) -> Result<usize> {
        if ctx != NO_HANDLE {
            return Err(super::EGL_BAD_CONTEXT);
        }
        let gbm = dpy
            .checked_sub(super::GBM_DISPLAY_BASE)
            .and_then(|i| self.native_displays.get(i))
            .is_some_and(|d| d.kind == super::NativeKind::Gbm);
        if !gbm || buffer == 0 {
            return Err(EGL_BAD_PARAMETER);
        }
        let mut pairs = attribs.split(|&a| a == EGL_NONE as EGLAttrib).next().unwrap_or(&[]).chunks(2);
        if pairs.any(|pair| pair[0] as EGLint != EGL_IMAGE_PRESERVED_KHR) {
            return Err(EGL_BAD_PARAMETER);
        }
        let bo = dev.gbm_bo_export(buffer).map_err(|_| EGL_BAD_PARAMETER)?;
        let plane = Plane {
            width: bo.width as EGLAttrib,
            height: bo.height as EGLAttrib,
            fourcc: bo.format,
            offset: bo.offset as EGLAttrib,
            pitch: bo.stride as EGLAttrib,
            modifier: bo.modifier,
        };
        let image = self.import_dmabuf(dev, dpy, bo.fd, plane);
        dev.fd_close(bo.fd);
        image
    }

    /// The image of dma-buf `fd`, whose one plane is `plane`. The caller
    /// keeps `fd`.
    fn import_dmabuf(&mut self, dev: &mut impl Device, dpy: usize, fd: i32, plane: Plane) -> Result<usize> {
        let Plane { width, height, fourcc, offset, pitch, modifier } = plane;
        let max = kgpu_stream::limits::MAX_TEXTURE_SIZE as EGLAttrib;
        if !(1..=max).contains(&width) || !(1..=max).contains(&height) {
            return Err(EGL_BAD_PARAMETER);
        }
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

    /// `eglCreateImage` of a GL texture's image or a renderbuffer (EGL 1.5
    /// §3.9, Task 12): checked against `ctx`'s model, then queued there as
    /// `ImageCreate`.
    fn create_gl_image(
        &mut self,
        dev: &mut impl Device,
        dpy: usize,
        ctx: usize,
        target: EGLint,
        buffer: usize,
        attribs: &[EGLAttrib],
    ) -> Result<usize> {
        let renderbuffer = target == EGL_GL_RENDERBUFFER;
        let mut level: EGLAttrib = 0;
        let mut i = 0;
        while i < attribs.len() && attribs[i] != EGL_NONE as EGLAttrib {
            let value = *attribs.get(i + 1).ok_or(super::EGL_BAD_ATTRIBUTE)?;
            match attribs[i] as EGLint {
                // Table 3.11: valid for the texture targets only.
                EGL_GL_TEXTURE_LEVEL if renderbuffer => return Err(EGL_BAD_MATCH),
                EGL_GL_TEXTURE_LEVEL => level = value,
                // Valid for EGL_GL_TEXTURE_3D only, which is not offered.
                EGL_GL_TEXTURE_ZOFFSET => return Err(EGL_BAD_MATCH),
                // The pixels are always kept.
                EGL_IMAGE_PRESERVED_KHR => {}
                _ => return Err(EGL_BAD_PARAMETER),
            }
            i += 2;
        }
        // ctx must be a context of dpy; EGL_NO_CONTEXT is not one.
        if ctx == NO_HANDLE {
            return Err(super::EGL_BAD_CONTEXT);
        }
        self.live_context(dpy, ctx)?;
        let name = GLuint::try_from(buffer).map_err(|_| EGL_BAD_PARAMETER)?;
        if name == 0 {
            return Err(EGL_BAD_PARAMETER);
        }
        let handle_counter = self.next_sync;
        let c = self.contexts.get_mut(&ctx).expect("live");
        // A lost context's executor holds nothing to make the image of.
        if c.lost || c.image_names.full() {
            return Err(super::EGL_BAD_ALLOC);
        }
        let (desc, texture_ok, kind, object, face, level) = if renderbuffer {
            let rb = c.gl.renderbuffer_mut(name).ok_or(EGL_BAD_PARAMETER)?;
            // EGL_KHR_gl_renderbuffer_image: nor of a multisampled one.
            if rb.sizes() == [0; 6] || rb.width <= 0 || rb.height <= 0 || rb.samples > 0 {
                return Err(EGL_BAD_PARAMETER);
            }
            if rb.is_sibling() || rb.source_of.is_some() {
                return Err(EGL_BAD_ACCESS);
            }
            // A BGRA renderbuffer is RGBA8 storage in the executor.
            let format = match rb.format {
                crate::gles::GL_BGRA_EXT | crate::gles::GL_BGRA8_EXT => crate::gles::GL_RGBA8_OES,
                f => f,
            };
            let desc = kgpu_stream::ImageDesc { width: rb.width, height: rb.height, format, type_: 0 };
            let exec = rb.exec().ok_or(EGL_BAD_PARAMETER)?;
            (desc, kgpu_stream::img::texture_pair(&desc).is_some(), kgpu_stream::img::RENDERBUFFER, exec, 0, 0)
        } else {
            let (object_target, face) = if target == EGL_GL_TEXTURE_2D {
                (GL_TEXTURE_2D, 0)
            } else {
                (GL_TEXTURE_CUBE_MAP, (target - EGL_GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize)
            };
            let texture = c.gl.texture_mut(name).filter(|t| t.target == object_target).ok_or(EGL_BAD_PARAMETER)?;
            let l = gl_image_level(texture, face, level)?;
            // Each (face, level) image is its own resource (EGL 1.5
            // §3.9.1): another face or level may make an image of its own.
            if texture.is_sibling() || texture.is_source(face, level as usize) {
                return Err(EGL_BAD_ACCESS);
            }
            let exec = texture.exec().ok_or(EGL_BAD_PARAMETER)?;
            // The executor names an image, and keeps a copy of each of its
            // source's images when the source is orphaned, by a GLES 2.0
            // pair; an OpenGL ES 3.0 sized image without one, or a
            // compressed image, which the executor holds decoded, cannot
            // be shared that way, and EGL_KHR_gl_image lets an
            // implementation refuse a resource it cannot share
            // (EGL_BAD_MATCH).
            if !texture.keeps_every_image() {
                crate::diag(format_args!(
                    "eglCreateImage: a texture with a compressed image or an OpenGL ES 3.0 sized image of a \
                     format without a GLES 2.0 pair is no EGLImage source"
                ));
                return Err(EGL_BAD_MATCH);
            }
            // The image's siblings would share the source's WebGL texture
            // object and with it its base and maximum levels, which each
            // GL object has its own of (ES 3.0.6 §3.8.7); a sampler object
            // has none to set apart (WebGL 2.0 §3.7.15).
            if texture.has_level_range() {
                crate::diag(format_args!(
                    "eglCreateImage: a texture with GL_TEXTURE_BASE_LEVEL or GL_TEXTURE_MAX_LEVEL set is no \
                     EGLImage source"
                ));
                return Err(EGL_BAD_MATCH);
            }
            let (format, type_) = l.es2_pair().expect("every image keeps");
            // A BGRA image is RGBA8 storage in the executor, and the image is
            // of that storage (`gles::format::desc_format`).
            let format = crate::gles::format::desc_format(format);
            let desc = kgpu_stream::ImageDesc { width: l.width, height: l.height, format, type_ };
            let face_target =
                if face == 0 && object_target == GL_TEXTURE_2D { GL_TEXTURE_2D } else { GL_TEXTURE_CUBE_MAP_POSITIVE_X + face as u32 };
            let texture_ok = object_target == GL_TEXTURE_2D && level == 0;
            (desc, texture_ok, kgpu_stream::img::TEXTURE, exec, face_target, level as i32)
        };
        // Red, red-green and half-float images alias the GPU worker's
        // object as every other image does (stream version 23). Only a
        // GL_RGB16F_EXT renderbuffer is refused (Known gaps): WebGL 2
        // cannot render to RGB16F, so the executor stores it as RGBA16F
        // and nothing is ever drawn into it, and EGL_KHR_gl_image lets an
        // implementation refuse a resource it cannot share
        // (EGL_BAD_MATCH).
        if renderbuffer && desc.format == crate::gles::GL_RGB16F_EXT {
            crate::diag(format_args!(
                "eglCreateImage: a GL_RGB16F_EXT renderbuffer is no EGLImage (WebGL 2 cannot render to RGB16F)"
            ));
            return Err(EGL_BAD_MATCH);
        }
        let mut counter = handle_counter;
        let handle = super::next_handle(&mut counter, super::TAG_SYNC)?;
        self.next_sync = counter;
        let c = self.contexts.get_mut(&ctx).expect("live");
        if renderbuffer {
            c.gl.renderbuffer_mut(name).expect("checked").source_of = Some(handle);
        } else {
            let face_index = if target == EGL_GL_TEXTURE_2D { 0 } else { (target - EGL_GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize };
            c.gl.texture_mut(name).expect("checked").mark_source(face_index, level as usize, handle);
        }
        let image = c.image_names.take();
        let create = kgpu_stream::ImageCreate { image, kind, object, face, level, desc };
        c.push(dev, "eglCreateImage", Command::ImageCreate(create));
        self.gl_images.insert(handle, GlImage {
            display: dpy,
            desc,
            texture_ok,
            source: (ctx, renderbuffer, name),
            holders: BTreeMap::from([(ctx, image)]),
        });
        Ok(handle)
    }

    /// `eglDestroyImage` / `eglDestroyImageKHR`: the image's handle
    /// reference goes; siblings keep theirs.
    pub fn destroy_image(&mut self, dev: &mut impl Device, dpy: usize, image: usize) -> EGLBoolean {
        if self.gl_images.get(&image).is_some_and(|i| i.display == dpy) && self.initialized_display(dpy).is_ok() {
            let gl = self.gl_images.remove(&image).expect("checked");
            self.release_gl_image(dev, gl);
            return thread::report(Ok(EGL_TRUE as EGLBoolean), EGL_FALSE as EGLBoolean);
        }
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

    /// A destroyed GL-object image leaves every holder's table; siblings
    /// keep the storage (EGL 1.5 §3.9.1). Its source stays marked: under
    /// KHR_image_base the source is an EGLImage sibling for as long as any
    /// sibling shares its storage, which the driver cannot see across
    /// contexts, so the mark goes only when the source is re-specified
    /// (orphaned) or deleted. Until then a new image of it is
    /// `EGL_BAD_ACCESS`, and re-specifying it orphans it (Task 12 review
    /// I1).
    fn release_gl_image(&mut self, dev: &mut impl Device, image: GlImage) {
        for (&context, &name) in &image.holders {
            if let Some(c) = self.contexts.get_mut(&context) {
                c.push(dev, "eglDestroyImage", Command::ImageRelease { image: name });
                c.image_names.release();
            }
        }
    }

    /// The GL-object image `image` names, for `GL_OES_EGL_image`.
    pub(crate) fn gl_image(&self, image: usize) -> Option<GlImage> {
        self.gl_images.get(&image).cloned()
    }

    /// The name of GL-object image `image` in context `r`'s executor table,
    /// exporting it from a context that holds it and importing it into `r`
    /// first if `r` does not (the handshake, module docs). `None` after
    /// setting `r`'s GL error: no live context holds it any more
    /// (`GL_INVALID_OPERATION`, Known gaps), or `r`'s table is full
    /// (`GL_OUT_OF_MEMORY`).
    pub(crate) fn gl_image_in(
        &mut self,
        dev: &mut impl Device,
        image: usize,
        r: super::ContextRef,
        call: &'static str,
    ) -> Option<u32> {
        let found = self.gl_images.get(&image)?.clone();
        if let Some(&name) = found.holders.get(&r.handle) {
            return Some(name);
        }
        let contexts = &self.contexts;
        let from = found
            .holders
            .iter()
            .find(|(c, _)| contexts.get(c).is_some_and(|c| !c.lost))
            .map(|(&c, &name)| (c, name));
        let Some((from, source)) = from else {
            crate::diag(format_args!(
                "{call}: the EGLImage's storage went with the last context that held it (Task 12 Known gaps)"
            ));
            if let Some(c) = self.contexts.get_mut(&r.handle) {
                c.gl.set_error(crate::gles::GL_INVALID_OPERATION);
            }
            return None;
        };
        let d = self.contexts.get_mut(&r.handle)?;
        if d.image_names.full() {
            d.gl.set_error(crate::gles::GL_OUT_OF_MEMORY);
            return None;
        }
        let to = d.kgpu;
        let c = self.contexts.get_mut(&from).expect("found");
        c.push(dev, call, Command::ImageExport { image: source, to });
        // The export reaches the ring before the import: a submit failing
        // here loses that context, and the import then finds no offer and
        // makes a dead image of zeros, faulting nothing in `r`. A
        // throttle this flush arms stays on the exporter for its own
        // thread's next call (slice review M1, `take_throttles`).
        let _ = c.flush(dev, call);
        let from_kgpu = c.kgpu;
        let d = self.contexts.get_mut(&r.handle).expect("checked");
        let name = d.image_names.take();
        d.push(dev, call, Command::ImageImport { image: name, from: from_kgpu, source, desc: found.desc });
        self.gl_images.get_mut(&image).expect("found").holders.insert(r.handle, name);
        Some(name)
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
        let handles: alloc::vec::Vec<usize> =
            self.gl_images.iter().filter(|(_, i)| i.display == dpy).map(|(h, _)| *h).collect();
        for handle in handles {
            let image = self.gl_images.remove(&handle).expect("listed");
            self.release_gl_image(dev, image);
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
use crate::gles::{GL_TEXTURE_2D, GL_TEXTURE_CUBE_MAP, GL_TEXTURE_CUBE_MAP_POSITIVE_X, GLuint, texture::Level, texture::Texture};
use alloc::collections::BTreeMap;
use kgpu_stream::Command;

/// Image (`face`, `level`) of `texture` as an EGLImage source (EGL 1.5
/// §3.9.1): `EGL_BAD_PARAMETER` where the texture is not complete as the
/// level requires, `EGL_BAD_MATCH` for a level that is not one of its
/// mipmap levels.
fn gl_image_level(texture: &Texture, face: usize, level: EGLAttrib) -> Result<Level> {
    let cube = texture.target == GL_TEXTURE_CUBE_MAP;
    let max = if cube { kgpu_stream::tex::MAX_LEVEL_CUBE } else { kgpu_stream::tex::MAX_LEVEL_2D };
    if !(0..=max as EGLAttrib).contains(&level) {
        return Err(EGL_BAD_MATCH);
    }
    let level = level as usize;
    let faces = if cube { 6 } else { 1 };
    let complete = if cube { texture.mipmap_cube_complete() } else { texture.mipmap_complete(0) };
    if !complete {
        if level != 0 {
            return Err(EGL_BAD_PARAMETER);
        }
        let others = (0..faces).any(|f| (1..super::super::gles::texture::LEVELS).any(|l| texture.level(f, l).is_some()));
        let missing = (0..faces).any(|f| texture.level(f, 0).is_none());
        if others || missing {
            return Err(EGL_BAD_PARAMETER);
        }
    }
    let image = texture.level(face, level).ok_or(EGL_BAD_MATCH)?;
    if image.width <= 0 || image.height <= 0 {
        return Err(EGL_BAD_PARAMETER);
    }
    Ok(image)
}
