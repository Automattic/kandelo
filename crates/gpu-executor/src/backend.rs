//! The platform interface the executor drives, and its native test backend.
//!
//! Ownership: the executor (`crate::Executor`) decides what a submission
//! means and validates it completely; a backend only performs the already
//! validated operation on the platform's GPU. Keeping the boundary this
//! narrow is what lets one executor run over WebGL 2 in the GPU worker
//! (`crate::webgl`, a null backend where no renderer exists) and over a
//! recording backend under native `cargo test`.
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

use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, ClearBuffer, DrawState, FramebufferAttach, FramebufferAttachLayer,
    ImageCreate, InvalidateFramebuffer, RenderbufferStorageMultisample, TexCopySub, TexImage, TexStorage,
    TexSubImage, TexSubImageFromBuffer, TextureCopy, TextureCopySub, TextureImage, TextureKeep, TextureSubImage,
};
use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::Extent;

pub use crate::scanout::ScanoutDecode;

/// Where a readback's bytes go: `len` bytes at byte `offset` of entry
/// `buffer` of submission `seqno`'s buffer table. The platform never sees
/// the entry's guest extents. It hands the bytes, named by this target,
/// to the kernel worker, which writes them at the extents it parsed from
/// the record it forwarded (ruling G5), so the GPU worker never writes
/// guest memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadTarget {
    pub seqno: u64,
    pub buffer: u32,
    pub offset: u32,
    pub len: u32,
}

/// `Backend::query_result`: the segment's result is not available yet.
pub const QUERY_PENDING: i32 = 0;
/// `Backend::query_result`: no sample of the segment's draws passed.
pub const QUERY_NONE: i32 = 1;
/// `Backend::query_result`: some sample of the segment's draws passed.
pub const QUERY_PASSED: i32 = 2;

/// What the primary plane shows in a present (slice 5 Task 8b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentSource {
    /// Nothing: the CRTC is dark, or its CPU BO has no storage the GPU
    /// worker can read (it scans out black).
    Black,
    /// Kgpu BO `bo`'s storage, sampled at `Present::src`.
    Kgpu(u32),
    /// The plane `Backend::scanout_upload` uploaded last, unpacked by the
    /// decode's shader variant; `Present::src` is the whole upload.
    Cpu(ScanoutDecode),
}

/// The cursor plane's image in a present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorImage {
    /// The image `Backend::cursor_upload` uploaded last: premultiplied
    /// ARGB8888 bytes (B, G, R, A).
    Cpu,
    /// Kgpu BO `bo`'s storage, a GL-rendered cursor (Task 8a review C1),
    /// premultiplied RGBA.
    Kgpu(u32),
}

/// The cursor plane: its image at (`x`, `y`) of the mode, `w` x `h`
/// pixels. The DRM position is the image's origin; the hotspot is only a
/// hint to virtualized displays, so it does not move the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentCursor {
    pub image: CursorImage,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// One frame of the CRTC (slice 5 Task 8b): the primary plane's `src`
/// rectangle (x, y, w, h) scaled to the `mode` (w, h), the cursor blended
/// over it as premultiplied source-over, then the gamma LUT
/// (`gamma_upload`) when `gamma`, the whole mode shown in `viewport` (x,
/// y, w, h from the display's top left) of the `display` (w, h), black
/// around it. Every pixel of the display is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Present {
    pub source: PresentSource,
    pub src: [u32; 4],
    pub mode: [u32; 2],
    pub cursor: Option<PresentCursor>,
    pub gamma: bool,
    pub display: [u32; 2],
    pub viewport: [u32; 4],
}

/// The largest rectangle of the mode's aspect that fits the display,
/// centered (letterbox or pillarbox), each pixel mapped nearest. A mode
/// of the display's size fills it exactly, one mode pixel per display
/// pixel.
pub fn letterbox(mode: [u32; 2], display: [u32; 2]) -> [u32; 4] {
    let [mw, mh] = [u64::from(mode[0].max(1)), u64::from(mode[1].max(1))];
    let [dw, dh] = [u64::from(display[0]), u64::from(display[1])];
    let (w, h) = if dw * mh <= dh * mw {
        (dw, ((dw * mh * 2 + mw) / (mw * 2)).min(dh))
    } else {
        (((dh * mw * 2 + mh) / (mh * 2)).min(dw), dh)
    };
    [((dw - w) / 2) as u32, ((dh - h) / 2) as u32, w as u32, h as u32]
}

/// The rectangle of one depth-stencil image `Backend::depth_stencil_sub_image`
/// writes: `width` x `height` texels at (`x`, `y`) of image `level` of
/// `target` of texture `texture` (a 2D texture, a cube map face, or a 2D
/// array texture, whose image's layer `layer` it is; `layer` is 0
/// otherwise).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DepthStencilRegion {
    pub texture: u32,
    pub target: u32,
    pub level: i32,
    pub x: i32,
    pub y: i32,
    pub layer: i32,
    pub width: i32,
    pub height: i32,
}

/// The capabilities `Backend::set_enabled` switches, by their WebGL 2
/// enumerants.
pub const CAP_SCISSOR_TEST: u32 = 0x0C11;
pub const CAP_DITHER: u32 = 0x0BD0;

/// One of the two platform buffers a kgpu buffer may have (Ruling S15).
/// WebGL 2 fixes a buffer's type at its first bind (WebGL 2.0, "Buffer
/// Object Binding"): element data may be bound as indices only, other data
/// anywhere but as indices, and neither may be copied into the other
/// ("Copying Buffers"). GLES 2.0 lets one buffer be both (§2.9), so the
/// executor gives a kgpu buffer one platform buffer of each type it is used
/// as. On the wire to a host it is 0 (other) or 1 (element).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Twin {
    /// Other data: vertex arrays read it.
    Other = 0,
    /// Element data: indexed draws read it.
    Element = 1,
}

impl Twin {
    /// The twin of the other type.
    pub fn opposite(self) -> Twin {
        match self {
            Twin::Other => Twin::Element,
            Twin::Element => Twin::Other,
        }
    }
}

/// A program for `Backend::create_program`: its GLSL ES 3.00 sources, as
/// byte ranges of the memory group's backing, and its interface table's
/// (location, name) pairs, which the executor has checked
/// (`kgpu_stream::prog::Interface`).
///
/// `varyings` are the vertex outputs the program captures in transform
/// feedback, by emitted name in capture order, and `mode` their buffer mode
/// (`prog::INTERLEAVED_ATTRIBS` or `SEPARATE_ATTRIBS`): the backend gives
/// them to the platform before the link, as WebGL 2 requires. A program
/// that captures none has no varyings and mode 0.
///
/// `blocks` are the program's uniform blocks, by emitted name in block
/// index order: once the program links, the backend makes block `i` read
/// uniform buffer binding point `i` (`uniformBlockBinding`), whatever
/// index the platform gave it. A name the platform does not find is a
/// refusal, as a failed link is: the guest driver reflected the block as
/// active.
#[derive(Clone, Copy, Debug)]
pub struct ProgramSource<'a> {
    pub vertex: &'a [Extent],
    pub fragment: &'a [Extent],
    pub attributes: &'a [(u32, &'a str)],
    pub uniforms: &'a [(u32, &'a str)],
    pub varyings: &'a [&'a str],
    pub mode: u32,
    pub blocks: &'a [&'a str],
}

/// GL's `NO_ERROR` and `OUT_OF_MEMORY` (ES 3.0.6 §2.5), as `get_error`
/// answers them.
pub const GL_NO_ERROR: u32 = 0;
pub const GL_OUT_OF_MEMORY: u32 = 0x0505;
/// The most error flags one `check` drains (ruling G4). GL keeps at most
/// one flag per error kind, and ES 3.0 has six, so a renderer still
/// answering errors after 16 reads is itself broken: the 17th is a fault.
pub const MAX_ERROR_FLAGS: usize = 16;

/// What `drain_errors` answers for a 17th flag: not an errno, since it is
/// no context's refusal but a broken renderer, which the executor answers
/// by faulting the device (Task 3 review M4).
pub const CHECK_TOO_MANY_FLAGS: i32 = i32::MIN;

/// Drain GL's error flags by reading `next` (`getError`) until it answers
/// `GL_NO_ERROR`, at most `MAX_ERROR_FLAGS` times, and map what it found
/// (ruling G4): 0 for none, `-ENOMEM` if any flag was `OUT_OF_MEMORY`,
/// `-EPROTO` for any other flag, `CHECK_TOO_MANY_FLAGS` for a 17th one,
/// and `-EIO` if the renderer is lost (`lost`, asked after the drain).
/// Every backend's `check` is this rule over its own flags, so the
/// mapping is decided once, here.
pub fn drain_errors(mut next: impl FnMut() -> u32, lost: impl Fn() -> bool) -> i32 {
    let mut status = 0;
    for read in 0..=MAX_ERROR_FLAGS {
        let flag = next();
        if flag == GL_NO_ERROR {
            break;
        }
        if read == MAX_ERROR_FLAGS {
            status = CHECK_TOO_MANY_FLAGS;
            break;
        }
        if flag == GL_OUT_OF_MEMORY {
            status = -(Errno::ENOMEM as i32);
        } else if status == 0 {
            status = -(Errno::EPROTO as i32);
        }
    }
    if lost() { -(Errno::EIO as i32) } else { status }
}

