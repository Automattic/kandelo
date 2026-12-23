//! Renderbuffer and framebuffer objects (GLES 2.0.25 §4.4, §6.1.3): the
//! per-object models, completeness, and the GL calls that create, delete,
//! store, attach and query them.
//!
//! Ownership: each `Renderbuffer` holds Table 6.23's state, and each
//! `Framebuffer` the three attachment points of Table 6.24. The model is
//! authoritative: every error, every status and every query is decided here
//! with no kgpu call.
//!
//! Completeness follows §4.4.5 exactly, with two consequences worth naming:
//!
//! - Renderable formats are Table 4.5's and the two `GL_OES_rgb8_rgba8`
//!   adds (`GL_RGB8_OES`, `GL_RGBA8_OES`), which the driver exposes
//!   (Ruling S16). Textures have no sized formats in GLES 2.0, so by the
//!   letter of the spec none is renderable; Khronos bug 7333, as dEQP reads
//!   it, makes the unsized equivalents of the color formats
//!   color-renderable: RGBA/4444, RGBA/5551 and RGB/565, and with the
//!   extension RGBA and RGB of bytes. Luminance and alpha textures are
//!   renderable at no attachment point.
//! - `GL_EXT_color_buffer_half_float` (Rust GPU slice 6) adds the
//!   `GL_RGBA16F_EXT` and `GL_RGB16F_EXT` renderbuffers (its Table 4.5)
//!   and makes RGBA half-float textures color-renderable; it names no
//!   other half-float texture, so an RGB one is renderable at no
//!   attachment point. WebGL 2 renders to RGBA16F only (with
//!   `EXT_color_buffer_float`), so an RGB16F renderbuffer is stored as
//!   RGBA16F in the executor, and a framebuffer whose color image is one
//!   is `GL_FRAMEBUFFER_UNSUPPORTED`: it is attachment complete, and the
//!   combination is one the implementation does not support (§4.4.5).
//!   An OpenGL ES 3.0 context does not list the extension (its
//!   conformance tests require an RGB16F framebuffer to be complete when
//!   it is listed), so there RGB16F is no renderbuffer format and renders
//!   at no attachment point; `GL_EXT_color_buffer_float` gives it the
//!   other half-float formats.
//! - An attachment names an object; deleting that object detaches it from
//!   the bound framebuffer only (§4.4.3). Another framebuffer still answers
//!   its type and name, but its image is no longer "a component of an
//!   existing object", so that attachment is incomplete until it is
//!   replaced, even if the name is reused for a new object.
//!
//! WebGL 2 makes a framebuffer whose depth and stencil attachments are
//! different images `FRAMEBUFFER_UNSUPPORTED`, and no GLES 2.0 format is
//! both depth- and stencil-renderable, so every framebuffer with both is
//! `GL_FRAMEBUFFER_UNSUPPORTED` here (§4.4.5 allows that for any
//! combination). The model therefore never calls complete a framebuffer
//! WebGL 2 would refuse to clear or read.
//!
//! What reaches the executor is lowered here:
//!
//! - A renderbuffer gets an executor name with its first storage that has
//!   an area (`RenderbufferCreate`, `RenderbufferStorage`); after that
//!   every storage is encoded. At most `fb::MAX_RENDERBUFFERS` are live;
//!   storage that would need another is `GL_OUT_OF_MEMORY`.
//! - A framebuffer object reaches the executor only when a clear, read or
//!   copy uses it while complete (`State::sync_target`): its
//!   `FramebufferCreate`, then a `FramebufferAttach` for each point that
//!   differs from what the executor holds, then `FramebufferBind`. Binding,
//!   attaching and querying encode nothing. `FramebufferBind` 0 returns to
//!   the context's surface.
//! - Executor objects die with their delete, and the executor detaches
//!   them from every framebuffer itself; the driver's record of what each
//!   executor framebuffer holds follows.

use super::*;
use kgpu_stream::{FramebufferAttach, fb, tex};

/// `GL_FRAMEBUFFER_UNDEFINED_OES` (GL_OES_surfaceless_context): a
/// surfaceless context's default framebuffer does not exist.
pub const GL_FRAMEBUFFER_UNDEFINED_OES: GLenum = 0x8219;

/// The renderbuffer storage formats: Table 4.5, `GL_OES_rgb8_rgba8`,
/// `GL_EXT_color_buffer_half_float`'s RGBA16F, `GL_EXT_texture_rg`'s R8
/// and RG8 and, with both, R16F and RG16F, then the half-float extension's
/// RGB16F and `GL_EXT_texture_format_BGRA8888`'s two. The first twelve are
/// also `fb::RENDERBUFFER_FORMATS`; RGB16F is stored as RGBA16F, and the
/// BGRA ones as RGBA8 (`exec_renderbuffer_format`).
const RENDERBUFFER_FORMATS: [GLenum; 15] = [
    GL_RGBA4,
    GL_RGB5_A1,
    GL_RGB565,
    GL_DEPTH_COMPONENT16,
    GL_STENCIL_INDEX8,
    GL_RGB8_OES,
    GL_RGBA8_OES,
    GL_RGBA16F_EXT,
    GL_R8_EXT,
    GL_RG8_EXT,
    GL_R16F_EXT,
    GL_RG16F_EXT,
    GL_RGB16F_EXT,
    // GL_EXT_texture_format_BGRA8888 (ES 2.0 interaction, Table 4.5),
    // stored as RGBA8 (`exec_renderbuffer_format`).
    GL_BGRA_EXT,
    GL_BGRA8_EXT,
];
const _: () = {
    let mut i = 0;
    while i < fb::RENDERBUFFER_FORMATS.len() {
        assert!(RENDERBUFFER_FORMATS[i] == fb::RENDERBUFFER_FORMATS[i]);
        i += 1;
    }
};

/// The executor storage of a renderbuffer of `format`: its own, except
/// RGB16F, which WebGL 2 cannot render to, as RGBA16F (contents of a
/// framebuffer with it are never drawn or read: it is unsupported), and
/// BGRA, which WebGL 2 does not have, as RGBA8.
pub(crate) fn exec_renderbuffer_format(format: GLenum) -> GLenum {
    match format {
        GL_RGB16F_EXT => GL_RGBA16F_EXT,
        // WebGL 2 has no BGRA: the components are the same, in RGBA8.
        GL_BGRA_EXT | GL_BGRA8_EXT => GL_RGBA8_OES,
        _ => format,
    }
}

/// The attachment points, in `fb::ATTACHMENTS` order: color 0, depth,
/// stencil, then (OpenGL ES 3.0) colors 1 to 3. `GL_DEPTH_STENCIL_ATTACHMENT`
/// names the depth and stencil points together (ES 3.0.6 §4.4.2).
pub const ATTACHMENTS: [GLenum; 6] = [
    GL_COLOR_ATTACHMENT0,
    GL_DEPTH_ATTACHMENT,
    GL_STENCIL_ATTACHMENT,
    super::es3::GL_COLOR_ATTACHMENT1,
    super::es3::GL_COLOR_ATTACHMENT2,
    super::es3::GL_COLOR_ATTACHMENT3,
];
const _: () = {
    let mut i = 0;
    while i < ATTACHMENTS.len() {
        assert!(ATTACHMENTS[i] == fb::ATTACHMENTS[i]);
        i += 1;
    }
};
/// The depth and stencil points' places in `ATTACHMENTS`.
pub const DEPTH_POINT: usize = 1;
pub const STENCIL_POINT: usize = 2;

