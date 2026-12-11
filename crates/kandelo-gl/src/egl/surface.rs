//! Surfaces (EGL 1.5 §3.5.2, §3.5.5, §3.5.6): pbuffers here, and GBM
//! windows (`window`).
//!
//! Ownership: a pbuffer is EGL state until a context first draws into it.
//! Its executor storage is created lazily, the first time it is made
//! current: `SurfaceCreate` is queued into that context's stream under the
//! surface's driver-chosen name, and the storage then belongs to that kgpu
//! context (no sharing yet, plan scope S5). Destroying the surface queues
//! `SurfaceDestroy` into that context once the surface is no longer
//! current; destroying the context releases the storage with it.

use super::config::{self, MAX_PBUFFER_DIM};
use super::*;
use crate::kgpu::Device;

/// Where a surface's executor storage is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Not made current yet.
    None,
    /// In this context (an `EGLContext` handle).
    In(usize),
    /// Its context was destroyed, and the contents with it. The skeleton
    /// cannot move a surface to another context, so it can never be made
    /// current again.
    Lost,
}

pub struct Surface {
    pub(crate) handle: usize,
    /// The display it was created on.
    pub(crate) display: usize,
    /// Its config's key (`config::by_key`).
    pub(crate) config_id: EGLint,
    pub(crate) width: EGLint,
    pub(crate) height: EGLint,
    largest_pbuffer: EGLint,
    mipmap_texture: EGLint,
    gl_colorspace: EGLint,
    /// `eglSurfaceAttrib` state (§3.5.6).
    mipmap_level: EGLint,
    multisample_resolve: EGLint,
    swap_behavior: EGLint,
    pub(crate) swap_interval: EGLint,
    /// The thread it is current to, by `thread::id`.
    pub(crate) thread: Option<u32>,
    pub(crate) storage: Storage,
    /// Marked by `eglDestroySurface` or `eglTerminate`; its handle is
    /// invalid, and it goes away once no thread has it current.
    pub(crate) deleted: bool,
    /// A window surface (`window`): its storage never lives in one
    /// context.
    pub(crate) is_window: bool,
    /// A window's lease and frame state, while no context holds it
    /// (`window::Window`).
    pub(crate) window: Option<super::window::Window>,
}

impl Surface {
    /// A surface of `config` on display `display`, not yet made current.
    /// Its swap behavior defaults to preserved when the config allows
    /// that (a pbuffer swap changes nothing), else destroyed (G11).
    pub(crate) fn new(handle: usize, display: usize, config: &config::Config, width: EGLint, height: EGLint) -> Self {
        let preserved = config.get(EGL_SURFACE_TYPE).unwrap_or(0) & EGL_SWAP_BEHAVIOR_PRESERVED_BIT != 0;
        Surface {
            handle,
            display,
            config_id: config.key(),
            width,
            height,
            largest_pbuffer: EGL_FALSE,
            mipmap_texture: EGL_FALSE,
            gl_colorspace: EGL_GL_COLORSPACE_LINEAR,
            mipmap_level: 0,
            multisample_resolve: EGL_MULTISAMPLE_RESOLVE_DEFAULT,
            swap_behavior: if preserved { EGL_BUFFER_PRESERVED } else { EGL_BUFFER_DESTROYED },
            swap_interval: 1,
            thread: None,
            storage: Storage::None,
            deleted: false,
            is_window: false,
            window: None,
        }
    }

    /// The surface's name in its context's executor table: nonzero, and
    /// never reused within the process.
    pub fn name(&self) -> u32 {
        (self.handle >> 2) as u32
    }

    pub fn width(&self) -> EGLint {
        self.width
    }

    pub fn height(&self) -> EGLint {
        self.height
    }

    /// The executor storage size. EGL allows a 0-pixel pbuffer (the default
    /// size); the executor's surfaces are at least 1x1, and the extra
    /// storage is outside the surface, where reads are undefined.
    pub(crate) fn storage_size(&self) -> (u32, u32) {
        (self.width.max(1) as u32, self.height.max(1) as u32)
    }

    /// Its config's depth and stencil bits, which its storage has.
    pub(crate) fn depth_stencil(&self) -> (u8, u8) {
        config::by_key(self.config_id).expect("a surface's config exists").depth_stencil()
    }

    /// Its config's color storage (`SurfaceCreate`'s format).
    pub(crate) fn surface_format(&self) -> u8 {
        config::by_key(self.config_id).expect("a surface's config exists").surface_format()
    }

    /// Its config's alpha bits (0 for an RGB8 config).
    pub(crate) fn alpha_bits(&self) -> i32 {
        config::by_key(self.config_id).expect("a surface's config exists").color_bits()[3]
    }

