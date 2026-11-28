//! The platform interface the executor drives, and its two native backends.
//!
//! Ownership: the executor (`crate::Executor`) decides what a submission
//! means and validates it completely; a backend only performs the already
//! validated operation on the platform's GPU. Keeping the boundary this
//! narrow is what lets one executor run over WebGL 2 in the GPU worker
//! (`crate::wasm`'s imported backend), a recording backend under native
//! `cargo test`, and a null backend where no renderer exists.
//!
//! Every method receives the context it acts for, and the executor only
//! ever passes the context of the record it is handling, so a backend keeps
//! per-context objects keyed by that id and never needs to police access
//! across contexts itself. Surfaces are keyed by `(context, surface)`: the
//! executor has checked each name against the context's surface table, so a
//! backend is only asked to create a name that is free, and to bind or
//! destroy one it holds.

extern crate alloc;

use alloc::vec::Vec;

use kgpu_stream::{FramebufferAttach, TextureCopy, TextureCopySub, TextureImage, TextureSubImage};
use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::Extent;

/// The capabilities `Backend::set_enabled` switches, by their WebGL 2
/// enumerants.
pub const CAP_SCISSOR_TEST: u32 = 0x0C11;
pub const CAP_DITHER: u32 = 0x0BD0;

pub trait Backend {
    /// Accept a new context, which holds no surface yet. A backend that
    /// cannot render refuses here (`NullBackend` answers `ENODEV`), so a
    /// guest learns the boundary when it creates a context. Failure is a
    /// negative errno.
    fn create_context(&mut self, context: u32) -> Result<(), i32>;
    /// Release the context and every surface it still holds. Called once
    /// per context the backend accepted, on destroy or on a fault.
    fn destroy_context(&mut self, context: u32);
    /// Allocate a `width`x`height` RGBA8 surface named `surface` in the
    /// context, with a depth buffer of `depth_bits` and a stencil buffer of
    /// `stencil_bits` (0 = none). The executor has checked the name is
    /// nonzero and free, both dimensions are in `1..=MAX_SURFACE_DIM` and
    /// the bit counts are one of `kgpu_stream::SURFACE_DEPTH_STENCIL`.
    /// Failure is a negative errno.
    fn create_surface(
        &mut self,
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
    ) -> Result<(), i32>;
    /// Release one surface. If it is bound, the context has none bound.
    fn destroy_surface(&mut self, context: u32, surface: u32);
    /// Make `surface` the target of later clears and reads; 0 = none. The
    /// viewport and clear color are context state and do not change.
    fn bind_surface(&mut self, context: u32, surface: u32);
    fn viewport(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32);
    fn clear_color(&mut self, context: u32, rgba: [f32; 4]);
    /// The rest of the context's clear-time state (`kgpu_stream::StateBlock`),
    /// one field per call; each persists until changed. `w` and `h` are
    /// non-negative and `depth` is in [0, 1].
    fn scissor(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32);
    /// `cap` is `CAP_SCISSOR_TEST` or `CAP_DITHER`.
    fn set_enabled(&mut self, context: u32, cap: u32, on: bool);
    fn color_mask(&mut self, context: u32, rgba: [bool; 4]);
    fn depth_mask(&mut self, context: u32, on: bool);
    fn stencil_mask(&mut self, context: u32, front: u32, back: u32);
    fn clear_depth(&mut self, context: u32, depth: f32);
    fn clear_stencil(&mut self, context: u32, stencil: i32);
    /// Clear the bound target's buffers in `mask` under the context's
    /// state: the bound framebuffer object if one is bound, else the bound
    /// surface. A buffer the target lacks is not cleared. Failure (the
    /// platform refused it, as for a framebuffer object it finds
    /// incomplete) is a negative errno.
    fn clear(&mut self, context: u32, mask: u32) -> Result<(), i32>;
    /// Read `w*h` RGBA8 pixels of the bound target and write them across
    /// `dst`, byte ranges of the memory group's shared backing. The
    /// executor has checked that a surface is bound and that `dst` totals
    /// exactly `w*h*4` bytes of a write buffer. `clear` likewise runs only
    /// with a surface bound.
    fn read_pixels(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        dst: &[Extent],
    ) -> Result<(), i32>;
    /// Create texture `texture` of `target` (`tex::TEXTURE_2D` or
    /// `tex::TEXTURE_CUBE_MAP`) in the context, with no images and the
    /// initial parameters. The executor has checked the name is nonzero
    /// and free. Failure is a negative errno.
    fn create_texture(&mut self, context: u32, texture: u32, target: u32) -> Result<(), i32>;
    /// Release one texture.
    fn destroy_texture(&mut self, context: u32, texture: u32);
    /// Specify an image of a texture the context holds (`image.buffer` is
    /// the record's table index, already resolved). `src` is `None` for
    /// unspecified contents, or exactly the tight-row bytes of the image,
    /// bottom row first, as byte ranges of the memory group's backing. The
    /// executor has checked the face against the texture's target, the
    /// level and size against `kgpu_stream::tex::max_size`, and the
    /// formats against `tex::PIXEL_FORMATS`. Failure (the platform refused
    /// it) is a negative errno.
    fn texture_image(&mut self, context: u32, image: &TextureImage, src: Option<&[Extent]>) -> Result<(), i32>;
    /// Replace a region of an image from exactly its tight-row bytes.
    fn texture_sub_image(&mut self, context: u32, image: &TextureSubImage, src: &[Extent]) -> Result<(), i32>;
    /// Specify an image from the bound target's color buffer (a
    /// framebuffer object or a surface is bound).
    fn texture_copy(&mut self, context: u32, copy: &TextureCopy) -> Result<(), i32>;
    /// Replace a region of an image from the bound target's color buffer.
    /// The executor calls it only when no component changes size
    /// (`kgpu_stream::tex::copy_converts`), which WebGL 2 copies as one.
    fn texture_copy_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32>;
    /// Replace a region of an RGB or RGBA image from the bound target's
    /// color buffer whose component sizes differ from the image's: blit
    /// the rectangle into the image, converting each component, with no
    /// scissor, mask or dither applied. `Err(ENOTSUP)` means the platform
    /// cannot make that image a blit target, and nothing was written; the
    /// executor then copies through its memory. Any other failure is a
    /// negative errno.
    fn texture_blit_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32>;
    /// Read `w*h` RGBA8 pixels of the bound target into `out` (exactly
    /// `w*h*4` bytes of executor memory, rows bottom to top). Pixels outside
    /// the target leave their bytes as they were.
    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32>;
    /// Replace a region of an image from tight-row `src` in executor
    /// memory (`image.buffer` is unused), as `texture_sub_image` does from
    /// guest memory.
    fn texture_sub_image_bytes(&mut self, context: u32, image: &TextureSubImage, src: &[u8]) -> Result<(), i32>;
    /// Set one of `tex::PARAMS` to a value `tex::param_valid` accepts.
    /// Failure (the platform refused it) is a negative errno.
    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32>;
    /// Derive levels 1.. from level 0.
    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32>;
    /// Create buffer `buffer` in the context with an empty store. The
    /// executor has checked the name is nonzero and free. Failure is a
    /// negative errno.
    fn create_buffer(&mut self, context: u32, buffer: u32) -> Result<(), i32>;
    /// Release one buffer.
    fn destroy_buffer(&mut self, context: u32, buffer: u32);
    /// Replace a buffer's store with `size` bytes and `usage` (one of
    /// `kgpu_stream::buf::USAGES`): from exactly the `size` bytes `src`
    /// covers, or zero-filled for `None`. The executor has checked `size`
    /// against `buf::MAX_SIZE`. Failure (the platform refused it) is a
    /// negative errno.
    fn buffer_data(&mut self, context: u32, buffer: u32, size: u32, usage: u32, src: Option<&[Extent]>) -> Result<(), i32>;
    /// Replace the bytes at `offset` of a buffer's store with exactly the
    /// bytes `src` covers; the executor has checked the region lies inside
    /// the store.
    fn buffer_sub_data(&mut self, context: u32, buffer: u32, offset: u32, src: &[Extent]) -> Result<(), i32>;
    /// Create renderbuffer `renderbuffer` in the context with no storage.
    /// The executor has checked the name is nonzero and free. Failure is a
    /// negative errno.
    fn create_renderbuffer(&mut self, context: u32, renderbuffer: u32) -> Result<(), i32>;
    /// Release one renderbuffer. The executor has detached it from every
    /// framebuffer object first.
    fn destroy_renderbuffer(&mut self, context: u32, renderbuffer: u32);
    /// Give a renderbuffer `width`x`height` storage of `internalformat`, one
    /// of `kgpu_stream::fb::RENDERBUFFER_FORMATS`; both dimensions are in
    /// `0..=MAX_RENDERBUFFER_SIZE`. Failure is a negative errno.
    fn renderbuffer_storage(&mut self, context: u32, renderbuffer: u32, internalformat: u32, width: i32, height: i32)
        -> Result<(), i32>;
    /// Create framebuffer object `framebuffer` with nothing attached. The
    /// executor has checked the name is nonzero and free.
    fn create_framebuffer(&mut self, context: u32, framebuffer: u32) -> Result<(), i32>;
    /// Release one framebuffer object; if it is bound, the bound surface is
    /// the target again.
    fn destroy_framebuffer(&mut self, context: u32, framebuffer: u32);
    /// Attach what `attach` names to one attachment point of a framebuffer
    /// object, or detach it (`fb::NONE`). The executor has checked the
    /// framebuffer, the attachment point, and that a renderbuffer or texture
    /// it names is live, with a face of the texture's target and level 0.
    /// Failure (the platform refused it) is a negative errno.
    fn framebuffer_attach(&mut self, context: u32, attach: &FramebufferAttach) -> Result<(), i32>;
    /// Make a framebuffer object the target of later clears, reads and
    /// copies; 0 makes the bound surface the target again.
    fn bind_framebuffer(&mut self, context: u32, framebuffer: u32);
    /// The platform device is gone (for WebGL 2, `webglcontextlost`).
    fn is_lost(&self) -> bool;
    /// Component `index` of the renderer's value of `pname` (a WebGL 2
    /// `getParameter`), or NaN if it has none.
    fn parameter(&mut self, pname: u32, index: u32) -> f64;
}