/// The place of color attachment `i` in `ATTACHMENTS`.
pub const fn color_point(i: usize) -> usize {
    fb::color_point(i)
}

/// A renderbuffer object (Table 6.23).
#[derive(Clone, Debug)]
pub struct Renderbuffer {
    pub format: GLenum,
    pub width: i32,
    pub height: i32,
    /// `RENDERBUFFER_SAMPLES`: 0, or `limits::MAX_SAMPLES` for any
    /// multisampled storage, the one count every engine stores.
    pub samples: i32,
    /// `glRenderbufferStorage` has run: the component sizes are the
    /// format's from then on, and 0 before.
    stored: bool,
    exec: Option<u32>,
    /// The GEM handle of the BO this renderbuffer is an EGLImage sibling
    /// of (`glEGLImageTargetRenderbufferStorageOES`), holding one
    /// reference until re-specified or destroyed.
    pub(crate) sibling: Option<u32>,
    /// Its storage is the GL-object EGLImage of that handle (stream
    /// version 19): a sibling of no BO.
    pub(crate) gl_sibling: Option<usize>,
    /// It is the source of the GL-object EGLImage of that handle, until
    /// re-specified or deleted; destroying the image leaves the mark
    /// (Task 12 review I1).
    pub(crate) source_of: Option<usize>,
}

impl Default for Renderbuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Renderbuffer {
    /// A new renderbuffer: a zero-sized image of `GL_RGBA4` (Table 6.23).
    pub fn new() -> Self {
        Self {
            format: GL_RGBA4, width: 0, height: 0, samples: 0, stored: false, exec: None, sibling: None, gl_sibling: None,
            source_of: None,
        }
    }

    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    /// Becomes a sibling of BO `handle` (`glEGLImageTargetRenderbufferStorageOES`):
    /// `width` x `height` RGBA8, or RGB8 for `rgb_only`, stored. Returns
    /// the reference an earlier relation held, and its executor name,
    /// made from `names` if it had none (the caller checked there is room).
    pub(crate) fn become_sibling(&mut self, handle: u32, width: i32, height: i32, rgb_only: bool,
        names: &mut super::state::ExecNames, out: &mut alloc::vec::Vec<Command>) -> (Option<u32>, u32) {
        let exec = match self.exec {
            Some(exec) => exec,
            None => {
                let exec = names.take();
                out.push(Command::RenderbufferCreate { renderbuffer: exec });
                exec
            }
        };
        let format = if rgb_only { GL_RGB8_OES } else { GL_RGBA8_OES };
        let old = self.sibling.replace(handle);
        *self = Renderbuffer {
            format, width, height, samples: 0, stored: true, exec: Some(exec), sibling: Some(handle), gl_sibling: None,
            source_of: None,
        };
        (old, exec)
    }

    /// Becomes a sibling of a GL-object EGLImage
    /// (`glEGLImageTargetRenderbufferStorageOES`, stream version 19):
    /// `width` x `height` of renderbuffer format `format`, stored. Returns
    /// the BO reference an earlier relation held, and its executor name,
    /// made from `names` if it had none (the caller checked there is room).
    pub(crate) fn become_gl_sibling(&mut self, format: GLenum, width: i32, height: i32, image: usize,
        names: &mut super::state::ExecNames, out: &mut alloc::vec::Vec<Command>) -> (Option<u32>, u32) {
        let exec = match self.exec {
            Some(exec) => exec,
            None => {
                let exec = names.take();
                out.push(Command::RenderbufferCreate { renderbuffer: exec });
                exec
            }
        };
        let old = self.sibling.take();
        *self = Renderbuffer {
            format, width, height, samples: 0, stored: true, exec: Some(exec), sibling: None, gl_sibling: Some(image),
            source_of: None,
        };
        (old, exec)
    }

    /// An EGLImage sibling, of a BO or of a GL object's image.
    pub fn is_sibling(&self) -> bool {
        self.sibling.is_some() || self.gl_sibling.is_some()
    }

    /// The executor storage it lives in, as `Texture::storage` says.
    pub(crate) fn storage(&self) -> alloc::vec::Vec<super::state::Storage> {
        use super::state::Storage;
        let mut out = alloc::vec::Vec::new();
        out.extend(self.exec.map(Storage::Renderbuffer));
        out.extend(self.sibling.map(Storage::Bo));
        out.extend(self.gl_sibling.map(Storage::Image));
        out.extend(self.source_of.map(Storage::Image));
        out
    }

    /// Whether `glRenderbufferStorage` (or an EGLImage) has given it
    /// storage.
    pub fn stored(&self) -> bool {
        self.stored
    }

    /// The red, green, blue, alpha, depth and stencil bits of its image.
    pub fn sizes(&self) -> [i32; 6] {
        if !self.stored {
            return [0; 6];
        }
        match self.format {
            GL_RGBA4 => [4, 4, 4, 4, 0, 0],
            GL_RGB5_A1 => [5, 5, 5, 1, 0, 0],
            GL_RGB565 => [5, 6, 5, 0, 0, 0],
            GL_RGB8_OES => [8, 8, 8, 0, 0, 0],
            GL_RGBA8_OES | GL_BGRA_EXT | GL_BGRA8_EXT => [8, 8, 8, 8, 0, 0],
            GL_RGBA16F_EXT => [16, 16, 16, 16, 0, 0],
            GL_RGB16F_EXT => [16, 16, 16, 0, 0, 0],
            GL_R8_EXT => [8, 0, 0, 0, 0, 0],
            GL_RG8_EXT => [8, 8, 0, 0, 0, 0],
            GL_R16F_EXT => [16, 0, 0, 0, 0, 0],
            GL_RG16F_EXT => [16, 16, 0, 0, 0, 0],
            GL_DEPTH_COMPONENT16 => [0, 0, 0, 0, 16, 0],
            GL_STENCIL_INDEX8 => [0, 0, 0, 0, 0, 8],
            // OpenGL ES 3.0's formats (`fb::ES3_RENDERBUFFER_FORMATS`), each
            // one of Table 3.13's sized formats, with its sizes.
            format => match tex::sized(format) {
                Some(s) => {
                    let [r, g, b, a] = s.bits.map(i32::from);
                    [r, g, b, a, i32::from(s.depth_bits), i32::from(s.stencil_bits)]
                }
                None => [0; 6],
            },
        }
    }
}

/// What one attachment point names (Table 6.24; ES 3.0.6 Table 6.14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// `GL_RENDERBUFFER` or `GL_TEXTURE`.
    pub kind: GLenum,
    pub name: GLuint,
    /// For a texture, `GL_TEXTURE_2D` or the cube face attached, or
    /// `GL_TEXTURE_3D` or `GL_TEXTURE_2D_ARRAY` for a layer
    /// (`glFramebufferTextureLayer`); 0 for a renderbuffer.
    pub face: GLenum,
    /// The texture level attached: always 0 in an OpenGL ES 2.0 context
    /// (§4.4.3), any level the target has in an ES 3.0 one (ES 3.0.6
    /// §4.4.2.4).
    pub level: i32,
    /// The layer of a 3D or 2D array texture attached; 0 otherwise.
    pub layer: i32,
    /// 0 while the attachment is the object `name` names. Deleting the
    /// object while another framebuffer is bound leaves this attachment
    /// naming it and holding it: the object lives on as orphan `orphan`
    /// (`State`'s orphans) while any attachment holds it (ES 2.0.25
    /// Appendix C.1.3), and a new object under the name is another one.
    pub orphan: u32,
}