    /// Its config's samples per pixel (0 single-sampled).
    pub(crate) fn samples(&self) -> u8 {
        config::by_key(self.config_id).expect("a surface's config exists").samples()
    }

    /// What the GL state of a context it is current with knows of it.
    pub(crate) fn info(&self) -> crate::gles::state::SurfaceInfo {
        let (depth, stencil) = self.depth_stencil();
        crate::gles::state::SurfaceInfo {
            width: self.width,
            height: self.height,
            alpha_bits: self.alpha_bits(),
            depth_bits: i32::from(depth),
            stencil_bits: i32::from(stencil),
            samples: i32::from(self.samples()),
        }
    }

    /// The value of `attribute`, or `None` for a pbuffer-only attribute of
    /// a window, whose `value` §3.5.6 leaves unmodified: "Querying
    /// EGL_TEXTURE_FORMAT, EGL_TEXTURE_TARGET, EGL_MIPMAP_TEXTURE, or
    /// EGL_MIPMAP_LEVEL for a non-pbuffer surface is not an error, but
    /// value is not modified", and likewise `EGL_LARGEST_PBUFFER`.
    fn query(&self, attribute: EGLint) -> Result<Option<EGLint>> {
        let pbuffer_only = matches!(
            attribute,
            EGL_LARGEST_PBUFFER | EGL_TEXTURE_FORMAT | EGL_TEXTURE_TARGET | EGL_MIPMAP_TEXTURE | EGL_MIPMAP_LEVEL
        );
        if self.is_window && pbuffer_only {
            return Ok(None);
        }
        Ok(Some(match attribute {
            EGL_CONFIG_ID => config::by_key(self.config_id).expect("a surface's config exists").id(),
            EGL_WIDTH => self.width,
            EGL_HEIGHT => self.height,
            EGL_LARGEST_PBUFFER => self.largest_pbuffer,
            // The config cannot bind to textures (EGL_BIND_TO_TEXTURE_* are
            // false), so creation accepted only EGL_NO_TEXTURE.
            EGL_TEXTURE_FORMAT | EGL_TEXTURE_TARGET => EGL_NO_TEXTURE,
            EGL_MIPMAP_TEXTURE => self.mipmap_texture,
            EGL_MIPMAP_LEVEL => self.mipmap_level,
            EGL_GL_COLORSPACE => self.gl_colorspace,
            // Creation refused the values the config does not support.
            EGL_VG_COLORSPACE => EGL_VG_COLORSPACE_sRGB,
            EGL_VG_ALPHA_FORMAT => EGL_VG_ALPHA_FORMAT_NONPRE,
            // §3.5.6: a pbuffer always renders to its back buffer, and a
            // window does too (its frames are back buffers, G9).
            EGL_RENDER_BUFFER => EGL_BACK_BUFFER,
            EGL_MULTISAMPLE_RESOLVE => self.multisample_resolve,
            EGL_SWAP_BEHAVIOR => self.swap_behavior,
            // §3.5.6: unknown for an offscreen surface.
            EGL_HORIZONTAL_RESOLUTION | EGL_VERTICAL_RESOLUTION | EGL_PIXEL_ASPECT_RATIO => EGL_UNKNOWN,
            _ => return Err(EGL_BAD_ATTRIBUTE),
        }))
    }
}

/// The attributes `eglCreatePbufferSurface` accepts, with §3.5.2 defaults.
struct PbufferRequest {
    width: EGLint,
    height: EGLint,
    largest: EGLint,
    texture_format: EGLint,
    texture_target: EGLint,
    mipmap_texture: EGLint,
    gl_colorspace: EGLint,
    vg_colorspace: EGLint,
    vg_alpha_format: EGLint,
}

fn one_of(value: EGLint, allowed: &[EGLint]) -> Result<EGLint> {
    if allowed.contains(&value) { Ok(value) } else { Err(EGL_BAD_ATTRIBUTE) }
}