/// The backend for a host with no renderer (Node without an
/// embedder-supplied WebGL 2). Context creation fails with `ENODEV`, so the
/// guest sees the real boundary instead of a context that silently draws
/// nothing.
#[derive(Debug, Default)]
pub struct NullBackend;

const ENODEV: i32 = -(Errno::ENODEV as i32);

impl Backend for NullBackend {
    fn create_context(&mut self, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn destroy_context(&mut self, _: u32) {}
    fn create_surface(&mut self, _: u32, _: u32, _: u32, _: u32, _: u8, _: u8) -> Result<(), i32> {
        // Unreachable through the executor, as for `read_pixels`.
        Err(ENODEV)
    }
    fn destroy_surface(&mut self, _: u32, _: u32) {}
    fn bind_surface(&mut self, _: u32, _: u32) {}
    fn viewport(&mut self, _: u32, _: i32, _: i32, _: i32, _: i32) {}
    fn clear_color(&mut self, _: u32, _: [f32; 4]) {}
    fn scissor(&mut self, _: u32, _: i32, _: i32, _: i32, _: i32) {}
    fn set_enabled(&mut self, _: u32, _: u32, _: bool) {}
    fn color_mask(&mut self, _: u32, _: [bool; 4]) {}
    fn depth_mask(&mut self, _: u32, _: bool) {}
    fn stencil_mask(&mut self, _: u32, _: u32, _: u32) {}
    fn clear_depth(&mut self, _: u32, _: f32) {}
    fn clear_stencil(&mut self, _: u32, _: i32) {}
    fn clear(&mut self, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn read_pixels(
        &mut self,
        _: u32,
        _: i32,
        _: i32,
        _: i32,
        _: i32,
        _: &[Extent],
    ) -> Result<(), i32> {
        // Unreachable through the executor (no context can exist), but a
        // backend must not report success for work it did not do.
        Err(ENODEV)
    }
    // Unreachable through the executor, as for `read_pixels`.
    fn create_texture(&mut self, _: u32, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn destroy_texture(&mut self, _: u32, _: u32) {}
    fn texture_image(&mut self, _: u32, _: &TextureImage, _: Option<&[Extent]>) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_sub_image(&mut self, _: u32, _: &TextureSubImage, _: &[Extent]) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_copy(&mut self, _: u32, _: &TextureCopy) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_copy_sub(&mut self, _: u32, _: &TextureCopySub) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_blit_sub(&mut self, _: u32, _: &TextureCopySub) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn read_rgba8(&mut self, _: u32, _: i32, _: i32, _: i32, _: i32, _: &mut [u8]) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_sub_image_bytes(&mut self, _: u32, _: &TextureSubImage, _: &[u8]) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn texture_param(&mut self, _: u32, _: u32, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn generate_mipmap(&mut self, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn create_buffer(&mut self, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn destroy_buffer(&mut self, _: u32, _: u32) {}
    fn buffer_data(&mut self, _: u32, _: u32, _: u32, _: u32, _: Option<&[Extent]>) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn buffer_sub_data(&mut self, _: u32, _: u32, _: u32, _: &[Extent]) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn create_renderbuffer(&mut self, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn destroy_renderbuffer(&mut self, _: u32, _: u32) {}
    fn renderbuffer_storage(&mut self, _: u32, _: u32, _: u32, _: i32, _: i32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn create_framebuffer(&mut self, _: u32, _: u32) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn destroy_framebuffer(&mut self, _: u32, _: u32) {}
    fn framebuffer_attach(&mut self, _: u32, _: &FramebufferAttach) -> Result<(), i32> {
        Err(ENODEV)
    }
    fn bind_framebuffer(&mut self, _: u32, _: u32) {}
    fn is_lost(&self) -> bool {
        false
    }
    fn parameter(&mut self, _: u32, _: u32) -> f64 {
        f64::NAN
    }
}

/// One backend call, as `RecordingBackend` saw it.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    CreateContext {
        context: u32,
    },
    DestroyContext {
        context: u32,
    },
    CreateSurface {
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
    },
    DestroySurface {
        context: u32,
        surface: u32,
    },
    BindSurface {
        context: u32,
        surface: u32,
    },
    Viewport {
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    ClearColor {
        context: u32,
        rgba: [f32; 4],
    },
    Scissor {
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    SetEnabled {
        context: u32,
        cap: u32,
        on: bool,
    },
    ColorMask {
        context: u32,
        rgba: [bool; 4],
    },
    DepthMask {
        context: u32,
        on: bool,
    },
    StencilMask {
        context: u32,
        front: u32,
        back: u32,
    },
    ClearDepth {
        context: u32,
        depth: f32,
    },
    ClearStencil {
        context: u32,
        stencil: i32,
    },
    Clear {
        context: u32,
        mask: u32,
    },
    ReadPixels {
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        dst: Vec<Extent>,
    },
    CreateTexture {
        context: u32,
        texture: u32,
        target: u32,
    },
    DestroyTexture {
        context: u32,
        texture: u32,
    },
    TextureImage {
        context: u32,
        image: TextureImage,
        src: Option<Vec<Extent>>,
    },
    TextureSubImage {
        context: u32,
        image: TextureSubImage,
        src: Vec<Extent>,
    },
    TextureCopy {
        context: u32,
        copy: TextureCopy,
    },
    TextureCopySub {
        context: u32,
        copy: TextureCopySub,
    },
    TextureBlitSub {
        context: u32,
        copy: TextureCopySub,
    },
    ReadRgba8 {
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    TextureSubImageBytes {
        context: u32,
        image: TextureSubImage,
        src: Vec<u8>,
    },
    TextureParam {
        context: u32,
        texture: u32,
        pname: u32,
        value: u32,
    },
    GenerateMipmap {
        context: u32,
        texture: u32,
    },
    CreateBuffer {
        context: u32,
        buffer: u32,
    },
    DestroyBuffer {
        context: u32,
        buffer: u32,
    },
    BufferData {
        context: u32,
        buffer: u32,
        size: u32,
        usage: u32,
        src: Option<Vec<Extent>>,
    },
    BufferSubData {
        context: u32,
        buffer: u32,
        offset: u32,
        src: Vec<Extent>,
    },
    CreateRenderbuffer {
        context: u32,
        renderbuffer: u32,
    },
    DestroyRenderbuffer {
        context: u32,
        renderbuffer: u32,
    },
    RenderbufferStorage {
        context: u32,
        renderbuffer: u32,
        internalformat: u32,
        width: i32,
        height: i32,
    },
    CreateFramebuffer {
        context: u32,
        framebuffer: u32,
    },
    DestroyFramebuffer {
        context: u32,
        framebuffer: u32,
    },
    FramebufferAttach {
        context: u32,
        attach: FramebufferAttach,
    },
    BindFramebuffer {
        context: u32,
        framebuffer: u32,
    },
}

/// Records every call so native tests can assert the exact sequence the
/// executor issues. `lost`, `create_context_result`,
/// `create_surface_result`, `texture_param_result`, `buffer_data_result`,
/// `clear_result` and `blit_result` let a test model a lost device, a
/// refused context, a failing allocation, a refused parameter, a refused
/// upload, a refused clear and an image that cannot be a blit target.
/// `read_rgba8` writes the pixel `read_pixel(x, y)` at each target
/// position. Its renderer meets every required
/// limit exactly unless `parameters` overrides a value; parameter queries
/// are counted, not recorded as calls.
#[derive(Debug)]
pub struct RecordingBackend {
    pub calls: Vec<Call>,
    pub lost: bool,
    pub create_context_result: Result<(), i32>,
    pub create_surface_result: Result<(), i32>,
    pub texture_param_result: Result<(), i32>,
    pub buffer_data_result: Result<(), i32>,
    pub clear_result: Result<(), i32>,
    pub blit_result: Result<(), i32>,
    pub read_pixel: fn(i32, i32) -> [u8; 4],
    /// `((pname, index), value)` answers that replace the default.
    pub parameters: Vec<((u32, u32), f64)>,
    pub parameter_queries: usize,
}

impl RecordingBackend {
    pub fn new() -> Self {
        RecordingBackend {
            calls: Vec::new(),
            lost: false,
            create_context_result: Ok(()),
            create_surface_result: Ok(()),
            texture_param_result: Ok(()),
            buffer_data_result: Ok(()),
            clear_result: Ok(()),
            blit_result: Ok(()),
            read_pixel: |x, y| [x as u8, y as u8, 0x40, 0xff],
            parameters: Vec::new(),
            parameter_queries: 0,
        }
    }
}

impl Default for RecordingBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for RecordingBackend {
    fn create_context(&mut self, context: u32) -> Result<(), i32> {
        self.calls.push(Call::CreateContext { context });
        self.create_context_result
    }
    fn destroy_context(&mut self, context: u32) {
        self.calls.push(Call::DestroyContext { context });
    }
    fn create_surface(
        &mut self,
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
    ) -> Result<(), i32> {
        self.calls.push(Call::CreateSurface {
            context,
            surface,
            width,
            height,
            depth_bits,
            stencil_bits,
        });
        self.create_surface_result
    }
    fn destroy_surface(&mut self, context: u32, surface: u32) {
        self.calls.push(Call::DestroySurface { context, surface });
    }
    fn bind_surface(&mut self, context: u32, surface: u32) {
        self.calls.push(Call::BindSurface { context, surface });
    }
    fn viewport(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        self.calls.push(Call::Viewport {
            context,
            x,
            y,
            w,
            h,
        });
    }
    fn clear_color(&mut self, context: u32, rgba: [f32; 4]) {
        self.calls.push(Call::ClearColor { context, rgba });
    }
    fn scissor(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        self.calls.push(Call::Scissor {
            context,
            x,
            y,
            w,
            h,
        });
    }
    fn set_enabled(&mut self, context: u32, cap: u32, on: bool) {
        self.calls.push(Call::SetEnabled { context, cap, on });
    }
    fn color_mask(&mut self, context: u32, rgba: [bool; 4]) {
        self.calls.push(Call::ColorMask { context, rgba });
    }
    fn depth_mask(&mut self, context: u32, on: bool) {
        self.calls.push(Call::DepthMask { context, on });
    }
    fn stencil_mask(&mut self, context: u32, front: u32, back: u32) {
        self.calls.push(Call::StencilMask {
            context,
            front,
            back,
        });
    }
    fn clear_depth(&mut self, context: u32, depth: f32) {
        self.calls.push(Call::ClearDepth { context, depth });
    }
    fn clear_stencil(&mut self, context: u32, stencil: i32) {
        self.calls.push(Call::ClearStencil { context, stencil });
    }
    fn clear(&mut self, context: u32, mask: u32) -> Result<(), i32> {
        self.calls.push(Call::Clear { context, mask });
        self.clear_result
    }
    fn read_pixels(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        dst: &[Extent],
    ) -> Result<(), i32> {
        self.calls.push(Call::ReadPixels {
            context,
            x,
            y,
            w,
            h,
            dst: dst.to_vec(),
        });
        Ok(())
    }
    fn create_texture(&mut self, context: u32, texture: u32, target: u32) -> Result<(), i32> {
        self.calls.push(Call::CreateTexture { context, texture, target });
        Ok(())
    }
    fn destroy_texture(&mut self, context: u32, texture: u32) {
        self.calls.push(Call::DestroyTexture { context, texture });
    }
    fn texture_image(&mut self, context: u32, image: &TextureImage, src: Option<&[Extent]>) -> Result<(), i32> {
        self.calls.push(Call::TextureImage { context, image: *image, src: src.map(<[Extent]>::to_vec) });
        Ok(())
    }
    fn texture_sub_image(&mut self, context: u32, image: &TextureSubImage, src: &[Extent]) -> Result<(), i32> {
        self.calls.push(Call::TextureSubImage { context, image: *image, src: src.to_vec() });
        Ok(())
    }
    fn texture_copy(&mut self, context: u32, copy: &TextureCopy) -> Result<(), i32> {
        self.calls.push(Call::TextureCopy { context, copy: *copy });
        Ok(())
    }
    fn texture_copy_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32> {
        self.calls.push(Call::TextureCopySub { context, copy: *copy });
        Ok(())
    }
    fn texture_blit_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32> {
        self.calls.push(Call::TextureBlitSub { context, copy: *copy });
        self.blit_result
    }
    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32> {
        self.calls.push(Call::ReadRgba8 { context, x, y, w, h });
        assert_eq!(out.len(), w as usize * h as usize * 4, "the executor hands exactly the read's bytes");
        for (i, px) in out.chunks_exact_mut(4).enumerate() {
            let (col, row) = ((i % w as usize) as i32, (i / w as usize) as i32);
            px.copy_from_slice(&(self.read_pixel)(x + col, y + row));
        }
        Ok(())
    }
    fn texture_sub_image_bytes(&mut self, context: u32, image: &TextureSubImage, src: &[u8]) -> Result<(), i32> {
        self.calls.push(Call::TextureSubImageBytes { context, image: *image, src: src.to_vec() });
        Ok(())
    }
    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32> {
        self.calls.push(Call::TextureParam { context, texture, pname, value });
        self.texture_param_result
    }
    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        self.calls.push(Call::GenerateMipmap { context, texture });
        Ok(())
    }
    fn create_buffer(&mut self, context: u32, buffer: u32) -> Result<(), i32> {
        self.calls.push(Call::CreateBuffer { context, buffer });
        Ok(())
    }
    fn destroy_buffer(&mut self, context: u32, buffer: u32) {
        self.calls.push(Call::DestroyBuffer { context, buffer });
    }
    fn buffer_data(&mut self, context: u32, buffer: u32, size: u32, usage: u32, src: Option<&[Extent]>) -> Result<(), i32> {
        self.calls.push(Call::BufferData { context, buffer, size, usage, src: src.map(<[Extent]>::to_vec) });
        self.buffer_data_result
    }
    fn buffer_sub_data(&mut self, context: u32, buffer: u32, offset: u32, src: &[Extent]) -> Result<(), i32> {
        self.calls.push(Call::BufferSubData { context, buffer, offset, src: src.to_vec() });
        Ok(())
    }
    fn create_renderbuffer(&mut self, context: u32, renderbuffer: u32) -> Result<(), i32> {
        self.calls.push(Call::CreateRenderbuffer { context, renderbuffer });
        Ok(())
    }
    fn destroy_renderbuffer(&mut self, context: u32, renderbuffer: u32) {
        self.calls.push(Call::DestroyRenderbuffer { context, renderbuffer });
    }
    fn renderbuffer_storage(&mut self, context: u32, renderbuffer: u32, internalformat: u32, width: i32, height: i32)
        -> Result<(), i32> {
        self.calls.push(Call::RenderbufferStorage { context, renderbuffer, internalformat, width, height });
        Ok(())
    }
    fn create_framebuffer(&mut self, context: u32, framebuffer: u32) -> Result<(), i32> {
        self.calls.push(Call::CreateFramebuffer { context, framebuffer });
        Ok(())
    }
    fn destroy_framebuffer(&mut self, context: u32, framebuffer: u32) {
        self.calls.push(Call::DestroyFramebuffer { context, framebuffer });
    }
    fn framebuffer_attach(&mut self, context: u32, attach: &FramebufferAttach) -> Result<(), i32> {
        self.calls.push(Call::FramebufferAttach { context, attach: *attach });
        Ok(())
    }
    fn bind_framebuffer(&mut self, context: u32, framebuffer: u32) {
        self.calls.push(Call::BindFramebuffer { context, framebuffer });
    }
    fn is_lost(&self) -> bool {
        self.lost
    }
    fn parameter(&mut self, pname: u32, index: u32) -> f64 {
        self.parameter_queries += 1;
        if let Some(&(_, v)) = self.parameters.iter().find(|(k, _)| *k == (pname, index)) {
            return v;
        }
        kgpu_stream::REQUIRED_LIMITS
            .iter()
            .find(|l| (l.pname, l.index) == (pname, index))
            .map_or(f64::NAN, |l| f64::from(l.value))
    }
}