impl Attachment {
    /// A renderbuffer attachment.
    pub fn renderbuffer(name: GLuint) -> Self {
        Self { kind: GL_RENDERBUFFER, name, face: 0, level: 0, layer: 0, orphan: 0 }
    }

    /// Whether it attaches a layer of a 3D or 2D array texture.
    pub fn layered(&self) -> bool {
        matches!(self.face, super::es3::GL_TEXTURE_3D | super::es3::GL_TEXTURE_2D_ARRAY)
    }
}

/// How a color buffer holds its values, which decides what is written to
/// it and what reads it (ES 3.0.6 §4.1.7, §4.2.3, §4.3.2): fixed point
/// (normalized), floating point, or signed or unsigned integers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorClass {
    Fixed,
    Float,
    Int,
    Uint,
}

/// A color-renderable image as the driver acts on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color {
    /// The pixel pair the driver holds it as, which copies from it read:
    /// for an image OpenGL ES 2.0 has, its own (format, type).
    pub format: GLenum,
    pub type_: GLenum,
    /// Red, green, blue and alpha bits.
    pub bits: [i32; 4],
    pub class: ColorClass,
    /// The program asked for `GL_BGRA_EXT`, which is held as RGBA.
    pub bgra: bool,
    /// Its colors are sRGB-encoded (`SRGB8_ALPHA8`).
    pub srgb: bool,
    /// One of OpenGL ES 2.0's images (an unsized pair, or a sized format
    /// stored as one, `texture::Level::es2_pair`): the copy steps handle
    /// it. The others are OpenGL ES 3.0's.
    pub es2: bool,
}

impl Color {
    /// An OpenGL ES 2.0 image of pair (`format`, `type_`): half floats
    /// are floating point, every other pair fixed point.
    fn es2(format: GLenum, type_: GLenum, bits: [i32; 4]) -> Self {
        let class = if type_ == GL_HALF_FLOAT_OES { ColorClass::Float } else { ColorClass::Fixed };
        Self { format, type_, bits, class, bgra: false, srgb: false, es2: true }
    }

    /// A `GL_EXT_texture_format_BGRA8888` image: RGBA8 storage.
    const BGRA: Self = Self {
        format: GL_RGBA,
        type_: GL_UNSIGNED_BYTE,
        bits: [8; 4],
        class: ColorClass::Fixed,
        bgra: true,
        srgb: false,
        es2: true,
    };

    /// Its implementation read pair (`GL_IMPLEMENTATION_COLOR_READ_FORMAT`
    /// and `_TYPE`). A BGRA image answers BGRA
    /// (`GL_EXT_read_format_bgra`), as Mesa does: glamor needs its pixels
    /// back in the order it stored them, and wlroots takes this answer as
    /// the order to read.
    pub fn read_pair(&self) -> (GLenum, GLenum) {
        (if self.bgra { GL_BGRA_EXT } else { self.format }, self.type_)
    }
}

/// What an attached image is renderable as, with its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderable {
    Color(Color),
    /// Depth bits (32 for `DEPTH_COMPONENT32F`, whose depth is floating
    /// point).
    Depth(i32),
    Stencil(i32),
    /// A depth-stencil format (`DEPTH24_STENCIL8`, `DEPTH32F_STENCIL8`):
    /// depth bits and stencil bits, renderable at either point.
    DepthStencil(i32, i32),
    /// Color-renderable by the letter of `GL_EXT_color_buffer_half_float`
    /// (an `GL_RGB16F_EXT` renderbuffer) but not by WebGL 2: attachment
    /// complete, and the framebuffer `GL_FRAMEBUFFER_UNSUPPORTED`.
    UnsupportedColor,
    /// Renderable at no attachment point.
    Not,
}

impl Renderable {
    /// Whether it can be attached at point `i` of `ATTACHMENTS`.
    pub fn fits(&self, i: usize) -> bool {
        match i {
            DEPTH_POINT => matches!(self, Renderable::Depth(_) | Renderable::DepthStencil(..)),
            STENCIL_POINT => matches!(self, Renderable::Stencil(_) | Renderable::DepthStencil(..)),
            _ => matches!(self, Renderable::Color(_) | Renderable::UnsupportedColor),
        }
    }

    /// Red, green, blue, alpha, depth and stencil bits.
    pub fn sizes(&self) -> [i32; 6] {
        match *self {
            Renderable::Color(c) => [c.bits[0], c.bits[1], c.bits[2], c.bits[3], 0, 0],
            Renderable::Depth(d) => [0, 0, 0, 0, d, 0],
            Renderable::Stencil(s) => [0, 0, 0, 0, 0, s],
            Renderable::DepthStencil(d, s) => [0, 0, 0, 0, d, s],
            Renderable::UnsupportedColor => [16, 16, 16, 0, 0, 0],
            Renderable::Not => [0; 6],
        }
    }
}

/// What the executor attaches for one point: its object's kind, executor
/// name and target, and the level and layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecImage {
    pub kind: u32,
    pub name: u32,
    pub target: u32,
    pub level: i32,
    pub layer: Option<i32>,
}

impl ExecImage {
    /// The record that attaches it (or nothing, for `None`) at point `i` of
    /// executor framebuffer `framebuffer`.
    pub fn attach(image: Option<Self>, framebuffer: u32, i: usize) -> Command {
        let attachment = fb::ATTACHMENTS[i];
        match image {
            Some(ExecImage { kind: _, name, target: _, level, layer: Some(layer) }) => {
                Command::FramebufferAttachLayer(kgpu_stream::FramebufferAttachLayer {
                    framebuffer, attachment, texture: name, level, layer,
                })
            }
            Some(ExecImage { kind, name, target, level, layer: None }) => {
                Command::FramebufferAttach(FramebufferAttach { framebuffer, attachment, kind, name, target, level })
            }
            None => Command::FramebufferAttach(FramebufferAttach {
                framebuffer, attachment, kind: fb::NONE, name: 0, target: 0, level: 0,
            }),
        }
    }
}

/// One attached image as completeness sees it.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub width: i32,
    pub height: i32,
    pub renderable: Renderable,
    /// Its components' type (`GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE`),
    /// renderable or not; a depth-stencil image's stencil indices are
    /// `GL_UNSIGNED_INT` whatever this says (`component_type`).
    pub component: GLenum,
    /// Its sample count: a renderbuffer's `RENDERBUFFER_SAMPLES`, 0 for
    /// a texture image.
    pub samples: i32,
    /// What the executor attaches, once the object has an executor object.
    pub exec: Option<ExecImage>,
}

impl Image {
    /// Its color, if it is a color image the driver renders.
    pub fn color(&self) -> Option<Color> {
        match self.renderable {
            Renderable::Color(c) => Some(c),
            _ => None,
        }
    }

    /// Its components are floating point (`GL_EXT_color_buffer_half_float`,
    /// `GL_EXT_color_buffer_float`, `DEPTH_COMPONENT32F`).
    pub fn float(&self) -> bool {
        match self.renderable {
            Renderable::Color(c) => c.class == ColorClass::Float,
            Renderable::UnsupportedColor => true,
            Renderable::Depth(d) | Renderable::DepthStencil(d, _) => d == 32,
            _ => false,
        }
    }
}

/// What a texture image of `format` and `type_` is renderable as: Table
/// 4.5's colors as unsized pairs, RGBA and RGB bytes
/// (`GL_OES_rgb8_rgba8`), RGBA half floats
/// (`GL_EXT_color_buffer_half_float`, which names only "RGBA, RGBA,
/// HALF_FLOAT_OES" textures renderable, and RED and RG ones with
/// `GL_EXT_texture_rg`), and RED and RG bytes (`GL_EXT_texture_rg`).
pub(crate) fn texture_renderable(format: GLenum, type_: GLenum) -> Renderable {
    match color_texture(format, type_) {
        Some(_) if format == GL_BGRA_EXT => Renderable::Color(Color::BGRA),
        Some(bits) => Renderable::Color(Color::es2(format, type_, bits)),
        None => Renderable::Not,
    }
}