impl PbufferRequest {
    fn parse(list: &[EGLint]) -> Result<Self> {
        let mut r = Self {
            width: 0,
            height: 0,
            largest: EGL_FALSE,
            texture_format: EGL_NO_TEXTURE,
            texture_target: EGL_NO_TEXTURE,
            mipmap_texture: EGL_FALSE,
            gl_colorspace: EGL_GL_COLORSPACE_LINEAR,
            vg_colorspace: EGL_VG_COLORSPACE_sRGB,
            vg_alpha_format: EGL_VG_ALPHA_FORMAT_NONPRE,
        };
        let boolean = [EGL_TRUE, EGL_FALSE];
        for pair in attrib_pairs(list) {
            let (attribute, value) = pair?;
            match attribute {
                EGL_WIDTH => r.width = value,
                EGL_HEIGHT => r.height = value,
                EGL_LARGEST_PBUFFER => r.largest = one_of(value, &boolean)?,
                EGL_TEXTURE_FORMAT => {
                    r.texture_format = one_of(value, &[EGL_NO_TEXTURE, EGL_TEXTURE_RGB, EGL_TEXTURE_RGBA])?
                }
                EGL_TEXTURE_TARGET => r.texture_target = one_of(value, &[EGL_NO_TEXTURE, EGL_TEXTURE_2D])?,
                EGL_MIPMAP_TEXTURE => r.mipmap_texture = one_of(value, &boolean)?,
                EGL_GL_COLORSPACE => {
                    r.gl_colorspace = one_of(value, &[EGL_GL_COLORSPACE_LINEAR, EGL_GL_COLORSPACE_SRGB])?
                }
                EGL_VG_COLORSPACE => {
                    r.vg_colorspace = one_of(value, &[EGL_VG_COLORSPACE_sRGB, EGL_VG_COLORSPACE_LINEAR])?
                }
                EGL_VG_ALPHA_FORMAT => {
                    r.vg_alpha_format = one_of(value, &[EGL_VG_ALPHA_FORMAT_NONPRE, EGL_VG_ALPHA_FORMAT_PRE])?
                }
                _ => return Err(EGL_BAD_ATTRIBUTE),
            }
        }
        Ok(r)
    }
}

impl Driver {
    /// The live surface `handle` names on display `dpy`
    /// (`EGL_BAD_SURFACE` otherwise).
    pub(crate) fn live_surface(&self, dpy: usize, handle: usize) -> Result<&Surface> {
        self.surfaces.get(&handle).filter(|s| !s.deleted && s.display == dpy).ok_or(EGL_BAD_SURFACE)
    }

    /// `eglCreatePbufferSurface`. It makes no kgpu call: storage is created
    /// when the surface is first made current.
    pub fn create_pbuffer_surface(&mut self, dpy: usize, config: usize, attribs: &[EGLint]) -> usize {
        let result = self.initialized_display(dpy).and_then(|()| {
            let config = self.config_on(dpy, config)?;
            let r = PbufferRequest::parse(attribs)?;
            if config.get(EGL_SURFACE_TYPE).unwrap_or(0) & EGL_PBUFFER_BIT == 0 {
                return Err(EGL_BAD_MATCH);
            }
            if r.width < 0 || r.height < 0 {
                return Err(EGL_BAD_PARAMETER);
            }
            // The config has EGL_BIND_TO_TEXTURE_RGB and _RGBA false, so no
            // texture format or target can be honored; a format without a
            // target, or a target without a format, is a mismatch as well.
            if r.texture_format != EGL_NO_TEXTURE || r.texture_target != EGL_NO_TEXTURE {
                return Err(EGL_BAD_MATCH);
            }
            // The config supports neither linear OpenVG color nor
            // premultiplied OpenVG alpha (§3.5.1, by reference in §3.5.2).
            if r.vg_colorspace != EGL_VG_COLORSPACE_sRGB || r.vg_alpha_format != EGL_VG_ALPHA_FORMAT_NONPRE {
                return Err(EGL_BAD_MATCH);
            }
            let (mut width, mut height) = (r.width, r.height);
            if width > MAX_PBUFFER_DIM || height > MAX_PBUFFER_DIM {
                // The executor cannot allocate more. EGL_LARGEST_PBUFFER
                // asks for the largest pbuffer no bigger than requested.
                if r.largest != EGL_TRUE {
                    return Err(EGL_BAD_ALLOC);
                }
                width = width.min(MAX_PBUFFER_DIM);
                height = height.min(MAX_PBUFFER_DIM);
            }
            let handle = next_handle(&mut self.next_surface, TAG_SURFACE)?;
            let mut s = Surface::new(handle, dpy, config, width, height);
            s.largest_pbuffer = r.largest;
            s.mipmap_texture = r.mipmap_texture;
            // GLES 2.0 has no sRGB framebuffers; EGL 1.5 §3.5.1 note 11
            // says such a context ignores the request, and the query
            // reports what was asked.
            s.gl_colorspace = r.gl_colorspace;
            self.surfaces.insert(handle, s);
            Ok(handle)
        });
        thread::report(result, NO_HANDLE)
    }