pub trait Backend {
    /// Accept a new context, which holds no surface yet. A backend that
    /// cannot render refuses here (with `ENODEV`), so a
    /// guest learns the boundary when it creates a context. Failure is a
    /// negative errno.
    fn create_context(&mut self, context: u32) -> Result<(), i32>;
    /// Release the context and every surface it still holds. Called once
    /// per context the backend accepted, on destroy or on a fault.
    fn destroy_context(&mut self, context: u32);
    /// Allocate a `width`x`height` RGBA8 surface (RGB8 if `rgb`, stream
    /// version 18) named `surface` in the context, with a depth buffer of `depth_bits` and a stencil buffer of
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
        rgb: bool,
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
    /// Clear one buffer of the bound target as `clear` does, to the
    /// values `clear` names (`glClearBuffer*`, stream version 24): a color
    /// buffer by its draw buffer index, as floats, signed or unsigned
    /// integers (`fb::CLEAR_FLOAT`, `CLEAR_INT`, `CLEAR_UINT`), or the
    /// depth, stencil or both. The executor has checked the record
    /// (`ClearBuffer::valid`) and that a target is bound; the guest
    /// driver sends only a kind that matches the buffer's format.
    fn clear_buffer(&mut self, context: u32, clear: &ClearBuffer) -> Result<(), i32>;
    /// Copy between two of the context's framebuffers (`glBlitFramebuffer`,
    /// stream version 24): framebuffer object `blit.read`'s read buffer,
    /// depth or stencil (0: the bound surface's) into `blit.draw`'s draw
    /// buffers, depth or stencil, rectangle `src` onto `dst`, under the
    /// context's scissor alone (ES 3.0.6 §4.3.3). The executor has checked
    /// the record (`BlitFramebuffer::valid`), that each framebuffer is
    /// live and that a surface is bound where one is named; the guest
    /// driver decides every rule between the two framebuffers' buffers,
    /// and a platform refusal waits for `check`. With a `blit.resolve`
    /// the read framebuffer is multisampled and `src` and `dst` mirror
    /// each other: the backend resolves `src` into single-sampled images
    /// of the resolve's formats and size over the same rectangle, without
    /// the scissor, then blits that copy `src` onto `dst` as above, and
    /// lets the images go. The bound target is unchanged.
    fn blit_framebuffer(&mut self, context: u32, blit: &BlitFramebuffer) -> Result<(), i32>;
    /// Give every sample of each pixel of the color that draw buffer 0 of
    /// framebuffer object `framebuffer` names (0: the color of the bound
    /// surface) the texel of that pixel: `size` is the width and the height
    /// of the RGBA8 texels at `src`, in tight rows, bottom row first, from
    /// the origin of the framebuffer. No fragment operation applies. The
    /// executor has checked the record (`FramebufferTexels::valid`), the
    /// framebuffer and the bytes of `src`; a platform refusal waits for
    /// `check`.
    fn framebuffer_color(&mut self, context: u32, framebuffer: u32, size: [i32; 2], src: &[Extent]) -> Result<(), i32>;
    /// As `framebuffer_color`, for the depth and the stencil of the
    /// framebuffer in rectangle `rect` (x, y, width, height): `depth` is
    /// the depth of each pixel, in rows, bottom row first, and `stencil`
    /// its stencil index. With no `depth` only the stencil is written, and
    /// with no `stencil` only the depth.
    fn framebuffer_depth_stencil(&mut self, context: u32, framebuffer: u32, rect: [i32; 4], depth: Option<&[f32]>,
        stencil: Option<&[u8]>) -> Result<(), i32>;
    /// Make the attachments `invalidate.attachments` names (bit `i` for
    /// `fb::ATTACHMENTS[i]`) of framebuffer object `invalidate.framebuffer`
    /// (0: the bound surface's color, depth and stencil) undefined in its
    /// rectangle (`glInvalidateSubFramebuffer`, stream version 24). The
    /// executor has checked the record and the framebuffer.
    fn invalidate_framebuffer(&mut self, context: u32, invalidate: &InvalidateFramebuffer) -> Result<(), i32>;
    /// Read `w*h` pixels of the bound target into `dst`, as RGBA bytes
    /// (`type_` `tex::UNSIGNED_BYTE`, a fixed-point color buffer) or RGBA
    /// floats (`tex::FLOAT`, a floating-point one), or from stream version
    /// 24 another of `fb::read_type_since` in `fb::read_format(type_)`:
    /// exactly `dst.len` bytes (`fb::read_pixel_bytes` each), which the
    /// platform hands the kernel
    /// worker to write at that table entry (ruling G5; the GPU worker never
    /// writes guest memory). The executor has checked that a surface is
    /// bound and that the entry is a WRITE buffer holding `dst.offset +
    /// dst.len` bytes. `clear` likewise runs only with a surface bound.
    #[allow(clippy::too_many_arguments)]
    fn read_pixels(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        dst: ReadTarget,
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
    /// negative errno. With `copy.flip_y` (stream version 18) the
    /// rectangle's rows land reversed: the blit's destination y runs from
    /// `yoffset + height` down to `yoffset`.
    fn texture_blit_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32>;
    /// Read `w*h` RGBA8 pixels of the bound target into `out` (exactly
    /// `w*h*4` bytes of executor memory, rows bottom to top). Pixels outside
    /// the target leave their bytes as they were.
    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32>;
    /// Replace a region of an image from tight-row `src` in executor
    /// memory (`image.buffer` is unused), as `texture_sub_image` does from
    /// guest memory.
    fn texture_sub_image_bytes(&mut self, context: u32, image: &TextureSubImage, src: &[u8]) -> Result<(), i32>;
    /// Specify image `image.level` of a 3D or 2D array texture the context
    /// holds (`image.target` is its target), `image.depth` images or layers
    /// of `image.width`x`image.height`: `src` is `None` for unspecified
    /// contents, or exactly the tight bytes of every image in turn, each
    /// bottom row first, as byte ranges of the memory group's backing. The
    /// executor has checked the sizes against `tex::max_size` and
    /// `tex::max_depth`, and the combination against ES 3.0.6 Tables 3.2
    /// and 3.3. Failure (the platform refused it) is a negative errno.
    fn tex_image_3d(&mut self, context: u32, image: &TexImage, src: Option<&[Extent]>) -> Result<(), i32>;
    /// Replace a region of a 3D or 2D array image from exactly its tight
    /// bytes, as `tex_image_3d` lays them out.
    fn tex_sub_image_3d(&mut self, context: u32, image: &TexSubImage, src: &[Extent]) -> Result<(), i32>;
    /// As `tex_sub_image_3d` from tight bytes in executor memory
    /// (`image.buffer` is unused).
    fn tex_sub_image_3d_bytes(&mut self, context: u32, image: &TexSubImage, src: &[u8]) -> Result<(), i32>;
    /// Write `depth` and `stencil`, one value of each per texel of
    /// `region` in rows bottom first, into a `DEPTH32F_STENCIL8` image the
    /// context holds, as an upload of `FLOAT_32_UNSIGNED_INT_24_8_REV`
    /// texels would (ES 3.0.6 §3.8.3). WebGL 2 takes no data of that type,
    /// so the backend draws them: the image is attached as the depth and
    /// stencil of a framebuffer of its own, with its texture's base and
    /// maximum levels set to `region.level` for the draw and restored
    /// after it, and a draw over the rectangle writes each depth (depth
    /// test ALWAYS) and each stencil bit. Nothing a context's later calls
    /// read is left changed: they bind and apply their own state again.
    /// The executor has clamped each depth to [0, 1] and checked the
    /// region. A failure is a negative errno, `-ENOTSUP` for an image the
    /// platform cannot attach (nothing is written); a platform refusal
    /// waits for `check`.
    fn depth_stencil_sub_image(&mut self, context: u32, region: &DepthStencilRegion, depth: &[f32], stencil: &[u8])
        -> Result<(), i32>;
    /// Replace a region of layer `copy.zoffset` of a 3D or 2D array image
    /// from the bound target's color buffer. The executor calls it only
    /// for an unflipped copy in which no component changes size
    /// (`kgpu_stream::tex::copy_converts`), which WebGL 2 copies as one.
    fn tex_copy_sub_3d(&mut self, context: u32, copy: &TexCopySub) -> Result<(), i32>;
    /// Replace a region of any image (a 2D image, a cube face, or a 3D or
    /// 2D array image's z range) from the other-data twin of buffer
    /// `upload.buffer`, laid out as `upload` says (`tex::unpack_end`; WebGL
    /// 2's upload with the twin bound to `PIXEL_UNPACK_BUFFER` and the
    /// row length, image height and alignment set for the call). The
    /// executor has made the twin, and checked the region, the pair, the
    /// layout and that its bytes lie inside the store. A failure is a
    /// negative errno; a platform refusal waits for `check`.
    fn tex_sub_image_from_buffer(&mut self, context: u32, upload: &TexSubImageFromBuffer) -> Result<(), i32>;
    /// Give a texture the context holds all `storage.levels` of its
    /// images at once and make it immutable (ES 3.0.6 §3.8.4; WebGL 2's
    /// `texStorage2D` or `texStorage3D` for `storage.target`). The executor
    /// has checked the record (`TexStorage::valid`) and that it names the
    /// texture's own target. A failure is a negative errno; a platform
    /// refusal waits for `check`.
    fn tex_storage(&mut self, context: u32, storage: &TexStorage) -> Result<(), i32>;
    /// Set an integer or enum parameter (`tex::param_since`; not
    /// `tex::param_is_float`) to a value `tex::param_valid` accepts. A
    /// failure is a negative errno; a platform refusal waits for `check`.
    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32>;
    /// Set a floating-point parameter (`tex::param_is_float`: a level of
    /// detail limit) to `value`, as `texture_param` sets the others.
    fn texture_param_f(&mut self, context: u32, texture: u32, pname: u32, value: f32) -> Result<(), i32>;
    /// Derive levels 1.. from level 0.
    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32>;
    /// Create buffer `buffer`'s platform buffer of type `twin` in the
    /// context with an empty store, fixing its type. The executor has
    /// checked the name is nonzero and live, and creates each twin once.
    /// An element twin's binds must leave the context's vertex array state
    /// as it is. Failure is a negative errno.
    fn create_buffer(&mut self, context: u32, buffer: u32, twin: Twin) -> Result<(), i32>;
    /// Release one twin of a buffer.
    fn destroy_buffer(&mut self, context: u32, buffer: u32, twin: Twin);
    /// Replace a twin's store with `size` bytes and `usage` (one of
    /// `kgpu_stream::buf::USAGES`): from exactly the `size` bytes `src`
    /// covers, or zero-filled for `None`. The executor has checked `size`
    /// against `buf::MAX_SIZE`, and makes the same call for every twin the
    /// buffer has. A failure is a negative errno; a platform refusal waits for `check`.
    fn buffer_data(&mut self, context: u32, buffer: u32, twin: Twin, size: u32, usage: u32, src: Option<&[Extent]>)
        -> Result<(), i32>;
    /// Replace the bytes at `offset` of a twin's store with exactly the
    /// bytes `src` covers; the executor has checked the region lies inside
    /// the store.
    fn buffer_sub_data(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, src: &[Extent]) -> Result<(), i32>;
    /// Give the twin opposite `from` the `size` bytes of `from`'s store
    /// and `usage`, copied on the platform without a guest wait (for WebGL
    /// 2 a `getBufferSubData` of `from`, since WebGL 2 copies no data
    /// between the two types): a twin just created, or one whose store
    /// `from` has overtaken (`read_pixels_to_buffer`). Failure is a
    /// negative errno.
    fn seed_buffer(&mut self, context: u32, buffer: u32, from: Twin, size: u32, usage: u32) -> Result<(), i32>;
    /// Copy `size` bytes at `read_offset` of buffer `read`'s `twin` to
    /// `write_offset` of buffer `write`'s `twin` (`copyBufferSubData`,
    /// stream version 24). Both twins exist and are of one type, since
    /// WebGL 2 copies no data between the two; the executor has checked
    /// both regions lie inside their stores and, in one buffer, do not
    /// overlap. A failure is a negative errno; a platform refusal waits
    /// for `check`.
    #[allow(clippy::too_many_arguments)]
    fn copy_buffer(
        &mut self,
        context: u32,
        twin: Twin,
        read: u32,
        write: u32,
        read_offset: u32,
        write_offset: u32,
        size: u32,
    ) -> Result<(), i32>;
    /// Read `w`x`h` pixels of the bound target at (`x`, `y`) as
    /// `read_pixels` does (`type_` `tex::UNSIGNED_BYTE` or `tex::FLOAT`),
    /// in tight rows bottom to top, into the other-data twin of buffer
    /// `buffer` at `offset`, on the platform with no wait (WebGL 2's
    /// `readPixels` with that twin bound to `PIXEL_PACK_BUFFER`, stream
    /// version 24). The executor has made the twin and checked the rows
    /// lie inside its store. A failure is a negative errno; a platform
    /// refusal waits for `check`.
    #[allow(clippy::too_many_arguments)]
    fn read_pixels_to_buffer(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        buffer: u32,
        offset: u32,
    ) -> Result<(), i32>;
    /// Copy the `dst.len` store bytes at `offset` of a twin into `dst`, as
    /// `read_pixels` does (the executor has checked the region lies inside
    /// the store and the entry is a WRITE buffer that holds them). The
    /// platform may wait for the GPU's earlier writes to the twin; the
    /// guest waits for the submission. Failure is a negative errno.
    fn read_buffer(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, dst: ReadTarget) -> Result<(), i32>;
    /// Copy the bytes `src` covers (byte ranges of the memory group's
    /// backing) into `out`, executor memory of exactly their length, for
    /// the executor to check them. It makes no platform call. Failure (a
    /// range outside the backing) is a negative errno.
    fn read_guest(&mut self, src: &[Extent], out: &mut [u8]) -> Result<(), i32>;
    /// Compile `program`'s two stages and link them as program `name` of
    /// the context, each attribute bound to its location before the link,
    /// and resolve each uniform's name once, keeping the result by its
    /// location (a name the platform finds inactive resolves to nothing,
    /// and setting it later does nothing). The executor has checked the
    /// name is nonzero and free. A refusal (a stage that does not compile,
    /// a link that fails) is a negative errno, after the backend has
    /// written the platform's info log and the sources where a developer
    /// finds them (the GPU worker's console) and released what it made.
    fn create_program(&mut self, context: u32, name: u32, program: &ProgramSource<'_>) -> Result<(), i32>;
    /// Release a program the context holds and does not use.
    fn destroy_program(&mut self, context: u32, name: u32);
    /// Make program `name` the one the context's draws run; 0: none. The
    /// program in use is context state the backend keeps and applies
    /// before the context's draws.
    fn use_program(&mut self, context: u32, name: u32);
    /// Set `count` elements of one uniform of program `program` from the
    /// guest driver's `location`, its type `type_` (one of
    /// `kgpu_stream::uni::TYPES`), to `values`: `uni::values` words in
    /// executor memory, floats' bits for float and matrix types (matrices
    /// column-major) and integers otherwise. The executor has checked the
    /// program is live and its interface table names every location of
    /// the run with that type. A location the platform resolved to nothing
    /// (inactive) is ignored. The upload is to that program whether or not
    /// the context uses it; the program the context uses stays as it was.
    /// A platform refusal stays pending as an error flag until the run's
    /// `check`, which comes before any other context's work (ruling G4).
    fn uniform(&mut self, context: u32, program: u32, location: u32, type_: u32, count: u32, values: &[u32])
        -> Result<(), i32>;
    /// Make uniform buffer binding point `index` (below
    /// `limits::MAX_UNIFORM_BUFFER_BINDINGS`) read `size` bytes at
    /// `offset` of the other-data twin of `buffer`, which exists, for the
    /// context's next draw (`bindBufferRange`); buffer 0: bind nothing
    /// there. The executor has checked the range lies inside the store,
    /// at the driver's offset alignment, and binds nothing at every point
    /// it bound after the draw. A platform refusal waits for `check`.
    fn uniform_buffer(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32>;
    /// Make generic attribute `index`'s array read the other-data twin of
    /// `pointer.buffer`, which exists, with the layout `pointer` gives. The
    /// executor has checked it against `kgpu_stream::vtx`. The context's
    /// vertex array state is its own: no other context's changes. Failure
    /// (the platform refused it) is a negative errno.
    fn attrib_pointer(&mut self, context: u32, pointer: &AttribPointer) -> Result<(), i32>;
    /// Enable or disable one generic attribute's array.
    fn attrib_enable(&mut self, context: u32, index: u32, enabled: bool);
    /// Set one generic attribute's current value, which the context's
    /// draws read while its array is disabled.
    fn attrib_current(&mut self, context: u32, index: u32, value: [f32; 4]);
    /// Set the context's draw-time state for its later draws: `state` as
    /// checked, with the blend factors WebGL 2 takes.
    fn draw_state(&mut self, context: u32, state: &DrawState);
    /// Make texture unit `unit` sample the context's texture `texture` of
    /// `target` in its later draws; 0: a 1x1 (0, 0, 0, 1) texture of that
    /// target, which an incomplete texture samples as (§3.8.2). Destroying
    /// a texture leaves the units that held it sampling black.
    fn texture_bind(&mut self, context: u32, unit: u32, target: u32, texture: u32);
    /// Make texture unit `unit` sample a 1x1 texture of `target` of
    /// sampler kind `kind` (`uni::SampleKind`: int, uint or shadow) in the
    /// context's later draws, as an incomplete texture samples for such a
    /// sampler: (0, 0, 0, 1), or 0 for a shadow sampler (ES 3.0.6
    /// §3.9.2.1). WebGL 2 draws a sampler only from a texture of its own
    /// kind, so `texture_bind`'s float black texture cannot serve. The
    /// executor decided the kind; the backend only binds it.
    fn texture_bind_black(&mut self, context: u32, unit: u32, target: u32, kind: u32);
    /// Create sampler object `sampler` in the context with the initial
    /// parameters (ES 3.0.6 Table 6.10; WebGL 2's `createSampler`). The
    /// executor has checked the name is nonzero and free. Failure is a
    /// negative errno.
    fn create_sampler(&mut self, context: u32, sampler: u32) -> Result<(), i32>;
    /// Release one sampler. Every unit that sampled with it samples with
    /// its texture's own parameters again, as after `sampler_bind` of 0.
    fn destroy_sampler(&mut self, context: u32, sampler: u32);
    /// Set an integer or enum parameter of a sampler the context holds
    /// (`tex::sampler_param`, not `tex::param_is_float`) to a value
    /// `tex::param_valid` accepts. A failure is a negative errno; a
    /// platform refusal waits for `check`.
    fn sampler_param(&mut self, context: u32, sampler: u32, pname: u32, value: u32) -> Result<(), i32>;
    /// Set a level of detail limit of a sampler (`tex::param_is_float`) to
    /// `value`, as `sampler_param` sets the others.
    fn sampler_param_f(&mut self, context: u32, sampler: u32, pname: u32, value: f32) -> Result<(), i32>;
    /// Make texture unit `unit` sample with the context's sampler
    /// `sampler` in its later draws, whatever texture it holds; 0: with
    /// the texture's own parameters (ES 3.0.6 §3.8.2). The guest driver
    /// decided which, unit by unit; the backend only binds it.
    fn sampler_bind(&mut self, context: u32, unit: u32, sampler: u32);
    /// Draw with the context's state into its bound target: its program,
    /// vertex arrays, current values, textures and draw state, applied to
    /// the platform as the draw needs them (other contexts share it). A
    /// platform refusal is a negative errno.
    fn draw(&mut self, context: u32, mode: u32, first: u32, count: u32) -> Result<(), i32>;
    /// As `draw`, of `count` indices of `type_` at `offset` of buffer
    /// `buffer`'s element twin, which the executor made.
    fn draw_indexed(&mut self, context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32)
        -> Result<(), i32>;
    /// As `attrib_pointer`, of integer components the context's draws read
    /// as integers (`vertexAttribIPointer`, stream version 24).
    fn attrib_i_pointer(&mut self, context: u32, pointer: &AttribIPointer) -> Result<(), i32>;
    /// Set one generic attribute's current value to four signed or, if
    /// `unsigned`, unsigned integers (the words' bits).
    fn attrib_current_i(&mut self, context: u32, index: u32, unsigned: bool, value: [u32; 4]);
    /// Make one generic attribute's array advance once every `divisor`
    /// instances (0: once a vertex). Vertex array state, as the pointer is.
    fn attrib_divisor(&mut self, context: u32, index: u32, divisor: u32);
    /// As `draw`, `instances` times.
    fn draw_instanced(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32) -> Result<(), i32>;
    /// Make transform feedback binding point `index` write the `size`
    /// bytes at `offset` of buffer `buffer`'s other-data twin, which
    /// exists; buffer 0 (with offset and size 0) unbinds the point. The
    /// executor binds the points of one `feedback_draw` just before it and
    /// unbinds them just after, so no capture binding outlives the draw.
    /// A platform refusal is a negative errno.
    fn feedback_range(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32>;
    /// As `draw_instanced`, while capturing the program's transform
    /// feedback varyings, in primitive mode `mode`, into the bound points
    /// from their starts; with `discard`, under `GL_RASTERIZER_DISCARD`.
    /// The capture begins and ends within the call, after the draw's state
    /// is applied (WebGL 2 refuses a program change while it captures), and
    /// no other binding of the captured buffers may remain (WebGL 2
    /// refuses the draw): the executor detached the context's arrays from
    /// them (`attrib_detach`), and the backend releases its own scratch
    /// bindings first.
    #[allow(clippy::too_many_arguments)]
    fn feedback_draw(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: bool)
        -> Result<(), i32>;
    /// Make generic attribute `index`'s array read no buffer, disabled.
    fn attrib_detach(&mut self, context: u32, index: u32);
    /// Make `segment` of the context's occlusion queries (stream version
    /// 24): a new platform query object, begun on `target` (a
    /// `kgpu_stream::query::TARGETS` target; WebGL 2's `beginQuery`), so
    /// the draws until `query_end` count toward it. The executor has ended
    /// every other segment of `target`, of any context, first, and names
    /// each segment once. A failure is a negative errno; a platform
    /// refusal waits for `check`.
    fn query_begin(&mut self, context: u32, segment: u32, target: u32) -> Result<(), i32>;
    /// End the segment active on `target` (`endQuery`), which the
    /// context began.
    fn query_end(&mut self, context: u32, target: u32);
    /// Whether ended segment `segment`'s result is available, and what it
    /// is: `QUERY_PENDING`, `QUERY_NONE` (no sample passed) or
    /// `QUERY_PASSED`; a negative errno if the platform cannot answer.
    /// WebGL 2 makes a result available only between tasks, as it signals
    /// a fence (WebGL 2.0 §5.14).
    fn query_result(&mut self, context: u32, segment: u32) -> i32;
    /// Delete segment `segment`'s platform query object; it is not active.
    fn query_delete(&mut self, context: u32, segment: u32);
    /// Hand `bytes` to the kernel worker as a readback at `dst` now, not
    /// at a run's check (`run_checked`): an occlusion query's result, which
    /// the executor collects on its poll, outside any run, once the GPU has
    /// answered it, and posts before the submission's `Retired`. A failure
    /// is a negative errno.
    fn post_readback(&mut self, context: u32, dst: ReadTarget, bytes: &[u8]) -> Result<(), i32>;
    /// As `draw_indexed`, `instances` times.
    #[allow(clippy::too_many_arguments)]
    fn draw_indexed_instanced(
        &mut self,
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        instances: u32,
    ) -> Result<(), i32>;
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
    /// `renderbuffer_storage` of `storage.samples` samples (stream version
    /// 24): the executor has checked the count is 1 to
    /// `limits::MAX_SAMPLES`, which the renderer offers
    /// (`REQUIRED_LIMITS_ES3`), and the format a version 24 renderbuffer
    /// format that is not integer (`RenderbufferStorageMultisample::valid`).
    fn renderbuffer_storage_multisample(&mut self, context: u32, storage: &RenderbufferStorageMultisample)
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
    /// A failure is a negative errno; a platform refusal waits for `check`.
    fn framebuffer_attach(&mut self, context: u32, attach: &FramebufferAttach) -> Result<(), i32>;
    /// Attach a layer of a 3D or 2D array texture's level to one
    /// attachment point of a framebuffer object, or detach the point
    /// (texture 0; stream version 24). The executor has checked the
    /// framebuffer, the point, the texture's target and the level and
    /// layer.
    fn framebuffer_attach_layer(&mut self, context: u32, attach: &FramebufferAttachLayer) -> Result<(), i32>;
    /// Set framebuffer object `framebuffer`'s draw buffers (bit `i` of
    /// `draw` draws fragment color `i` into color attachment `i`, else
    /// nothing) and read buffer (`fb::READ_NONE` or a color attachment;
    /// stream version 24).
    fn framebuffer_buffers(&mut self, context: u32, framebuffer: u32, draw: u32, read: u32) -> Result<(), i32>;
    /// Make a framebuffer object the target of later clears, reads and
    /// copies; 0 makes the bound surface the target again.
    fn bind_framebuffer(&mut self, context: u32, framebuffer: u32);
    /// The platform device is gone (for WebGL 2, `webglcontextlost`).
    fn is_lost(&self) -> bool;
    /// Component `index` of the renderer's value of `pname` (a WebGL 2
    /// `getParameter`), or NaN if it has none.
    fn parameter(&mut self, pname: u32, index: u32) -> f64;
    /// Enable the renderer's WebGL 2 extension `name` (`getExtension`),
    /// answering whether it has it (`REQUIRED_EXTENSIONS`).
    fn extension(&mut self, name: &str) -> bool;
    /// A fence after every command issued so far (WebGL 2 `fenceSync`);
    /// `Err` is a negative errno.
    fn fence_insert(&mut self) -> Result<u32, i32>;
    /// 1 signaled, 0 pending, negative errno only if the renderer was lost
    /// (`poll` faults every context on it). An unknown fence id is a shell
    /// or executor defect, which fails the worker.
    /// WebGL 2 changes a sync's status only between tasks (WebGL 2.0
    /// §5.15), so a fence never signals inside the call that made it.
    fn fence_status(&mut self, fence: u32) -> i32;
    fn fence_delete(&mut self, fence: u32);
    /// Drain the platform's error flags and answer what they mean
    /// (`drain_errors`): 0, `-ENOMEM`, `-EPROTO` or `-EIO` (ruling G4). The
    /// executor calls it once per run, at the run's end, and after each
    /// call whose result it branches on; other calls answer only the
    /// failures the platform reports without being asked (a missing
    /// object, a shell copy that failed), so a refusal surfaces here.
    fn check(&mut self) -> i32;
    /// Bind nothing at every binding point the backend caches, and forget
    /// what it cached (review C1). The executor calls it at the end of
    /// every context run, so a bind the platform refuses in the next run
    /// leaves that run's own object or nothing bound, never another
    /// context's, and a failed check leaves no cache naming a binding the
    /// platform never made.
    fn release_bindings(&mut self);
    /// The check that ended a context run passed (`true`) or failed: the
    /// platform posts the run's readbacks, or drops them (ruling G4, G5).
    fn run_checked(&mut self, ok: bool);
    /// One diagnostic line for a developer (the GPU worker's console).
    fn diag(&mut self, line: &str);
    /// Give kgpu BO `bo` device storage of `width` x `height` (slice 5
    /// ruling G9): RGB8 when `rgb_only`, else RGBA8, zeroed, stored top
    /// row first. The executor calls it in a device run, so a platform
    /// refusal (out of memory) faults the device, never a context.
    fn bo_create(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<(), i32>;
    /// Free BO `bo`'s storage, and any window depth, stencil and
    /// multisampled storage it anchors; no record names it again.
    fn bo_destroy(&mut self, bo: u32);
    /// Make `surface` of `context` a window surface (stream version 17):
    /// no color buffer until `surface_color`, and depth and stencil of
    /// `depth_bits` and `stencil_bits` from device storage keyed by
    /// (`anchor_bo`, the bits, `samples`), of the anchor's `width` x
    /// `height`, made at its first use and shared by every surface with
    /// that key. With `samples` other than 0 (stream version 24; 1 to
    /// `limits::MAX_SAMPLES`, as `renderbuffer_storage_multisample`
    /// takes) that storage also holds a color buffer of the anchor's
    /// format (RGB8 when `rgb_only`), and color, depth and stencil all have
    /// that many samples: the window's draws and clears go there, and
    /// `surface_resolve` resolves them into its color BO.
    #[allow(clippy::too_many_arguments)]
    fn surface_bo(&mut self, context: u32, surface: u32, anchor_bo: u32, width: u32, height: u32,
        rgb_only: bool, depth_bits: u8, stencil_bits: u8, samples: u8) -> Result<(), i32>;
    /// Window surface `surface`'s color buffer becomes BO `bo`'s storage:
    /// draws, clears and reads with it bound go straight to the BO, or for
    /// a multisampled window its reads and copies, and its resolves. `None`
    /// detaches it (stream version 18): after a swap the window holds no
    /// BO the display shows.
    fn surface_color(&mut self, context: u32, surface: u32, bo: Option<u32>) -> Result<(), i32>;
    /// Resolve multisampled window surface `surface`'s color samples into
    /// its color BO (stream version 24), over the whole window and rectangle
    /// for rectangle, so the BO keeps the multisampled storage's top-row-
    /// first orientation; no scissor or write mask applies. The executor
    /// has checked the surface is a multisampled window with a color BO.
    fn surface_resolve(&mut self, context: u32, surface: u32) -> Result<(), i32>;
    /// Zero BO `bo`, which a faulted run wrote (ruling G4): every channel,
    /// whatever write masks or scissor any context set.
    fn zero_bo(&mut self, bo: u32) -> Result<(), i32>;
    /// Append the `width * height * 4` RGBA8 bytes of BO `bo`, in the order
    /// it is stored, to the snapshot bytes the shell keeps
    /// (`crate::snapshot`): where they begin there, or `None` with no
    /// renderer, which stores nothing.
    fn bo_read(&mut self, bo: u32, width: u32, height: u32) -> Result<Option<u32>, i32>;
    /// Give BO `bo` the RGBA8 bytes at `at` of the snapshot bytes the shell
    /// was started with.
    fn bo_fill(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool, at: u32) -> Result<(), i32>;
    /// No later `bo_fill` comes, and no stream of a context: the shell lets
    /// the snapshot bytes it was started with go.
    fn snapshot_release(&mut self);
    /// Append the `width * height * 4` RGBA8 bytes of the color of surface
    /// `surface` of `context`, in the order it is stored, to the snapshot
    /// bytes the shell keeps: where they begin there.
    fn surface_read(&mut self, context: u32, surface: u32, width: u32, height: u32) -> Result<u32, i32>;
    /// Append the `size` bytes of the store of `buffer` of `context`, read
    /// from its `twin`, which exists, to the snapshot bytes the shell
    /// keeps: where they begin there.
    fn store_read(&mut self, context: u32, buffer: u32, twin: Twin, size: u32) -> Result<u32, i32>;
    /// Append the source of the vertex shader of `program` of `context`, or
    /// of its fragment shader, to the snapshot bytes the shell keeps:
    /// where it begins there, and its length.
    fn source_read(&mut self, context: u32, program: u32, fragment: bool) -> Result<(u32, u32), i32>;
    /// Read the value of the uniform at `location` of `program` of
    /// `context`, of GL type `type_`, into `out`, its words as a
    /// `UniformData` carries them: `false` for a location the link found
    /// inactive.
    fn uniform_read(&mut self, context: u32, program: u32, location: u32, type_: u32, out: &mut [u32]) -> Result<bool, i32>;
    /// Append the tight rows of layer `layer` of image `level` of face
    /// `face` (`tex::TEXTURE_2D` or a cube face, whose one layer is 0, or
    /// the target of a 3D or 2D array texture) of texture `texture` of
    /// `context`, a layer of `size`, as texels of the format and type
    /// `texels` (a pair of `tex::PIXEL_FORMATS` of unsigned normalized red,
    /// green, blue or alpha, or of half floats, or `tex::RED`, `tex::RG` or
    /// `tex::RGBA` of `tex::FLOAT`, or the pair that `tex::SIZED_PAIRS`
    /// gives first to a format of integers, to `tex::RGB10_A2` or to
    /// `tex::SRGB8_ALPHA8`, as the image holds them), in the order a
    /// `TextureImage` takes them, to
    /// the snapshot bytes the shell keeps: where they begin there.
    fn texture_read(&mut self, context: u32, texture: u32, face: u32, level: i32, layer: i32, size: [u32; 2],
        texels: (u32, u32)) -> Result<u32, i32>;
    /// As `texture_read`, for an image of the depth or depth-stencil format
    /// `internalformat`: its depth and its stencil, as texels of the format
    /// and type `texels` (the pair that `tex::SIZED_PAIRS` gives
    /// `internalformat` first).
    fn texture_depth_read(&mut self, context: u32, texture: u32, face: u32, level: i32, size: [u32; 2],
        internalformat: u32, texels: (u32, u32)) -> Result<u32, i32>;
    /// Append the `size[0] * size[1] * 4` RGBA8 bytes of the pixels of
    /// `renderbuffer` of `context`, whose storage is `internalformat`, an
    /// unsigned normalized color, with `samples` samples (0 for a storage
    /// that is not multisampled), bottom row first, to the snapshot bytes
    /// the shell keeps: where they begin there. A pixel of a multisampled
    /// storage is the resolve of its samples (ES 3.0.6 §4.3.3).
    fn renderbuffer_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], internalformat: u32, samples: i32)
        -> Result<u32, i32>;
    /// Append the tight rows of the depth and the stencil of the pixels of
    /// `renderbuffer` of `context`, whose storage is `internalformat` with
    /// `samples` samples, as texels of the format and type `texels` (a
    /// pair that `tex::SIZED_PAIRS` gives `internalformat`, or
    /// `tex::STENCIL_INDEX` of `tex::UNSIGNED_BYTE` for a storage of
    /// `fb::STENCIL_INDEX8`), bottom row
    /// first, to the snapshot bytes the shell keeps: where they begin
    /// there. A pixel of a multisampled storage is the resolve of its
    /// samples.
    fn renderbuffer_depth_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], internalformat: u32,
        samples: i32, texels: (u32, u32)) -> Result<u32, i32>;
    /// Append the tight rows of the pixels of `renderbuffer` of `context`,
    /// whose storage holds a color with one sample, as texels of the format
    /// and type `texels`, bottom row first, to the snapshot bytes the shell
    /// keeps: where they begin there. The texels are floats (`tex::RED`,
    /// `tex::RG`, `tex::RGB` or `tex::RGBA` of `tex::HALF_FLOAT` or
    /// `tex::FLOAT`), integers (the pair that `tex::SIZED_PAIRS` gives the
    /// format of the storage), or `tex::RGBA` of `tex::UNSIGNED_BYTE` or of
    /// `tex::UNSIGNED_INT_2_10_10_10_REV`, as the storage holds them.
    fn renderbuffer_texel_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], texels: (u32, u32))
        -> Result<u32, i32>;
    /// As `renderbuffer_depth_read`, for the depth and the stencil of
    /// surface `surface` of `context`, a pbuffer or a window, in the order
    /// they are stored.
    fn surface_depth_read(&mut self, context: u32, surface: u32, size: [u32; 2], internalformat: u32, samples: i32,
        texels: (u32, u32)) -> Result<u32, i32>;
    /// As `renderbuffer_read`, for the resolve of the color samples of
    /// multisampled window `surface` of `context`, in the order they are
    /// stored. The color BO of the window is not written.
    fn surface_samples_read(&mut self, context: u32, surface: u32, size: [u32; 2]) -> Result<u32, i32>;
    /// Append `bytes` to the snapshot bytes the shell keeps: where they
    /// begin there.
    fn snapshot_keep(&mut self, bytes: &[u8]) -> Result<u32, i32>;
    /// While `on`, every extent names bytes of the snapshot the shell was
    /// started with, in place of the memory group's backing: an offset
    /// there that `bo_read`, `surface_read`, `store_read`, `source_read`,
    /// `texture_read`, `texture_depth_read`, `renderbuffer_read`, `renderbuffer_depth_read`,
    /// `renderbuffer_texel_read`,
    /// `surface_depth_read`, `surface_samples_read` or `snapshot_keep`
    /// answered, and
    /// at most the bytes that call appended. The executor then runs the
    /// streams of a checkpoint (`crate::carry`).
    fn snapshot_source(&mut self, on: bool);
    /// Texture `texture` of `context` (2D) becomes a sibling of BO `bo`:
    /// its level 0 is the BO's storage, sampled with the texture's own
    /// parameters. Re-specifying or destroying the texture ends it.
    fn texture_from_bo(&mut self, context: u32, texture: u32, bo: u32) -> Result<(), i32>;
    /// Renderbuffer `renderbuffer` of `context` becomes a sibling of `bo`.
    fn renderbuffer_from_bo(&mut self, context: u32, renderbuffer: u32, bo: u32) -> Result<(), i32>;
    /// `context`'s object `image.object` makes the storage of device image
    /// `key` (stream version 19; `image.image` is the context's name for
    /// it, which the backend never needs): a texture's image of
    /// `image.face` and `image.level`, or a renderbuffer. A color
    /// renderbuffer's storage moves into a new texture of the same format,
    /// its pixels copied, and the renderbuffer becomes that texture's
    /// sibling; a depth or stencil one stays. The storage lives while the
    /// image, its source or any sibling holds it.
    fn image_create(&mut self, context: u32, key: u32, image: &ImageCreate) -> Result<(), i32>;
    /// Device image `key` lets go of its storage: no table or offer names
    /// it any more. Its source and siblings keep theirs.
    fn image_destroy(&mut self, key: u32);
    /// Texture `texture` of `context` (2D) becomes a sibling of image
    /// `key`, a 2D level 0 or a moved renderbuffer: it shares the image's
    /// texture, sampled with its own parameters (ruling G9).
    fn texture_from_image(&mut self, context: u32, texture: u32, key: u32) -> Result<(), i32>;
    /// Renderbuffer `renderbuffer` of `context` becomes a sibling of image
    /// `key`: attaching it attaches the image's storage.
    fn renderbuffer_from_image(&mut self, context: u32, renderbuffer: u32, key: u32) -> Result<(), i32>;
    /// Image source `texture` of `context` gets fresh storage with its
    /// parameters; its old storage stays with the image and the siblings,
    /// and is what each `texture_keep` that follows copies from. Also
    /// called, with no keeps, before a source is given zero storage as a
    /// sibling of a dead image or of a BO with no storage.
    fn texture_orphan(&mut self, context: u32, texture: u32) -> Result<(), i32>;
    /// Copy image (`keep.face`, `keep.level`) of `keep.desc` into the
    /// storage `texture_orphan` just gave `keep.texture`, from its old one.
    /// `keep.desc` is in WebGL 2's spelling, as a `TextureImage` reaches
    /// `texture_image`: the format the executor stores
    /// (`tex::executor_format`), its type (`tex::webgl_type`), and the
    /// internal format to give it (`tex::internal_format`).
    fn texture_keep(&mut self, context: u32, keep: &TextureKeep, internalformat: u32) -> Result<(), i32>;
    /// Upload a CPU scanout's `rect` (x, y, w, h, in pixels) straight from
    /// the group-backing extents `src` of its BO, whose plane starts at
    /// byte `offset` with rows `pitch` bytes apart, to the presenter's
    /// plane texture as `decode` says (slice 5 Task 8b, review I7). The
    /// shell reads the bytes itself, so they never pass through executor
    /// memory. A device-run call: a refusal faults the device.
    fn scanout_upload(&mut self, src: &[Extent], decode: ScanoutDecode, rect: [u32; 4], pitch: u32, offset: u32)
        -> Result<(), i32>;
    /// Upload a CPU cursor image of `width` x `height` premultiplied
    /// ARGB8888 pixels (rows tightly packed) from the extents `src`.
    fn cursor_upload(&mut self, src: &[Extent], width: u32, height: u32) -> Result<(), i32>;
    /// The color stage's LUT: 256 red entries, then green, then blue
    /// (`drm_color_lut` values), or none.
    fn gamma_upload(&mut self, lut: Option<&[u16]>) -> Result<(), i32>;
    /// Draw one frame into the display (the WebGL 2 backend's default
    /// framebuffer, every pixel of it) and take it for the sink in the
    /// same call; `Ok(true)` if a frame was taken.
    fn present(&mut self, present: &Present) -> Result<bool, i32>;

    /// Regression replays (slice 7 J8, `crate::replay`), test-only: the
    /// shell moves bytes, Rust decides which. Append `bytes` of executor
    /// memory to the capture.
    fn capture_write(&mut self, _bytes: &[u8]) {}
    /// Append the group backing's bytes at `extent` to the capture (zero
    /// bytes for any part outside the backing, so the capture's framing
    /// holds).
    fn capture_copy(&mut self, _extent: &Extent) {}
    /// A replay's backing of `bytes` zero bytes, which then stands for the
    /// memory group's (every extent a replay names is inside it).
    fn replay_backing(&mut self, _bytes: u64) -> Result<(), i32> {
        Err(-(Errno::ENOTSUP as i32))
    }
    /// Write `bytes` at `at` of the replay's backing.
    fn replay_poke(&mut self, _at: u64, _bytes: &[u8]) -> Result<(), i32> {
        Err(-(Errno::ENOTSUP as i32))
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
        rgb: bool,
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
        type_: u32,
        dst: ReadTarget,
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
    TexImage3d {
        context: u32,
        image: TexImage,
        src: Option<Vec<Extent>>,
    },
    TexSubImage3d {
        context: u32,
        image: TexSubImage,
        src: Vec<Extent>,
    },
    TexSubImage3dBytes {
        context: u32,
        image: TexSubImage,
        src: Vec<u8>,
    },
    DepthStencilSubImage {
        context: u32,
        region: DepthStencilRegion,
        depth: Vec<f32>,
        stencil: Vec<u8>,
    },
    TexCopySub3d {
        context: u32,
        copy: TexCopySub,
    },
    TexSubImageFromBuffer {
        context: u32,
        upload: TexSubImageFromBuffer,
    },
    TexStorage {
        context: u32,
        storage: TexStorage,
    },
    TextureParam {
        context: u32,
        texture: u32,
        pname: u32,
        value: u32,
    },
    TextureParamF {
        context: u32,
        texture: u32,
        pname: u32,
        value: f32,
    },
    GenerateMipmap {
        context: u32,
        texture: u32,
    },
    CreateBuffer {
        context: u32,
        buffer: u32,
        twin: Twin,
    },
    DestroyBuffer {
        context: u32,
        buffer: u32,
        twin: Twin,
    },
    BufferData {
        context: u32,
        buffer: u32,
        twin: Twin,
        size: u32,
        usage: u32,
        src: Option<Vec<Extent>>,
    },
    BufferSubData {
        context: u32,
        buffer: u32,
        twin: Twin,
        offset: u32,
        src: Vec<Extent>,
    },
    SeedBuffer {
        context: u32,
        buffer: u32,
        from: Twin,
        size: u32,
        usage: u32,
    },
    ReadBuffer {
        context: u32,
        buffer: u32,
        twin: Twin,
        offset: u32,
        dst: ReadTarget,
    },
    CopyBuffer {
        context: u32,
        twin: Twin,
        read: u32,
        write: u32,
        read_offset: u32,
        write_offset: u32,
        size: u32,
    },
    ReadPixelsToBuffer {
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        buffer: u32,
        offset: u32,
    },
    CreateProgram {
        context: u32,
        program: u32,
        vertex: Vec<Extent>,
        fragment: Vec<Extent>,
        attributes: Vec<(u32, alloc::string::String)>,
        uniforms: Vec<(u32, alloc::string::String)>,
        varyings: Vec<alloc::string::String>,
        mode: u32,
        blocks: Vec<alloc::string::String>,
    },
    DestroyProgram {
        context: u32,
        program: u32,
    },
    UseProgram {
        context: u32,
        program: u32,
    },
    Uniform {
        context: u32,
        program: u32,
        location: u32,
        count: u32,
        type_: u32,
        values: Vec<u32>,
    },
    AttribPointer {
        context: u32,
        pointer: AttribPointer,
    },
    UniformBuffer {
        context: u32,
        index: u32,
        buffer: u32,
        offset: u32,
        size: u32,
    },
    AttribEnable {
        context: u32,
        index: u32,
        enabled: bool,
    },
    AttribCurrent {
        context: u32,
        index: u32,
        value: [f32; 4],
    },
    DrawState {
        context: u32,
        state: DrawState,
    },
    TextureBind {
        context: u32,
        unit: u32,
        target: u32,
        texture: u32,
    },
    TextureBindBlack {
        context: u32,
        unit: u32,
        target: u32,
        kind: u32,
    },
    CreateSampler {
        context: u32,
        sampler: u32,
    },
    DestroySampler {
        context: u32,
        sampler: u32,
    },
    SamplerParam {
        context: u32,
        sampler: u32,
        pname: u32,
        value: u32,
    },
    SamplerParamF {
        context: u32,
        sampler: u32,
        pname: u32,
        value: f32,
    },
    SamplerBind {
        context: u32,
        unit: u32,
        sampler: u32,
    },
    Draw {
        context: u32,
        mode: u32,
        first: u32,
        count: u32,
    },
    DrawIndexed {
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
    },
    AttribIPointer {
        context: u32,
        pointer: AttribIPointer,
    },
    AttribCurrentI {
        context: u32,
        index: u32,
        unsigned: bool,
        value: [u32; 4],
    },
    AttribDivisor {
        context: u32,
        index: u32,
        divisor: u32,
    },
    DrawInstanced {
        context: u32,
        mode: u32,
        first: u32,
        count: u32,
        instances: u32,
    },
    DrawIndexedInstanced {
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        instances: u32,
    },
    FeedbackRange {
        context: u32,
        index: u32,
        buffer: u32,
        offset: u32,
        size: u32,
    },
    FeedbackDraw {
        context: u32,
        mode: u32,
        first: u32,
        count: u32,
        instances: u32,
        discard: bool,
    },
    AttribDetach {
        context: u32,
        index: u32,
    },
    QueryBegin {
        context: u32,
        segment: u32,
        target: u32,
    },
    QueryEnd {
        context: u32,
        target: u32,
    },
    QueryResult {
        context: u32,
        segment: u32,
    },
    QueryDelete {
        context: u32,
        segment: u32,
    },
    PostReadback {
        context: u32,
        dst: ReadTarget,
        bytes: Vec<u8>,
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
    FramebufferAttachLayer {
        context: u32,
        attach: FramebufferAttachLayer,
    },
    FramebufferBuffers {
        context: u32,
        framebuffer: u32,
        draw: u32,
        read: u32,
    },
    ClearBuffer {
        context: u32,
        clear: ClearBuffer,
    },
    BlitFramebuffer {
        context: u32,
        blit: BlitFramebuffer,
    },
    InvalidateFramebuffer {
        context: u32,
        invalidate: InvalidateFramebuffer,
    },
    RenderbufferStorageMultisample {
        context: u32,
        storage: RenderbufferStorageMultisample,
    },
    FramebufferColor {
        context: u32,
        framebuffer: u32,
        size: [i32; 2],
        src: Vec<Extent>,
    },
    FramebufferDepthStencil {
        context: u32,
        framebuffer: u32,
        rect: [i32; 4],
        depth: Option<Vec<f32>>,
        stencil: Option<Vec<u8>>,
    },
    BindFramebuffer {
        context: u32,
        framebuffer: u32,
    },
    SnapshotRelease,
    SnapshotSource {
        on: bool,
    },
    SurfaceRead {
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
    },
    StoreRead {
        context: u32,
        buffer: u32,
        twin: Twin,
        size: u32,
    },
    TextureRead {
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        layer: i32,
        width: u32,
        height: u32,
        texels: (u32, u32),
    },
    TextureDepthRead {
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        width: u32,
        height: u32,
        internalformat: u32,
        texels: (u32, u32),
    },
    RenderbufferRead {
        context: u32,
        renderbuffer: u32,
        width: u32,
        height: u32,
        internalformat: u32,
        samples: i32,
    },
    RenderbufferTexelRead {
        context: u32,
        renderbuffer: u32,
        width: u32,
        height: u32,
        texels: (u32, u32),
    },
    RenderbufferDepthRead {
        context: u32,
        renderbuffer: u32,
        width: u32,
        height: u32,
        internalformat: u32,
        samples: i32,
        texels: (u32, u32),
    },
    SurfaceDepthRead {
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        internalformat: u32,
        samples: i32,
        texels: (u32, u32),
    },
    SurfaceSamplesRead {
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
    },
    SourceRead {
        context: u32,
        program: u32,
        fragment: bool,
    },
    UniformRead {
        context: u32,
        program: u32,
        location: u32,
        type_: u32,
    },
    BoRead {
        bo: u32,
        width: u32,
        height: u32,
    },
    BoFill {
        bo: u32,
        width: u32,
        height: u32,
        rgb_only: bool,
        at: u32,
    },
    BoCreate {
        bo: u32,
        width: u32,
        height: u32,
        rgb_only: bool,
    },
    BoDestroy {
        bo: u32,
    },
    SurfaceBo {
        context: u32,
        surface: u32,
        anchor: u32,
        width: u32,
        height: u32,
        rgb_only: bool,
        depth_bits: u8,
        stencil_bits: u8,
        samples: u8,
    },
    SurfaceResolve {
        context: u32,
        surface: u32,
    },
    SurfaceColor {
        context: u32,
        surface: u32,
        bo: Option<u32>,
    },
    ZeroBo {
        bo: u32,
    },
    TextureFromBo {
        context: u32,
        texture: u32,
        bo: u32,
    },
    ScanoutUpload {
        extents: Vec<Extent>,
        decode: ScanoutDecode,
        rect: [u32; 4],
        pitch: u32,
        offset: u32,
    },
    CursorUpload {
        extents: Vec<Extent>,
        width: u32,
        height: u32,
    },
    GammaUpload {
        lut: Option<Vec<u16>>,
    },
    Present(Present),
    RenderbufferFromBo {
        context: u32,
        renderbuffer: u32,
        bo: u32,
    },
    ImageCreate {
        context: u32,
        key: u32,
        image: ImageCreate,
    },
    ImageDestroy {
        key: u32,
    },
    TextureFromImage {
        context: u32,
        texture: u32,
        key: u32,
    },
    RenderbufferFromImage {
        context: u32,
        renderbuffer: u32,
        key: u32,
    },
    TextureOrphan {
        context: u32,
        texture: u32,
    },
    TextureKeep {
        context: u32,
        keep: TextureKeep,
        internalformat: u32,
    },
}

/// Records every call so native tests can assert the exact sequence the
/// executor issues. `lost`, `create_context_result`,
/// `create_surface_result`, `texture_param_result`, `buffer_data_result`,
/// `seed_result`, `clear_result` and `blit_result` let a test model a lost
/// device, a refused context, a failing allocation, a refused parameter, a
/// refused upload, a refused seed, a refused clear and an image that cannot
/// be a blit target.
/// `read_rgba8` writes the pixel `read_pixel(x, y)` at each target
/// position. Fences are counted (`fences_inserted`, `fences_deleted`), not
/// recorded as calls, so call sequences stay those of the commands; they
/// signal at once unless `hold_fences(true)`, report `-EIO` once `lost`,
/// and `fence_insert_result` makes insertion fail with that errno. Its renderer meets every required
/// limit exactly, OpenGL ES 3.0's (`REQUIRED_LIMITS_ES3`) included, unless
/// `parameters` overrides a value; parameter queries are counted, not
/// recorded as calls.
#[derive(Debug)]
pub struct RecordingBackend {
    pub calls: Vec<Call>,
    pub lost: bool,
    pub create_context_result: Result<(), i32>,
    pub create_surface_result: Result<(), i32>,
    pub texture_param_result: Result<(), i32>,
    pub buffer_data_result: Result<(), i32>,
    pub seed_result: Result<(), i32>,
    pub clear_result: Result<(), i32>,
    pub draw_result: Result<(), i32>,
    pub blit_result: Result<(), i32>,
    /// What `depth_stencil_sub_image` answers (after recording the call).
    pub depth_stencil_result: Result<(), i32>,
    pub read_pixel: fn(i32, i32) -> [u8; 4],
    pub create_program_result: Result<(), i32>,
    pub uniform_result: Result<(), i32>,
    /// What `bo_create` answers (after recording the call).
    pub bo_create_result: Result<(), i32>,
    /// The snapshot bytes: what `bo_read`, `surface_read`, `store_read`
    /// (zeros, as the renderer's contents are not modelled), `source_read`
    /// (one byte, `v` or `f`) and `snapshot_keep` appended, or what a test
    /// started the backend with.
    pub snapshot: Vec<u8>,
    /// `snapshot_source` is on: `read_guest` reads `snapshot`.
    pub from_snapshot: bool,
    /// What `zero_bo` answers (after recording the call).
    pub zero_bo_result: Result<(), i32>,
    /// What `present` answers (after recording the call).
    pub present_result: Result<bool, i32>,
    /// `create_program` marks the renderer lost.
    pub lose_on_create_program: bool,
    /// The memory group's backing as `read_guest` reads it, from offset 0.
    pub guest: Vec<u8>,
    /// `((pname, index), value)` answers that replace the default.
    pub parameters: Vec<((u32, u32), f64)>,
    pub parameter_queries: usize,
    /// Extensions the renderer lacks; every other name is enabled.
    pub missing_extensions: Vec<&'static str>,
    /// Each name `extension` was asked for, in order.
    pub extensions_enabled: Vec<alloc::string::String>,
    pub fences_inserted: usize,
    pub fences_deleted: usize,
    pub fence_insert_result: Option<i32>,
    hold_fences: bool,
    /// Scripted GL refusals (ruling G4): for each recorded call it is
    /// given, the error flag that call leaves pending, if any. A call that
    /// raises one still succeeds, as a WebGL call does, unless
    /// `check_each_call` is set; `check` drains the flags.
    pub raise_on: Option<fn(&Call) -> Option<u32>>,
    /// The flag `fence_insert` and `fence_status` leave pending, if any
    /// (device work, review I1).
    pub fence_flag: Option<u32>,
    /// `GpuWorkerInit.checkEachCall`: a call that raises a flag fails with
    /// `-EPROTO`, and its flag stays for the next `check`.
    pub check_each_call: bool,
    /// The flags no `check` has drained yet, oldest first.
    pub flags: Vec<u32>,
    /// `calls.len()` at each `check`, `release_bindings` and device-work
    /// marker, so tests can order them against the calls.
    pub checks: Vec<usize>,
    pub releases: Vec<usize>,
    /// Each `run_checked` answer, with `calls.len()` when it came.
    pub checked: Vec<(usize, bool)>,
    pub diags: Vec<alloc::string::String>,
    /// What `capture_write` and `capture_copy` appended (from `guest`).
    pub capture: Vec<u8>,
    /// What `query_result` answers for a segment: the last answer listed
    /// for it, else `query_default`.
    pub query_answers: Vec<(u32, i32)>,
    pub query_default: i32,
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
            seed_result: Ok(()),
            clear_result: Ok(()),
            draw_result: Ok(()),
            blit_result: Ok(()),
            depth_stencil_result: Ok(()),
            read_pixel: |x, y| [x as u8, y as u8, 0x40, 0xff],
            create_program_result: Ok(()),
            uniform_result: Ok(()),
            bo_create_result: Ok(()),
            snapshot: Vec::new(),
            from_snapshot: false,
            zero_bo_result: Ok(()),
            present_result: Ok(true),
            lose_on_create_program: false,
            guest: Vec::new(),
            parameters: Vec::new(),
            parameter_queries: 0,
            missing_extensions: Vec::new(),
            extensions_enabled: Vec::new(),
            fences_inserted: 0,
            fences_deleted: 0,
            fence_insert_result: None,
            hold_fences: false,
            raise_on: None,
            fence_flag: None,
            check_each_call: false,
            flags: Vec::new(),
            checks: Vec::new(),
            releases: Vec::new(),
            checked: Vec::new(),
            diags: Vec::new(),
            capture: Vec::new(),
            query_answers: Vec::new(),
            query_default: QUERY_NONE,
        }
    }

    /// Record one call, and raise the flag `raise_on` scripts for it:
    /// `-EPROTO` when `check_each_call` reports it at once.
    fn record(&mut self, call: Call) -> Result<(), i32> {
        let flag = self.raise_on.and_then(|raise| raise(&call));
        self.calls.push(call);
        match flag {
            Some(flag) => {
                self.flags.push(flag);
                if self.check_each_call { Err(-(Errno::EPROTO as i32)) } else { Ok(()) }
            }
            None => Ok(()),
        }
    }

    /// While held, every fence reports pending; releasing signals them all.
    pub fn hold_fences(&mut self, hold: bool) {
        self.hold_fences = hold;
    }
}