/// What an image of OpenGL ES 3.0 sized format `s` that has no OpenGL ES
/// 2.0 pair is renderable as (ES 3.0.6 §4.4.4, Table 3.13): the
/// color-renderable column, the depth and depth-stencil formats, and with
/// `GL_EXT_color_buffer_float` (exposed in an ES 3.0 context, and only
/// there) its 32-bit float formats and `R11F_G11F_B10F`. `RGB16F` is
/// not renderable: only `GL_EXT_color_buffer_half_float` makes it so, and
/// an ES 3.0 context does not list that extension.
pub(crate) fn sized_renderable(s: &tex::Sized, es3: bool) -> Renderable {
    use tex::Kind;
    let bits = s.bits.map(i32::from);
    let color = |format, type_, class| {
        Renderable::Color(Color { format, type_, bits, class, bgra: false, srgb: s.srgb, es2: false })
    };
    match s.kind {
        Kind::Depth => Renderable::Depth(i32::from(s.depth_bits)),
        Kind::DepthStencil => Renderable::DepthStencil(i32::from(s.depth_bits), i32::from(s.stencil_bits)),
        // ES 3.0.6 §4.3.2: RGB10_A2 reads as RGBA UNSIGNED_INT_2_10_10_10_REV
        // too, its own pair.
        Kind::Unorm if s.color_renderable && s.internalformat == tex::RGB10_A2 => {
            color(GL_RGBA, super::es3::GL_UNSIGNED_INT_2_10_10_10_REV, ColorClass::Fixed)
        }
        Kind::Unorm if s.color_renderable => color(GL_RGBA, GL_UNSIGNED_BYTE, ColorClass::Fixed),
        Kind::Int if s.color_renderable => color(super::es3::GL_RGBA_INTEGER, GL_INT, ColorClass::Int),
        Kind::Uint if s.color_renderable => color(super::es3::GL_RGBA_INTEGER, GL_UNSIGNED_INT, ColorClass::Uint),
        // Renderable only by GL_EXT_color_buffer_half_float, which an ES 3.0
        // context does not list (`EXTENSION_LIST_ES3`).
        Kind::Float if s.internalformat == tex::RGB16F => Renderable::Not,
        Kind::Float if es3 && s.internalformat != tex::RGB32F && s.internalformat != tex::RGB9_E5 => {
            color(GL_RGBA, GL_FLOAT, ColorClass::Float)
        }
        _ => Renderable::Not,
    }
}

/// The color formats that are renderable as textures, with their bits.
pub(crate) fn color_texture(format: GLenum, type_: GLenum) -> Option<[i32; 4]> {
    match (format, type_) {
        (GL_RGBA, GL_UNSIGNED_BYTE) => Some([8, 8, 8, 8]),
        // GL_EXT_texture_format_BGRA8888 revision 1.3: color-renderable
        // in ES 2.0 (Table 4.5).
        (GL_BGRA_EXT, GL_UNSIGNED_BYTE) => Some([8, 8, 8, 8]),
        (GL_RGBA, GL_HALF_FLOAT_OES) => Some([16, 16, 16, 16]),
        (GL_RGB, GL_UNSIGNED_BYTE) => Some([8, 8, 8, 0]),
        (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4) => Some([4, 4, 4, 4]),
        (GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1) => Some([5, 5, 5, 1]),
        (GL_RGB, GL_UNSIGNED_SHORT_5_6_5) => Some([5, 6, 5, 0]),
        (GL_RED_EXT, GL_UNSIGNED_BYTE) => Some([8, 0, 0, 0]),
        (GL_RG_EXT, GL_UNSIGNED_BYTE) => Some([8, 8, 0, 0]),
        (GL_RED_EXT, GL_HALF_FLOAT_OES) => Some([16, 0, 0, 0]),
        (GL_RG_EXT, GL_HALF_FLOAT_OES) => Some([16, 16, 0, 0]),
        _ => None,
    }
}

/// What a renderbuffer of `format` is renderable as.
pub(crate) fn renderbuffer_renderable(format: GLenum) -> Renderable {
    let color = |format, type_, bits| Renderable::Color(Color::es2(format, type_, bits));
    match format {
        GL_RGBA4 => color(GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4, [4; 4]),
        GL_RGB5_A1 => color(GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1, [5, 5, 5, 1]),
        GL_RGB565 => color(GL_RGB, GL_UNSIGNED_SHORT_5_6_5, [5, 6, 5, 0]),
        GL_RGB8_OES => color(GL_RGB, GL_UNSIGNED_BYTE, [8, 8, 8, 0]),
        GL_RGBA8_OES => color(GL_RGBA, GL_UNSIGNED_BYTE, [8; 4]),
        GL_BGRA_EXT | GL_BGRA8_EXT => Renderable::Color(Color::BGRA),
        GL_RGBA16F_EXT => color(GL_RGBA, GL_HALF_FLOAT_OES, [16; 4]),
        GL_RGB16F_EXT => Renderable::UnsupportedColor,
        GL_R8_EXT => color(GL_RED_EXT, GL_UNSIGNED_BYTE, [8, 0, 0, 0]),
        GL_RG8_EXT => color(GL_RG_EXT, GL_UNSIGNED_BYTE, [8, 8, 0, 0]),
        GL_R16F_EXT => color(GL_RED_EXT, GL_HALF_FLOAT_OES, [16, 0, 0, 0]),
        GL_RG16F_EXT => color(GL_RG_EXT, GL_HALF_FLOAT_OES, [16, 16, 0, 0]),
        GL_DEPTH_COMPONENT16 => Renderable::Depth(16),
        GL_STENCIL_INDEX8 => Renderable::Stencil(8),
        // OpenGL ES 3.0's: only an ES 3.0 context stores one.
        format => tex::sized(format).map_or(Renderable::Not, |s| sized_renderable(s, true)),
    }
}

/// The draw buffers and read buffer of one framebuffer (ES 3.0.6 §4.2.1,
/// §4.3.1): `draw[i]` is where fragment color `i` is written, and `read`
/// the color buffer reads come from. Each framebuffer object has its own,
/// and the default framebuffer one; `Default` is a framebuffer object's
/// initial state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorBuffers {
    pub draw: [GLenum; super::state::DRAW_BUFFERS],
    pub read: GLenum,
}

impl ColorBuffers {
    /// The default framebuffer's initial state: `GL_BACK`, its only color
    /// buffer, for fragment color 0 and for reads. ES 3.0.6 makes it
    /// `GL_NONE` for a context with no default framebuffer; a Kandelo
    /// context keeps one state for whichever surface it is made current
    /// with, surfaceless included, so it starts as a surface's.
    pub const DEFAULT_FRAMEBUFFER: Self = Self { draw: Self::only(GL_BACK), read: GL_BACK };
    /// A framebuffer object's initial state: color attachment 0 for
    /// fragment color 0 and for reads.
    pub const OBJECT: Self = Self { draw: Self::only(GL_COLOR_ATTACHMENT0), read: GL_COLOR_ATTACHMENT0 };

    const fn only(first: GLenum) -> [GLenum; super::state::DRAW_BUFFERS] {
        let mut draw = [GL_NONE; super::state::DRAW_BUFFERS];
        draw[0] = first;
        draw
    }