    /// `eglDestroySurface`. A surface current to some thread is only marked;
    /// its storage is released once it is no longer current (§3.5.5).
    pub fn destroy_surface(&mut self, dev: &mut impl Device, dpy: usize, surface: usize) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.live_surface(dpy, surface)?;
            self.surfaces.get_mut(&surface).expect("live").deleted = true;
            self.reap(dev, "eglDestroySurface");
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglQuerySurface`. It makes no kgpu call.
    pub fn query_surface(&mut self, dpy: usize, surface: usize, attribute: EGLint, value: Option<&mut EGLint>) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let v = self.live_surface(dpy, surface)?.query(attribute)?;
            let value = value.ok_or(EGL_BAD_PARAMETER)?;
            if let Some(v) = v {
                *value = v;
            }
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglCreatePixmapSurface`: no platform has native pixmaps
    /// (EGL_MESA_platform_surfaceless, EGL_KHR_platform_gbm), so every
    /// pixmap is `EGL_BAD_NATIVE_PIXMAP` (§3.5.4).
    pub fn create_pixmap_surface(&mut self, dpy: usize) -> usize {
        let result = self.initialized_display(dpy).and_then(|()| Err(EGL_BAD_NATIVE_PIXMAP));
        thread::report(result, NO_HANDLE)
    }

    /// `eglCreatePbufferFromClientBuffer` (§3.5.3). The only client buffer
    /// type EGL defines is `EGL_OPENVG_IMAGE`, and OpenVG is not supported,
    /// so no `buftype` is recognized and no buffer is a valid VGImage:
    /// `EGL_BAD_PARAMETER`, after the display and config checks.
    pub fn create_pbuffer_from_client_buffer(&mut self, dpy: usize, _buftype: EGLenum, config: usize) -> usize {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.config_on(dpy, config)?;
            Err(EGL_BAD_PARAMETER)
        });
        thread::report(result, NO_HANDLE)
    }

    /// The checks `eglBindTexImage` (§3.6.1) and `eglReleaseTexImage`
    /// (§3.6.2) share. The config binds to no texture, so creation accepted
    /// only `EGL_TEXTURE_FORMAT` `EGL_NO_TEXTURE`, and every live surface
    /// is `EGL_BAD_MATCH`. That precedes the `buffer` check, as in the
    /// order the sections list their errors.
    fn tex_image(&mut self, dpy: usize, surface: usize, _buffer: EGLint) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            self.live_surface(dpy, surface)?;
            Err::<EGLBoolean, _>(EGL_BAD_MATCH)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }

    /// `eglBindTexImage`; see `tex_image`.
    pub fn bind_tex_image(&mut self, dpy: usize, surface: usize, buffer: EGLint) -> EGLBoolean {
        self.tex_image(dpy, surface, buffer)
    }

    /// `eglReleaseTexImage`; see `tex_image`.
    pub fn release_tex_image(&mut self, dpy: usize, surface: usize, buffer: EGLint) -> EGLBoolean {
        self.tex_image(dpy, surface, buffer)
    }

    /// `eglSurfaceAttrib` (§3.5.6). It makes no kgpu call: none of the
    /// three attributes changes what the executor does for a pbuffer.
    pub fn surface_attrib(&mut self, dpy: usize, surface: usize, attribute: EGLint, value: EGLint) -> EGLBoolean {
        let result = self.initialized_display(dpy).and_then(|()| {
            let s = self.live_surface(dpy, surface)?;
            let surface_type = config::by_key(s.config_id)
                .and_then(|c| c.get(EGL_SURFACE_TYPE))
                .expect("a surface's config exists");
            // A value outside the attribute's enum is an unrecognized
            // attribute value (§3.1, EGL_BAD_ATTRIBUTE); a recognized one the
            // config does not support is EGL_BAD_MATCH.
            let needs = |bit: EGLint| if surface_type & bit == 0 { Err(EGL_BAD_MATCH) } else { Ok(()) };
            let s = self.surfaces.get_mut(&surface).expect("live");
            match (attribute, value) {
                // Any level may be set: an out-of-range one selects the
                // closest valid level, and without a texture format the
                // setting has no effect, but it is still reported.
                (EGL_MIPMAP_LEVEL, level) => s.mipmap_level = level,
                (EGL_MULTISAMPLE_RESOLVE, EGL_MULTISAMPLE_RESOLVE_DEFAULT) => s.multisample_resolve = value,
                (EGL_MULTISAMPLE_RESOLVE, EGL_MULTISAMPLE_RESOLVE_BOX) => {
                    needs(EGL_MULTISAMPLE_RESOLVE_BOX_BIT)?;
                    s.multisample_resolve = value;
                }
                // A pbuffer swap has no effect, so its contents are kept
                // whichever value is set; "destroyed" only permits losing
                // them. The window configs lack the preserved bit (G11).
                (EGL_SWAP_BEHAVIOR, EGL_BUFFER_DESTROYED) => s.swap_behavior = value,
                (EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED) => {
                    needs(EGL_SWAP_BEHAVIOR_PRESERVED_BIT)?;
                    s.swap_behavior = value;
                }
                _ => return Err(EGL_BAD_ATTRIBUTE),
            }
            Ok(EGL_TRUE as EGLBoolean)
        });
        thread::report(result, EGL_FALSE as EGLBoolean)
    }
}