impl Default for RecordingBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl Backend for RecordingBackend {
    fn capture_write(&mut self, bytes: &[u8]) {
        self.capture.extend_from_slice(bytes);
    }
    fn capture_copy(&mut self, e: &Extent) {
        let start = self.capture.len();
        self.capture.resize(start + e.len as usize, 0);
        let from = (e.offset as usize).min(self.guest.len());
        let to = (e.offset as usize + e.len as usize).min(self.guest.len());
        self.capture[start..start + (to - from)].copy_from_slice(&self.guest[from..to]);
    }
    fn replay_backing(&mut self, bytes: u64) -> Result<(), i32> {
        self.guest = alloc::vec![0; usize::try_from(bytes).map_err(|_| -(Errno::ENOMEM as i32))?];
        Ok(())
    }
    fn replay_poke(&mut self, at: u64, bytes: &[u8]) -> Result<(), i32> {
        let at = at as usize;
        self.guest.get_mut(at..at + bytes.len()).ok_or(-(Errno::EFAULT as i32))?.copy_from_slice(bytes);
        Ok(())
    }
    fn create_context(&mut self, context: u32) -> Result<(), i32> {
        self.record(Call::CreateContext { context })?;
        self.create_context_result
    }
    fn destroy_context(&mut self, context: u32) {
        let _ = self.record(Call::DestroyContext { context });
    }
    fn create_surface(
        &mut self,
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
        rgb: bool,
    ) -> Result<(), i32> {
        self.record(Call::CreateSurface {
            context,
            surface,
            width,
            height,
            depth_bits,
            stencil_bits,
            rgb,
        })?;
        self.create_surface_result
    }
    fn destroy_surface(&mut self, context: u32, surface: u32) {
        let _ = self.record(Call::DestroySurface { context, surface });
    }
    fn bind_surface(&mut self, context: u32, surface: u32) {
        let _ = self.record(Call::BindSurface { context, surface });
    }
    fn viewport(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        let _ = self.record(Call::Viewport {
            context,
            x,
            y,
            w,
            h,
        });
    }
    fn clear_color(&mut self, context: u32, rgba: [f32; 4]) {
        let _ = self.record(Call::ClearColor { context, rgba });
    }
    fn scissor(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        let _ = self.record(Call::Scissor {
            context,
            x,
            y,
            w,
            h,
        });
    }
    fn set_enabled(&mut self, context: u32, cap: u32, on: bool) {
        let _ = self.record(Call::SetEnabled { context, cap, on });
    }
    fn color_mask(&mut self, context: u32, rgba: [bool; 4]) {
        let _ = self.record(Call::ColorMask { context, rgba });
    }
    fn depth_mask(&mut self, context: u32, on: bool) {
        let _ = self.record(Call::DepthMask { context, on });
    }
    fn stencil_mask(&mut self, context: u32, front: u32, back: u32) {
        let _ = self.record(Call::StencilMask {
            context,
            front,
            back,
        });
    }
    fn clear_depth(&mut self, context: u32, depth: f32) {
        let _ = self.record(Call::ClearDepth { context, depth });
    }
    fn clear_stencil(&mut self, context: u32, stencil: i32) {
        let _ = self.record(Call::ClearStencil { context, stencil });
    }
    fn clear(&mut self, context: u32, mask: u32) -> Result<(), i32> {
        self.record(Call::Clear { context, mask })?;
        self.clear_result
    }
    fn read_pixels(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        dst: ReadTarget,
    ) -> Result<(), i32> {
        self.record(Call::ReadPixels {
            context,
            x,
            y,
            w,
            h,
            type_,
            dst,
        })?;
        Ok(())
    }
    fn create_texture(&mut self, context: u32, texture: u32, target: u32) -> Result<(), i32> {
        self.record(Call::CreateTexture { context, texture, target })?;
        Ok(())
    }
    fn destroy_texture(&mut self, context: u32, texture: u32) {
        let _ = self.record(Call::DestroyTexture { context, texture });
    }
    fn texture_image(&mut self, context: u32, image: &TextureImage, src: Option<&[Extent]>) -> Result<(), i32> {
        self.record(Call::TextureImage { context, image: *image, src: src.map(<[Extent]>::to_vec) })?;
        Ok(())
    }
    fn texture_sub_image(&mut self, context: u32, image: &TextureSubImage, src: &[Extent]) -> Result<(), i32> {
        self.record(Call::TextureSubImage { context, image: *image, src: src.to_vec() })?;
        Ok(())
    }
    fn texture_copy(&mut self, context: u32, copy: &TextureCopy) -> Result<(), i32> {
        self.record(Call::TextureCopy { context, copy: *copy })?;
        Ok(())
    }
    fn texture_copy_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32> {
        self.record(Call::TextureCopySub { context, copy: *copy })?;
        Ok(())
    }
    fn texture_blit_sub(&mut self, context: u32, copy: &TextureCopySub) -> Result<(), i32> {
        self.record(Call::TextureBlitSub { context, copy: *copy })?;
        self.blit_result
    }
    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32> {
        self.record(Call::ReadRgba8 { context, x, y, w, h })?;
        assert_eq!(out.len(), w as usize * h as usize * 4, "the executor hands exactly the read's bytes");
        for (i, px) in out.chunks_exact_mut(4).enumerate() {
            let (col, row) = ((i % w as usize) as i32, (i / w as usize) as i32);
            px.copy_from_slice(&(self.read_pixel)(x + col, y + row));
        }
        Ok(())
    }
    fn texture_sub_image_bytes(&mut self, context: u32, image: &TextureSubImage, src: &[u8]) -> Result<(), i32> {
        self.record(Call::TextureSubImageBytes { context, image: *image, src: src.to_vec() })?;
        Ok(())
    }
    fn tex_image_3d(&mut self, context: u32, image: &TexImage, src: Option<&[Extent]>) -> Result<(), i32> {
        self.record(Call::TexImage3d { context, image: *image, src: src.map(<[Extent]>::to_vec) })?;
        Ok(())
    }
    fn tex_sub_image_3d(&mut self, context: u32, image: &TexSubImage, src: &[Extent]) -> Result<(), i32> {
        self.record(Call::TexSubImage3d { context, image: *image, src: src.to_vec() })?;
        Ok(())
    }
    fn depth_stencil_sub_image(&mut self, context: u32, region: &DepthStencilRegion, depth: &[f32], stencil: &[u8])
        -> Result<(), i32> {
        self.record(Call::DepthStencilSubImage {
            context,
            region: *region,
            depth: depth.to_vec(),
            stencil: stencil.to_vec(),
        })?;
        self.depth_stencil_result
    }
    fn tex_sub_image_3d_bytes(&mut self, context: u32, image: &TexSubImage, src: &[u8]) -> Result<(), i32> {
        self.record(Call::TexSubImage3dBytes { context, image: *image, src: src.to_vec() })?;
        Ok(())
    }
    fn tex_copy_sub_3d(&mut self, context: u32, copy: &TexCopySub) -> Result<(), i32> {
        self.record(Call::TexCopySub3d { context, copy: *copy })?;
        Ok(())
    }
    fn tex_sub_image_from_buffer(&mut self, context: u32, upload: &TexSubImageFromBuffer) -> Result<(), i32> {
        self.record(Call::TexSubImageFromBuffer { context, upload: *upload })?;
        Ok(())
    }
    fn tex_storage(&mut self, context: u32, storage: &TexStorage) -> Result<(), i32> {
        self.record(Call::TexStorage { context, storage: *storage })?;
        Ok(())
    }
    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32> {
        self.record(Call::TextureParam { context, texture, pname, value })?;
        self.texture_param_result
    }
    fn texture_param_f(&mut self, context: u32, texture: u32, pname: u32, value: f32) -> Result<(), i32> {
        self.record(Call::TextureParamF { context, texture, pname, value })?;
        self.texture_param_result
    }
    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        self.record(Call::GenerateMipmap { context, texture })?;
        Ok(())
    }
    fn create_buffer(&mut self, context: u32, buffer: u32, twin: Twin) -> Result<(), i32> {
        self.record(Call::CreateBuffer { context, buffer, twin })?;
        Ok(())
    }
    fn destroy_buffer(&mut self, context: u32, buffer: u32, twin: Twin) {
        let _ = self.record(Call::DestroyBuffer { context, buffer, twin });
    }
    fn buffer_data(&mut self, context: u32, buffer: u32, twin: Twin, size: u32, usage: u32, src: Option<&[Extent]>)
        -> Result<(), i32> {
        self.record(Call::BufferData { context, buffer, twin, size, usage, src: src.map(<[Extent]>::to_vec) })?;
        self.buffer_data_result
    }
    fn buffer_sub_data(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, src: &[Extent]) -> Result<(), i32> {
        self.record(Call::BufferSubData { context, buffer, twin, offset, src: src.to_vec() })?;
        Ok(())
    }
    fn seed_buffer(&mut self, context: u32, buffer: u32, from: Twin, size: u32, usage: u32) -> Result<(), i32> {
        self.record(Call::SeedBuffer { context, buffer, from, size, usage })?;
        self.seed_result
    }
    fn read_buffer(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, dst: ReadTarget) -> Result<(), i32> {
        self.record(Call::ReadBuffer { context, buffer, twin, offset, dst })?;
        Ok(())
    }
    fn copy_buffer(
        &mut self,
        context: u32,
        twin: Twin,
        read: u32,
        write: u32,
        read_offset: u32,
        write_offset: u32,
        size: u32,
    ) -> Result<(), i32> {
        self.record(Call::CopyBuffer { context, twin, read, write, read_offset, write_offset, size })?;
        Ok(())
    }
    fn read_pixels_to_buffer(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        buffer: u32,
        offset: u32,
    ) -> Result<(), i32> {
        self.record(Call::ReadPixelsToBuffer { context, x, y, w, h, type_, buffer, offset })?;
        Ok(())
    }
    fn read_guest(&mut self, src: &[Extent], out: &mut [u8]) -> Result<(), i32> {
        let mut at = 0;
        let from = if self.from_snapshot { &self.snapshot } else { &self.guest };
        for e in src {
            let start = e.offset as usize;
            let bytes = from.get(start..start + e.len as usize).ok_or(-(Errno::EFAULT as i32))?;
            out[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        }
        Ok(())
    }
    fn create_program(&mut self, context: u32, program: u32, p: &ProgramSource<'_>) -> Result<(), i32> {
        let owned = |pairs: &[(u32, &str)]| pairs.iter().map(|&(l, n)| (l, alloc::string::String::from(n))).collect();
        self.record(Call::CreateProgram {
            context,
            program,
            vertex: p.vertex.to_vec(),
            fragment: p.fragment.to_vec(),
            attributes: owned(p.attributes),
            uniforms: owned(p.uniforms),
            varyings: p.varyings.iter().map(|&n| alloc::string::String::from(n)).collect(),
            mode: p.mode,
            blocks: p.blocks.iter().map(|&n| alloc::string::String::from(n)).collect(),
        })?;
        if self.lose_on_create_program {
            self.lost = true;
        }
        self.create_program_result
    }
    fn destroy_program(&mut self, context: u32, program: u32) {
        let _ = self.record(Call::DestroyProgram { context, program });
    }
    fn use_program(&mut self, context: u32, program: u32) {
        let _ = self.record(Call::UseProgram { context, program });
    }
    fn uniform(&mut self, context: u32, program: u32, location: u32, type_: u32, count: u32, values: &[u32]) -> Result<(), i32> {
        self.record(Call::Uniform { context, program, location, count, type_, values: values.to_vec() })?;
        self.uniform_result
    }
    fn uniform_buffer(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        self.record(Call::UniformBuffer { context, index, buffer, offset, size })?;
        Ok(())
    }
    fn attrib_pointer(&mut self, context: u32, pointer: &AttribPointer) -> Result<(), i32> {
        self.record(Call::AttribPointer { context, pointer: *pointer })?;
        Ok(())
    }
    fn attrib_enable(&mut self, context: u32, index: u32, enabled: bool) {
        let _ = self.record(Call::AttribEnable { context, index, enabled });
    }
    fn attrib_current(&mut self, context: u32, index: u32, value: [f32; 4]) {
        let _ = self.record(Call::AttribCurrent { context, index, value });
    }
    fn draw_state(&mut self, context: u32, state: &DrawState) {
        let _ = self.record(Call::DrawState { context, state: *state });
    }
    fn texture_bind(&mut self, context: u32, unit: u32, target: u32, texture: u32) {
        let _ = self.record(Call::TextureBind { context, unit, target, texture });
    }
    fn texture_bind_black(&mut self, context: u32, unit: u32, target: u32, kind: u32) {
        let _ = self.record(Call::TextureBindBlack { context, unit, target, kind });
    }
    fn create_sampler(&mut self, context: u32, sampler: u32) -> Result<(), i32> {
        self.record(Call::CreateSampler { context, sampler })?;
        Ok(())
    }
    fn destroy_sampler(&mut self, context: u32, sampler: u32) {
        let _ = self.record(Call::DestroySampler { context, sampler });
    }
    fn sampler_param(&mut self, context: u32, sampler: u32, pname: u32, value: u32) -> Result<(), i32> {
        self.record(Call::SamplerParam { context, sampler, pname, value })?;
        Ok(())
    }
    fn sampler_param_f(&mut self, context: u32, sampler: u32, pname: u32, value: f32) -> Result<(), i32> {
        self.record(Call::SamplerParamF { context, sampler, pname, value })?;
        Ok(())
    }
    fn sampler_bind(&mut self, context: u32, unit: u32, sampler: u32) {
        let _ = self.record(Call::SamplerBind { context, unit, sampler });
    }
    fn draw(&mut self, context: u32, mode: u32, first: u32, count: u32) -> Result<(), i32> {
        self.record(Call::Draw { context, mode, first, count })?;
        self.draw_result
    }
    fn draw_indexed(&mut self, context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32) -> Result<(), i32> {
        self.record(Call::DrawIndexed { context, mode, count, type_, buffer, offset })?;
        self.draw_result
    }
    fn attrib_i_pointer(&mut self, context: u32, pointer: &AttribIPointer) -> Result<(), i32> {
        self.record(Call::AttribIPointer { context, pointer: *pointer })?;
        Ok(())
    }
    fn attrib_current_i(&mut self, context: u32, index: u32, unsigned: bool, value: [u32; 4]) {
        let _ = self.record(Call::AttribCurrentI { context, index, unsigned, value });
    }
    fn attrib_divisor(&mut self, context: u32, index: u32, divisor: u32) {
        let _ = self.record(Call::AttribDivisor { context, index, divisor });
    }
    fn draw_instanced(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32) -> Result<(), i32> {
        self.record(Call::DrawInstanced { context, mode, first, count, instances })?;
        self.draw_result
    }
    fn feedback_range(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        self.record(Call::FeedbackRange { context, index, buffer, offset, size })?;
        Ok(())
    }
    fn feedback_draw(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: bool)
        -> Result<(), i32> {
        self.record(Call::FeedbackDraw { context, mode, first, count, instances, discard })?;
        self.draw_result
    }
    fn attrib_detach(&mut self, context: u32, index: u32) {
        let _ = self.record(Call::AttribDetach { context, index });
    }
    fn query_begin(&mut self, context: u32, segment: u32, target: u32) -> Result<(), i32> {
        self.record(Call::QueryBegin { context, segment, target })
    }
    fn query_end(&mut self, context: u32, target: u32) {
        let _ = self.record(Call::QueryEnd { context, target });
    }
    fn query_result(&mut self, context: u32, segment: u32) -> i32 {
        let _ = self.record(Call::QueryResult { context, segment });
        if self.lost {
            return -(Errno::EIO as i32);
        }
        self.query_answers.iter().rev().find(|(s, _)| *s == segment).map_or(self.query_default, |&(_, a)| a)
    }
    fn query_delete(&mut self, context: u32, segment: u32) {
        let _ = self.record(Call::QueryDelete { context, segment });
    }
    fn post_readback(&mut self, context: u32, dst: ReadTarget, bytes: &[u8]) -> Result<(), i32> {
        self.record(Call::PostReadback { context, dst, bytes: bytes.to_vec() })
    }
    fn draw_indexed_instanced(
        &mut self,
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        instances: u32,
    ) -> Result<(), i32> {
        self.record(Call::DrawIndexedInstanced { context, mode, count, type_, buffer, offset, instances })?;
        self.draw_result
    }
    fn create_renderbuffer(&mut self, context: u32, renderbuffer: u32) -> Result<(), i32> {
        self.record(Call::CreateRenderbuffer { context, renderbuffer })?;
        Ok(())
    }
    fn destroy_renderbuffer(&mut self, context: u32, renderbuffer: u32) {
        let _ = self.record(Call::DestroyRenderbuffer { context, renderbuffer });
    }
    fn renderbuffer_storage(&mut self, context: u32, renderbuffer: u32, internalformat: u32, width: i32, height: i32)
        -> Result<(), i32> {
        self.record(Call::RenderbufferStorage { context, renderbuffer, internalformat, width, height })?;
        Ok(())
    }
    fn create_framebuffer(&mut self, context: u32, framebuffer: u32) -> Result<(), i32> {
        self.record(Call::CreateFramebuffer { context, framebuffer })?;
        Ok(())
    }
    fn destroy_framebuffer(&mut self, context: u32, framebuffer: u32) {
        let _ = self.record(Call::DestroyFramebuffer { context, framebuffer });
    }
    fn framebuffer_attach(&mut self, context: u32, attach: &FramebufferAttach) -> Result<(), i32> {
        self.record(Call::FramebufferAttach { context, attach: *attach })?;
        Ok(())
    }
    fn framebuffer_attach_layer(&mut self, context: u32, attach: &FramebufferAttachLayer) -> Result<(), i32> {
        self.record(Call::FramebufferAttachLayer { context, attach: *attach })?;
        Ok(())
    }
    fn framebuffer_buffers(&mut self, context: u32, framebuffer: u32, draw: u32, read: u32) -> Result<(), i32> {
        self.record(Call::FramebufferBuffers { context, framebuffer, draw, read })?;
        Ok(())
    }
    fn clear_buffer(&mut self, context: u32, clear: &ClearBuffer) -> Result<(), i32> {
        self.record(Call::ClearBuffer { context, clear: *clear })?;
        self.clear_result
    }
    fn blit_framebuffer(&mut self, context: u32, blit: &BlitFramebuffer) -> Result<(), i32> {
        self.record(Call::BlitFramebuffer { context, blit: *blit })?;
        Ok(())
    }
    fn framebuffer_color(&mut self, context: u32, framebuffer: u32, size: [i32; 2], src: &[Extent]) -> Result<(), i32> {
        self.record(Call::FramebufferColor { context, framebuffer, size, src: src.to_vec() })?;
        Ok(())
    }
    fn framebuffer_depth_stencil(&mut self, context: u32, framebuffer: u32, rect: [i32; 4], depth: Option<&[f32]>,
        stencil: Option<&[u8]>) -> Result<(), i32> {
        let (depth, stencil) = (depth.map(<[f32]>::to_vec), stencil.map(<[u8]>::to_vec));
        self.record(Call::FramebufferDepthStencil { context, framebuffer, rect, depth, stencil })?;
        Ok(())
    }
    fn invalidate_framebuffer(&mut self, context: u32, invalidate: &InvalidateFramebuffer) -> Result<(), i32> {
        self.record(Call::InvalidateFramebuffer { context, invalidate: *invalidate })?;
        Ok(())
    }
    fn renderbuffer_storage_multisample(&mut self, context: u32, storage: &RenderbufferStorageMultisample)
        -> Result<(), i32> {
        self.record(Call::RenderbufferStorageMultisample { context, storage: *storage })?;
        Ok(())
    }
    fn bind_framebuffer(&mut self, context: u32, framebuffer: u32) {
        let _ = self.record(Call::BindFramebuffer { context, framebuffer });
    }
    fn is_lost(&self) -> bool {
        self.lost
    }
    fn bo_create(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<(), i32> {
        self.record(Call::BoCreate { bo, width, height, rgb_only })?;
        self.bo_create_result
    }
    fn bo_destroy(&mut self, bo: u32) {
        let _ = self.record(Call::BoDestroy { bo });
    }
    fn bo_read(&mut self, bo: u32, width: u32, height: u32) -> Result<Option<u32>, i32> {
        self.record(Call::BoRead { bo, width, height })?;
        self.snapshot_keep(&alloc::vec![0; (width * height * 4) as usize]).map(Some)
    }
    fn surface_read(&mut self, context: u32, surface: u32, width: u32, height: u32) -> Result<u32, i32> {
        self.record(Call::SurfaceRead { context, surface, width, height })?;
        self.snapshot_keep(&alloc::vec![0; (width * height * 4) as usize])
    }
    fn store_read(&mut self, context: u32, buffer: u32, twin: Twin, size: u32) -> Result<u32, i32> {
        self.record(Call::StoreRead { context, buffer, twin, size })?;
        self.snapshot_keep(&alloc::vec![0; size as usize])
    }
    fn source_read(&mut self, context: u32, program: u32, fragment: bool) -> Result<(u32, u32), i32> {
        self.record(Call::SourceRead { context, program, fragment })?;
        Ok((self.snapshot_keep(if fragment { b"f" } else { b"v" })?, 1))
    }
    /// Each word is the location: the renderer's values are not modelled.
    fn uniform_read(&mut self, context: u32, program: u32, location: u32, type_: u32, out: &mut [u32]) -> Result<bool, i32> {
        self.record(Call::UniformRead { context, program, location, type_ })?;
        out.fill(location);
        Ok(true)
    }
    fn texture_read(&mut self, context: u32, texture: u32, face: u32, level: i32, layer: i32, size: [u32; 2],
        texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::TextureRead { context, texture, face, level, layer, width, height, texels })?;
        let texel = kgpu_stream::tex::bytes_per_pixel(texels.0, texels.1)
            .or_else(|| kgpu_stream::tex::es3_pair_bytes(texels.0, texels.1))
            .ok_or(-(Errno::EINVAL as i32))?;
        self.snapshot_keep(&alloc::vec![0; (width * height * texel) as usize])
    }
    fn texture_depth_read(&mut self, context: u32, texture: u32, face: u32, level: i32, size: [u32; 2],
        internalformat: u32, texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::TextureDepthRead { context, texture, face, level, width, height, internalformat, texels })?;
        let (format, type_) = texels;
        let texel = kgpu_stream::tex::es3_pixel_bytes(internalformat, format, type_).ok_or(-(Errno::EINVAL as i32))?;
        self.snapshot_keep(&alloc::vec![0; (width * height * texel) as usize])
    }
    fn renderbuffer_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], internalformat: u32, samples: i32)
        -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::RenderbufferRead { context, renderbuffer, width, height, internalformat, samples })?;
        self.snapshot_keep(&alloc::vec![0; (width * height * 4) as usize])
    }
    fn surface_samples_read(&mut self, context: u32, surface: u32, size: [u32; 2]) -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::SurfaceSamplesRead { context, surface, width, height })?;
        self.snapshot_keep(&alloc::vec![0; (width * height * 4) as usize])
    }
    fn renderbuffer_depth_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], internalformat: u32,
        samples: i32, texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::RenderbufferDepthRead { context, renderbuffer, width, height, internalformat, samples, texels })?;
        let texel = crate::depth_stencil::texel_bytes(texels.1);
        self.snapshot_keep(&alloc::vec![0; (width * height) as usize * texel])
    }
    fn renderbuffer_texel_read(&mut self, context: u32, renderbuffer: u32, size: [u32; 2], texels: (u32, u32))
        -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::RenderbufferTexelRead { context, renderbuffer, width, height, texels })?;
        let texel = kgpu_stream::tex::es3_pair_bytes(texels.0, texels.1).ok_or(-(Errno::EINVAL as i32))?;
        self.snapshot_keep(&alloc::vec![0; (width * height * texel) as usize])
    }
    fn surface_depth_read(&mut self, context: u32, surface: u32, size: [u32; 2], internalformat: u32, samples: i32,
        texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size;
        self.record(Call::SurfaceDepthRead { context, surface, width, height, internalformat, samples, texels })?;
        let (format, type_) = texels;
        let texel = kgpu_stream::tex::es3_pixel_bytes(internalformat, format, type_).ok_or(-(Errno::EINVAL as i32))?;
        self.snapshot_keep(&alloc::vec![0; (width * height * texel) as usize])
    }
    fn snapshot_keep(&mut self, bytes: &[u8]) -> Result<u32, i32> {
        let at = self.snapshot.len() as u32;
        self.snapshot.extend_from_slice(bytes);
        Ok(at)
    }
    fn snapshot_source(&mut self, on: bool) {
        let _ = self.record(Call::SnapshotSource { on });
        self.from_snapshot = on;
    }
    fn bo_fill(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool, at: u32) -> Result<(), i32> {
        self.record(Call::BoFill { bo, width, height, rgb_only, at })
    }
    fn snapshot_release(&mut self) {
        let _ = self.record(Call::SnapshotRelease);
    }
    fn surface_bo(&mut self, context: u32, surface: u32, anchor: u32, width: u32, height: u32, rgb_only: bool,
        depth_bits: u8, stencil_bits: u8, samples: u8) -> Result<(), i32> {
        self.record(Call::SurfaceBo { context, surface, anchor, width, height, rgb_only, depth_bits, stencil_bits, samples })
    }
    fn surface_resolve(&mut self, context: u32, surface: u32) -> Result<(), i32> {
        self.record(Call::SurfaceResolve { context, surface })
    }
    fn surface_color(&mut self, context: u32, surface: u32, bo: Option<u32>) -> Result<(), i32> {
        self.record(Call::SurfaceColor { context, surface, bo })
    }
    fn zero_bo(&mut self, bo: u32) -> Result<(), i32> {
        self.record(Call::ZeroBo { bo })?;
        self.zero_bo_result
    }
    fn texture_from_bo(&mut self, context: u32, texture: u32, bo: u32) -> Result<(), i32> {
        self.record(Call::TextureFromBo { context, texture, bo })
    }
    fn renderbuffer_from_bo(&mut self, context: u32, renderbuffer: u32, bo: u32) -> Result<(), i32> {
        self.record(Call::RenderbufferFromBo { context, renderbuffer, bo })
    }
    fn image_create(&mut self, context: u32, key: u32, image: &ImageCreate) -> Result<(), i32> {
        self.record(Call::ImageCreate { context, key, image: *image })
    }
    fn image_destroy(&mut self, key: u32) {
        let _ = self.record(Call::ImageDestroy { key });
    }
    fn texture_from_image(&mut self, context: u32, texture: u32, key: u32) -> Result<(), i32> {
        self.record(Call::TextureFromImage { context, texture, key })
    }
    fn renderbuffer_from_image(&mut self, context: u32, renderbuffer: u32, key: u32) -> Result<(), i32> {
        self.record(Call::RenderbufferFromImage { context, renderbuffer, key })
    }
    fn texture_orphan(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        self.record(Call::TextureOrphan { context, texture })
    }
    fn texture_keep(&mut self, context: u32, keep: &TextureKeep, internalformat: u32) -> Result<(), i32> {
        self.record(Call::TextureKeep { context, keep: *keep, internalformat })
    }
    fn scanout_upload(&mut self, src: &[Extent], decode: ScanoutDecode, rect: [u32; 4], pitch: u32, offset: u32)
        -> Result<(), i32> {
        self.record(Call::ScanoutUpload { extents: src.to_vec(), decode, rect, pitch, offset })
    }
    fn cursor_upload(&mut self, src: &[Extent], width: u32, height: u32) -> Result<(), i32> {
        self.record(Call::CursorUpload { extents: src.to_vec(), width, height })
    }
    fn gamma_upload(&mut self, lut: Option<&[u16]>) -> Result<(), i32> {
        self.record(Call::GammaUpload { lut: lut.map(|lut| lut.to_vec()) })
    }
    fn present(&mut self, present: &Present) -> Result<bool, i32> {
        self.record(Call::Present(*present))?;
        self.present_result
    }
    fn fence_insert(&mut self) -> Result<u32, i32> {
        if let Some(status) = self.fence_insert_result {
            return Err(status);
        }
        self.flags.extend(self.fence_flag);
        self.fences_inserted += 1;
        Ok(self.fences_inserted as u32)
    }
    fn fence_status(&mut self, _: u32) -> i32 {
        self.flags.extend(self.fence_flag);
        if self.lost {
            -(Errno::EIO as i32)
        } else if self.hold_fences {
            0
        } else {
            1
        }
    }
    fn fence_delete(&mut self, _: u32) {
        self.fences_deleted += 1;
    }
    fn check(&mut self) -> i32 {
        self.checks.push(self.calls.len());
        let mut flags = core::mem::take(&mut self.flags).into_iter();
        let status = drain_errors(|| flags.next().unwrap_or(GL_NO_ERROR), || self.lost);
        self.flags = flags.collect();
        status
    }
    fn release_bindings(&mut self) {
        self.releases.push(self.calls.len());
    }
    fn run_checked(&mut self, ok: bool) {
        self.checked.push((self.calls.len(), ok));
    }
    fn diag(&mut self, line: &str) {
        self.diags.push(line.into());
    }
    fn parameter(&mut self, pname: u32, index: u32) -> f64 {
        self.parameter_queries += 1;
        if let Some(&(_, v)) = self.parameters.iter().find(|(k, _)| *k == (pname, index)) {
            return v;
        }
        // ES 3.0's requirement is the higher where both name a value.
        kgpu_stream::REQUIRED_LIMITS_ES3
            .iter()
            .chain(kgpu_stream::REQUIRED_LIMITS)
            .find(|l| (l.pname, l.index) == (pname, index))
            .map_or(f64::NAN, |l| f64::from(l.value))
    }
    fn extension(&mut self, name: &str) -> bool {
        self.extensions_enabled.push(name.into());
        !self.missing_extensions.contains(&name)
    }
}