    /// A framebuffer object's draw buffers as `FramebufferBuffers` sends
    /// them: bit `i` set where fragment color `i` is written (to color
    /// attachment `i`, the only one it may name), and the read buffer.
    pub fn exec(&self) -> (u32, u32) {
        let mut draw = 0;
        for (i, &b) in self.draw.iter().enumerate() {
            if b != GL_NONE {
                draw |= 1 << i;
            }
        }
        (draw, self.read)
    }
}

impl Default for ColorBuffers {
    fn default() -> Self {
        Self::OBJECT
    }
}

/// A framebuffer object: its attachment points, its draw and read
/// buffers, and what its executor framebuffer holds.
#[derive(Clone, Debug)]
pub struct Framebuffer {
    pub points: [Option<Attachment>; 6],
    pub(crate) buffers: ColorBuffers,
    exec: Option<u32>,
    /// Per point, what the executor framebuffer has attached.
    sent: [Option<ExecImage>; 6],
    /// The draw and read buffers the executor framebuffer has
    /// (`ColorBuffers::exec`): WebGL 2's initial ones, a framebuffer
    /// object's, until `FramebufferBuffers` changes them.
    sent_buffers: (u32, u32),
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self {
            points: [None; 6],
            buffers: ColorBuffers::OBJECT,
            exec: None,
            sent: [None; 6],
            sent_buffers: ColorBuffers::OBJECT.exec(),
        }
    }
}

impl Framebuffer {
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    pub(crate) fn set_exec(&mut self, exec: u32) {
        self.exec = Some(exec);
    }

    pub(crate) fn sent_mut(&mut self) -> &mut [Option<ExecImage>; 6] {
        &mut self.sent
    }

    pub(crate) fn sent_buffers_mut(&mut self) -> &mut (u32, u32) {
        &mut self.sent_buffers
    }

    /// Forgets every point the executor detached when it destroyed object
    /// `exec` of `kind`.
    pub(crate) fn forget_exec(&mut self, kind: u32, exec: u32) {
        for sent in self.sent.iter_mut().filter(|s| s.is_some_and(|i| (i.kind, i.name) == (kind, exec))) {
            *sent = None;
        }
    }
}

/// The points `attachment` names (§4.4.3; ES 3.0.6 §4.4.2.4): one, or in
/// an ES 3.0 context the depth and stencil points for
/// `GL_DEPTH_STENCIL_ATTACHMENT`. `GL_INVALID_ENUM` for any other value,
/// and in an ES 3.0 context `GL_INVALID_OPERATION` for a
/// `GL_COLOR_ATTACHMENTm` past `GL_MAX_COLOR_ATTACHMENTS`.
fn points(attachment: GLenum, api: super::state::Api) -> Result<&'static [usize], GLenum> {
    const ONE: [usize; 6] = [0, 1, 2, 3, 4, 5];
    let es3 = api == super::state::Api::Es3;
    if es3 && attachment == super::es3::GL_DEPTH_STENCIL_ATTACHMENT {
        return Ok(&[DEPTH_POINT, STENCIL_POINT]);
    }
    let found = ATTACHMENTS.iter().position(|&a| a == attachment).filter(|&i| es3 || i < 3);
    match found {
        Some(i) => Ok(&ONE[i..=i]),
        // Table 4.6 names GL_COLOR_ATTACHMENT0 to 31.
        None if es3 && (GL_COLOR_ATTACHMENT0..=super::es3::GL_COLOR_ATTACHMENT31).contains(&attachment) => {
            Err(GL_INVALID_OPERATION)
        }
        None => Err(GL_INVALID_ENUM),
    }
}

/// The framebuffer binding `target` names (§4.4.1; ES 3.0.6 §4.4.1):
/// `GL_FRAMEBUFFER` is the draw one, and an ES 3.0 context also takes
/// `GL_DRAW_FRAMEBUFFER` and `GL_READ_FRAMEBUFFER`. `None` for any other
/// target.
pub(crate) fn binding_of(s: &super::state::State, target: GLenum) -> Option<GLuint> {
    match target {
        GL_FRAMEBUFFER => Some(s.framebuffer_binding()),
        super::es3::GL_DRAW_FRAMEBUFFER if s.api() == super::state::Api::Es3 => Some(s.framebuffer_binding()),
        super::es3::GL_READ_FRAMEBUFFER if s.api() == super::state::Api::Es3 => Some(s.read_framebuffer_binding()),
        _ => None,
    }
}

impl Context {
    /// Queues the destroy records of the deleted objects whose last
    /// holder, a framebuffer attachment or a vertex array object, let go
    /// of them (`State::take_released`).
    pub(crate) fn push_released(&mut self, dev: &mut impl Device, call: &'static str) {
        for command in self.gl.take_released() {
            self.push(dev, call, command);
        }
    }
}

/// Runs `f` on the calling thread's current context and records the
/// error it returns, if any.
fn fb_call<G: Gpu>(g: &mut G, f: impl FnOnce(&mut Context, &mut G::Dev) -> Result<(), GLenum>) {
    with_context(g, |c, dev| {
        if let Err(error) = f(c, dev) {
            c.gl.set_error(error);
        }
    });
}

/// `glGenFramebuffers` (§4.4.1).
///
/// # Safety
/// `framebuffers` is NULL or writable for `n` names.
pub unsafe fn gen_framebuffers(g: &mut impl Gpu, n: GLsizei, framebuffers: *mut GLuint) {
    state(g, |s| {
        // A NULL array is undefined in GLES; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if n < 0 || (framebuffers.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = s.reserve_framebuffer_name();
            // SAFETY: the caller's array holds n names.
            unsafe { framebuffers.add(i).write(name) };
        }
    });
}

/// `glDeleteFramebuffers` (§4.4.1): 0 and unused names are ignored, and
/// deleting the bound one binds 0.
///
/// # Safety
/// `framebuffers` is NULL or readable for `n` names.
pub unsafe fn delete_framebuffers(g: &mut impl Gpu, n: GLsizei, framebuffers: *const GLuint) {
    const CALL: &str = "glDeleteFramebuffers";
    fb_call(g, |c, dev| {
        if n < 0 || (framebuffers.is_null() && n > 0) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { framebuffers.add(i).read_unaligned() };
            if let Some(exec) = c.gl.delete_framebuffer(name) {
                c.push(dev, CALL, Command::FramebufferDestroy { framebuffer: exec });
            }
            // The orphans only it held go after it (ES 2.0.25 C.1.3).
            c.push_released(dev, CALL);
        }
        Ok(())
    });
}

/// `glIsFramebuffer` (§6.1.4): bound at least once and not deleted.
pub fn is_framebuffer(g: &mut impl Gpu, framebuffer: GLuint) -> GLboolean {
    state(g, |s| s.framebuffer_exists(framebuffer)).map_or(GL_FALSE, |e| if e { GL_TRUE } else { GL_FALSE })
}

/// `glCheckFramebufferStatus` (§4.4.5; ES 3.0.6 §4.4.4.2) of the
/// framebuffer `target` binds (`binding_of`). A bad target is
/// `GL_INVALID_ENUM` and answers 0.
pub fn check_framebuffer_status(g: &mut impl Gpu, target: GLenum) -> GLenum {
    state(g, |s| {
        let Some(name) = binding_of(s, target) else {
            s.unknown_enum(target);
            return 0;
        };
        s.framebuffer_status_of(name)
    })
    .unwrap_or(0)
}

/// `glGenRenderbuffers` (§4.4.3).
///
/// # Safety
/// `renderbuffers` is NULL or writable for `n` names.
pub unsafe fn gen_renderbuffers(g: &mut impl Gpu, n: GLsizei, renderbuffers: *mut GLuint) {
    state(g, |s| {
        if n < 0 || (renderbuffers.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = s.reserve_renderbuffer_name();
            // SAFETY: the caller's array holds n names.
            unsafe { renderbuffers.add(i).write(name) };
        }
    });
}

/// `glDeleteRenderbuffers` (§4.4.3): unused names and 0 are ignored; a
/// deleted renderbuffer is unbound, and detached from the bound
/// framebuffer only.
///
/// # Safety
/// `renderbuffers` is NULL or readable for `n` names.
pub unsafe fn delete_renderbuffers(g: &mut impl Gpu, n: GLsizei, renderbuffers: *const GLuint) {
    const CALL: &str = "glDeleteRenderbuffers";
    fb_call(g, |c, dev| {
        if n < 0 || (renderbuffers.is_null() && n > 0) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { renderbuffers.add(i).read_unaligned() };
            if let Some(exec) = c.gl.delete_renderbuffer(name) {
                c.push(dev, CALL, Command::RenderbufferDestroy { renderbuffer: exec });
            }
        }
        Ok(())
    });
}

/// `glIsRenderbuffer` (§6.1.7): bound at least once and not deleted.
pub fn is_renderbuffer(g: &mut impl Gpu, renderbuffer: GLuint) -> GLboolean {
    state(g, |s| s.renderbuffer_exists(renderbuffer)).map_or(GL_FALSE, |e| if e { GL_TRUE } else { GL_FALSE })
}

/// `glRenderbufferStorage` (§4.4.3): `glRenderbufferStorageMultisample`
/// with no samples (ES 3.0.6 §4.4.2.1).
pub fn renderbuffer_storage(g: &mut impl Gpu, target: GLenum, internalformat: GLenum, width: GLsizei, height: GLsizei) {
    store_renderbuffer(g, "glRenderbufferStorage", false, target, 0, internalformat, width, height);
}

/// `glRenderbufferStorageMultisample` (ES 3.0.6 §4.4.2.1): enums, then
/// sizes and samples, then the binding. Every multisampled storage has
/// `limits::MAX_SAMPLES` samples: the count WebGL 2 engines all store,
/// and at least the count asked for, as §4.4.2.1 allows.
pub fn renderbuffer_storage_multisample(
    g: &mut impl Gpu,
    target: GLenum,
    samples: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    store_renderbuffer(g, "glRenderbufferStorageMultisample", true, target, samples, internalformat, width, height);
}

/// The two storage calls; `es3_only` for the one ES 2.0 has not
/// (`gles::require_es3`).
#[allow(clippy::too_many_arguments)]
fn store_renderbuffer(
    g: &mut impl Gpu,
    call: &'static str,
    es3_only: bool,
    target: GLenum,
    samples: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    fb_call(g, |c, dev| {
        if es3_only && c.gl.api() != super::state::Api::Es3 {
            return Err(GL_INVALID_OPERATION);
        }
        // ES 3.0.6 §4.4.2.2: an ES 3.0 context also stores Table 3.13's
        // color-, depth- and stencil-renderable sized formats, and with
        // GL_EXT_color_buffer_float its float ones.
        let es3_context = c.gl.api() == super::state::Api::Es3;
        let es3 = es3_context && fb::ES3_RENDERBUFFER_FORMATS.contains(&internalformat);
        // RGB16F is a renderbuffer format by GL_EXT_color_buffer_half_float
        // alone, which an ES 3.0 context does not list (`EXTENSION_LIST_ES3`).
        let half_rgb = es3_context && internalformat == GL_RGB16F_EXT;
        if target != GL_RENDERBUFFER || !(RENDERBUFFER_FORMATS.contains(&internalformat) || es3) || half_rgb {
            return Err(GL_INVALID_ENUM);
        }
        let max = kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
        if !(0..=max).contains(&width) || !(0..=max).contains(&height) || samples < 0 {
            return Err(GL_INVALID_VALUE);
        }
        // More samples than `GL_SAMPLES` lists for the format, or any of
        // an integer format (ES 3.0.6 §4.4.2.1).
        if samples > kgpu_stream::limits::MAX_SAMPLES || (samples > 0 && fb::is_integer(internalformat)) {
            return Err(GL_INVALID_OPERATION);
        }
        let samples = if samples > 0 { kgpu_stream::limits::MAX_SAMPLES } else { 0 };
        let name = c.gl.renderbuffer_binding();
        if name == 0 {
            return Err(GL_INVALID_OPERATION);
        }
        let area = width > 0 && height > 0;
        let (rb, names) = c.gl.renderbuffer_and_names(name);
        if rb.exec.is_none() && area && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        let orphaned = rb.sibling.take();
        // A GL-object image's source or sibling is orphaned too: the
        // executor gives it fresh storage (stream version 19).
        *rb = Renderbuffer {
            format: internalformat, width, height, samples, stored: true, exec: rb.exec, sibling: None,
            gl_sibling: None, source_of: None,
        };
        if let Some(handle) = orphaned {
            // Re-specifying a sibling orphans it (OES_EGL_image).
            c.gl.release_sibling(handle);
        }
        let (rb, names) = c.gl.renderbuffer_and_names(name);
        // Nothing to give the executor: it holds no renderbuffer for this
        // one, and an image without an area holds nothing to keep.
        if rb.exec.is_none() && !area {
            return Ok(());
        }
        let exec = match rb.exec {
            Some(exec) => exec,
            None => {
                let exec = names.take();
                rb.exec = Some(exec);
                c.push(dev, call, Command::RenderbufferCreate { renderbuffer: exec });
                exec
            }
        };
        let internalformat = exec_renderbuffer_format(internalformat);
        let command = if samples > 0 {
            Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample {
                renderbuffer: exec,
                samples,
                internalformat,
                width,
                height,
            })
        } else {
            Command::RenderbufferStorage { renderbuffer: exec, internalformat, width, height }
        };
        c.push(dev, call, command);
        Ok(())
    });
}

/// `glGetRenderbufferParameteriv` (§6.1.3): the bound renderbuffer's
/// Table 6.23 state, and in an ES 3.0 context its sample count (ES 3.0.6
/// Table 6.15), or `None`
/// after recording the error.
pub fn get_renderbuffer_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<GLint> {
    const PNAMES: [GLenum; 10] = [
        GL_RENDERBUFFER_WIDTH,
        GL_RENDERBUFFER_HEIGHT,
        GL_RENDERBUFFER_INTERNAL_FORMAT,
        GL_RENDERBUFFER_RED_SIZE,
        GL_RENDERBUFFER_GREEN_SIZE,
        GL_RENDERBUFFER_BLUE_SIZE,
        GL_RENDERBUFFER_ALPHA_SIZE,
        GL_RENDERBUFFER_DEPTH_SIZE,
        GL_RENDERBUFFER_STENCIL_SIZE,
        super::es3::GL_RENDERBUFFER_SAMPLES,
    ];
    state(g, |s| {
        let value = (|| {
            if target != GL_RENDERBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            let known = PNAMES.len() - usize::from(s.api() != super::state::Api::Es3);
            let i = PNAMES[..known].iter().position(|&p| p == pname).ok_or(GL_INVALID_ENUM)?;
            let name = s.renderbuffer_binding();
            if name == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let rb = s.renderbuffer(name);
            Ok(match i {
                0 => rb.width,
                1 => rb.height,
                2 => rb.format as GLint,
                9 => rb.samples,
                _ => rb.sizes()[i - 3],
            })
        })();
        value.map_err(|error| s.set_error(error)).ok()
    })
    .flatten()
}

/// `glGetInternalformativ` (ES 3.0.6 §6.1.15) in an ES 3.0 context:
/// renderbuffer formats only. Every color-, depth- or stencil-renderable
/// format `glRenderbufferStorageMultisample` takes has one sample count,
/// `limits::MAX_SAMPLES`, the one it stores; integer formats have none.
/// At most `buf_size` values are written.
///
/// # Safety
/// `params` is writable for `buf_size` values, or NULL with `buf_size` 0.
pub unsafe fn get_internalformativ(
    g: &mut impl Gpu,
    target: GLenum,
    internalformat: GLenum,
    pname: GLenum,
    buf_size: GLsizei,
    params: *mut GLint,
) {
    use super::es3::GL_NUM_SAMPLE_COUNTS;
    state(g, |s| {
        let values = (|| {
            if s.api() != super::state::Api::Es3 {
                return Err(GL_INVALID_OPERATION);
            }
            // As glRenderbufferStorage takes them in an ES 3.0 context.
            let renderable = (RENDERBUFFER_FORMATS.contains(&internalformat)
                || fb::ES3_RENDERBUFFER_FORMATS.contains(&internalformat))
                && internalformat != GL_RGB16F_EXT;
            if target != GL_RENDERBUFFER || !renderable {
                return Err(GL_INVALID_ENUM);
            }
            let counts: &[GLint] = if fb::is_integer(internalformat) { &[] } else { &[kgpu_stream::limits::MAX_SAMPLES] };
            let values: alloc::vec::Vec<GLint> = match pname {
                GL_NUM_SAMPLE_COUNTS => alloc::vec![counts.len() as GLint],
                super::GL_SAMPLES => counts.to_vec(),
                _ => return Err(GL_INVALID_ENUM),
            };
            if buf_size < 0 {
                return Err(GL_INVALID_VALUE);
            }
            Ok(values)
        })();
        match values {
            Ok(values) => {
                for (i, v) in values.iter().take(buf_size as usize).enumerate() {
                    // SAFETY: the caller's array holds buf_size values.
                    unsafe { params.add(i).write_unaligned(*v) };
                }
            }
            Err(error) => s.set_error(error),
        }
    });
}

/// `glFramebufferRenderbuffer` (§4.4.3): enums, then the binding, then
/// the renderbuffer. With renderbuffer 0 the target is ignored and the
/// point is detached.
pub fn framebuffer_renderbuffer(
    g: &mut impl Gpu,
    target: GLenum,
    attachment: GLenum,
    renderbuffertarget: GLenum,
    renderbuffer: GLuint,
) {
    const CALL: &str = "glFramebufferRenderbuffer";
    fb_call(g, |c, dev| {
        let s = &mut c.gl;
        (|| {
            let Some(bound) = binding_of(s, target) else { return Err(s.invalid_enum(target)) };
            let at = points(attachment, s.api())?;
            if renderbuffer != 0 && renderbuffertarget != GL_RENDERBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            if renderbuffer != 0 && !s.renderbuffer_exists(renderbuffer) {
                return Err(GL_INVALID_OPERATION);
            }
            if bound == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let attached = (renderbuffer != 0).then(|| Attachment::renderbuffer(renderbuffer));
            for &i in at {
                s.attach(bound, i, attached);
            }
            Ok(())
        })()?;
        c.push_released(dev, CALL);
        Ok(())
    });
}

/// `glFramebufferTexture2D` (§4.4.3; ES 3.0.6 §4.4.2.4): enums, then
/// the level, then the texture and its target, then the binding. With
/// texture 0 the target and level are ignored and the point is detached.
/// An OpenGL ES 2.0 context attaches level 0 only; an ES 3.0 one any
/// level the target has.
pub fn framebuffer_texture_2d(
    g: &mut impl Gpu,
    target: GLenum,
    attachment: GLenum,
    textarget: GLenum,
    texture: GLuint,
    level: GLint,
) {
    const CALL: &str = "glFramebufferTexture2D";
    fb_call(g, |c, dev| {
        let s = &mut c.gl;
        (|| {
            let Some(bound) = binding_of(s, target) else { return Err(s.invalid_enum(target)) };
            let at = points(attachment, s.api())?;
            let object = if texture != 0 {
                let object = match textarget {
                    GL_TEXTURE_2D => GL_TEXTURE_2D,
                    GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => GL_TEXTURE_CUBE_MAP,
                    _ => return Err(GL_INVALID_ENUM),
                };
                // GLES 2.0 §4.4.3: level must be 0 (no
                // GL_OES_fbo_render_mipmap). ES 3.0.6 §4.4.2.4: any level
                // from 0 to log2 of the target's largest size.
                let es3 = s.api() == super::state::Api::Es3;
                if level != 0 && !(es3 && tex::max_size(object, level).is_some()) {
                    return Err(GL_INVALID_VALUE);
                }
                Some(object)
            } else {
                None
            };
            if let Some(object) = object {
                match s.texture_target(texture) {
                    Some(t) if t == object => {}
                    _ => return Err(GL_INVALID_OPERATION),
                }
            }
            if bound == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let attached = object.map(|_| Attachment {
                kind: GL_TEXTURE,
                name: texture,
                face: textarget,
                level,
                layer: 0,
                orphan: 0,
            });
            for &i in at {
                s.attach(bound, i, attached);
            }
            Ok(())
        })()?;
        c.push_released(dev, CALL);
        Ok(())
    });
}

/// `glFramebufferTextureLayer` (ES 3.0.6 §4.4.2.4), in an ES 3.0 context:
/// layer `layer` of level `level` of a 3D or 2D array texture. Enums,
/// then the texture's target, then the level and layer, then the
/// binding. With texture 0 the level and layer are ignored and the point
/// is detached.
pub fn framebuffer_texture_layer(g: &mut impl Gpu, target: GLenum, attachment: GLenum, texture: GLuint, level: GLint,
    layer: GLint) {
    const CALL: &str = "glFramebufferTextureLayer";
    fb_call(g, |c, dev| {
        if !super::require_es3(c) {
            return Ok(());
        }
        let s = &mut c.gl;
        (|| {
            let Some(bound) = binding_of(s, target) else { return Err(GL_INVALID_ENUM) };
            let at = points(attachment, s.api())?;
            let attached = if texture != 0 {
                let object = s.texture_target(texture).ok_or(GL_INVALID_OPERATION)?;
                if object != super::es3::GL_TEXTURE_3D && object != super::es3::GL_TEXTURE_2D_ARRAY {
                    return Err(GL_INVALID_OPERATION);
                }
                // The level's largest depth bounds the layer: a 3D
                // texture's shrinks with the level, a 2D array's is
                // GL_MAX_ARRAY_TEXTURE_LAYERS.
                let depth = tex::max_depth(object, level).ok_or(GL_INVALID_VALUE)?;
                if !(0..depth).contains(&layer) {
                    return Err(GL_INVALID_VALUE);
                }
                Some(Attachment { kind: GL_TEXTURE, name: texture, face: object, level, layer, orphan: 0 })
            } else {
                None
            };
            if bound == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            for &i in at {
                s.attach(bound, i, attached);
            }
            Ok(())
        })()?;
        c.push_released(dev, CALL);
        Ok(())
    });
}

/// `glGetFramebufferAttachmentParameteriv` (§6.1.3; ES 3.0.6 §6.1.13):
/// enums, then the binding, then what the point holds; or `None` after
/// recording the error.
///
/// An OpenGL ES 2.0 context answers GLES 2.0's four pnames and
/// `GL_EXT_color_buffer_half_float`'s component type, for a framebuffer
/// object. An ES 3.0 context answers Table 6.14's every pname, for the
/// default framebuffer's `GL_BACK`, `GL_DEPTH` and `GL_STENCIL` too.
pub fn get_framebuffer_attachment_parameter(
    g: &mut impl Gpu,
    target: GLenum,
    attachment: GLenum,
    pname: GLenum,
) -> Option<GLint> {
    use super::es3::{
        GL_FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE, GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING, GL_FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE, GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE, GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER,
    };
    const PNAMES: [GLenum; 5] = [
        GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
        GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE,
        GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT,
    ];
    const SIZES: [GLenum; 6] = [
        GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_GREEN_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_BLUE_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE,
        GL_FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE,
    ];
    state(g, |s| {
        let value = (|| {
            let Some(name) = binding_of(s, target) else { return Err(s.invalid_enum(target)) };
            let es3 = s.api() == super::state::Api::Es3;
            let known = PNAMES.contains(&pname)
                || (es3 && (SIZES.contains(&pname)
                    || pname == GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
                    || pname == GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER));
            if es3 && name == 0 {
                // ES 3.0.6 §6.1.13: the default framebuffer's attachments
                // are GL_BACK, GL_DEPTH and GL_STENCIL.
                let i = match attachment {
                    GL_BACK => 0,
                    super::es3::GL_DEPTH => DEPTH_POINT,
                    super::es3::GL_STENCIL => STENCIL_POINT,
                    _ => return Err(GL_INVALID_OPERATION),
                };
                if !known {
                    return Err(GL_INVALID_ENUM);
                }
                return s.default_attachment_parameter(i, pname);
            }
            let at = match points(attachment, s.api()) {
                Ok(at) => at,
                // ES 3.0.6 §6.1.13: an attachment the bound framebuffer
                // does not have is GL_INVALID_OPERATION (GL_BACK on an
                // object included); GLES 2.0 says GL_INVALID_ENUM.
                Err(_) if es3 && (attachment == GL_BACK
                    || attachment == super::es3::GL_DEPTH
                    || attachment == super::es3::GL_STENCIL) =>
                {
                    return Err(GL_INVALID_OPERATION);
                }
                Err(error) => return Err(error),
            };
            if !known {
                return Err(GL_INVALID_ENUM);
            }
            if name == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let f = s.framebuffer(name);
            // GL_DEPTH_STENCIL_ATTACHMENT answers what both points hold,
            // and is GL_INVALID_OPERATION when they differ (ES 3.0.6
            // §6.1.13), as for its component type.
            let held: Option<Attachment> = f.points[at[0]];
            if at.len() == 2 {
                if f.points[at[1]] != held {
                    return Err(GL_INVALID_OPERATION);
                }
                if pname == GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT && held.is_some() {
                    return Err(GL_INVALID_OPERATION);
                }
            }
            let Some(a) = held else {
                // NONE answers its type; in ES 3.0 its name too, 0, and
                // every other pname is GL_INVALID_OPERATION.
                return match pname {
                    GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ok(GL_NONE as GLint),
                    GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME if es3 => Ok(0),
                    _ if es3 => Err(GL_INVALID_OPERATION),
                    _ => Err(GL_INVALID_ENUM),
                };
            };
            let texture_only = [
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL,
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE,
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER,
            ];
            if a.kind == GL_RENDERBUFFER && texture_only.contains(&pname) {
                return Err(GL_INVALID_ENUM);
            }
            let image = s.attachment_image(&a);
            Ok(match pname {
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => a.kind as GLint,
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => a.name as GLint,
                // GL_EXT_color_buffer_half_float §6.1.3: FLOAT for a
                // floating-point image, UNSIGNED_NORMALIZED_EXT for a
                // fixed-point one (depth included). A stencil image's
                // indices are unsigned integers, UNSIGNED_INT, as ES 3.0.6
                // §6.1.13 (where the query became core) answers; an
                // attachment whose object holds no image has none (NONE).
                // At the stencil point a depth-stencil image answers its
                // stencil's.
                GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT => component_type(image, at[0]) as GLint,
                GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => match image.map(|i| i.renderable) {
                    Some(Renderable::Color(c)) if c.srgb => super::es3::GL_SRGB as GLint,
                    _ => GL_LINEAR as GLint,
                },
                p if SIZES.contains(&p) => {
                    let sizes = image.map_or([0; 6], |i| i.renderable.sizes());
                    let k = SIZES.iter().position(|&q| q == p).expect("a size pname");
                    // A point answers its own buffer's bits: the depth point
                    // no stencil, the stencil point no depth.
                    match (at.len(), at[0], k) {
                        (1, DEPTH_POINT, 5) | (1, STENCIL_POINT, 4) => 0,
                        _ => sizes[k],
                    }
                }
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => a.level,
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER => a.layer,
                // The face of a cube map; 0 for any other texture.
                _ => if (GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z).contains(&a.face) {
                    a.face as GLint
                } else {
                    0
                },
            })
        })();
        value.map_err(|error| s.set_error(error)).ok()
    })
    .flatten()
}

/// `GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE` of `image` at point `i`.
pub(crate) fn component_type(image: Option<Image>, i: usize) -> GLenum {
    let Some(image) = image else { return GL_NONE };
    match image.renderable {
        Renderable::Stencil(_) => GL_UNSIGNED_INT,
        Renderable::DepthStencil(..) if i == STENCIL_POINT => GL_UNSIGNED_INT,
        _ => image.component,
    }
}

/// The component type of sized format `s` (ES 3.0.6 §6.1.13): its kind,
/// with a depth format's depth values floats for `DEPTH_COMPONENT32F` and
/// `DEPTH32F_STENCIL8` and normalized otherwise.
pub(crate) fn sized_component(s: &tex::Sized) -> GLenum {
    use tex::Kind;
    match s.kind {
        Kind::Float => GL_FLOAT,
        Kind::Int => GL_INT,
        Kind::Uint => GL_UNSIGNED_INT,
        Kind::Snorm => super::es3::GL_SIGNED_NORMALIZED,
        Kind::Depth | Kind::DepthStencil if s.depth_bits == 32 => GL_FLOAT,
        Kind::Unorm | Kind::Depth | Kind::DepthStencil => GL_UNSIGNED_NORMALIZED_EXT,
    }
}

/// The component type of an unsized texture image of `type_`: floats
/// for the float and half-float types (`GL_EXT_color_buffer_half_float`
/// §6.1.3), normalized otherwise.
pub(crate) fn type_component(type_: GLenum) -> GLenum {
    match type_ {
        GL_FLOAT | GL_HALF_FLOAT_OES | super::es3::GL_HALF_FLOAT => GL_FLOAT,
        _ => GL_UNSIGNED_NORMALIZED_EXT,
    }
}

/// The component type of a renderbuffer of internal format `format`.
pub(crate) fn renderbuffer_component(format: GLenum) -> GLenum {
    match format {
        GL_RGBA16F_EXT | GL_RGB16F_EXT | GL_R16F_EXT | GL_RG16F_EXT => GL_FLOAT,
        GL_STENCIL_INDEX8 => GL_UNSIGNED_INT,
        format => tex::sized(format).map_or(GL_UNSIGNED_NORMALIZED_EXT, |s| sized_component(s)),
    }
}
