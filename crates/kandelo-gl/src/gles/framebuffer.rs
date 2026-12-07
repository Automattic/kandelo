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
use kgpu_stream::fb;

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

/// The attachment points, in `fb::ATTACHMENTS` order: color, depth,
/// stencil.
pub const ATTACHMENTS: [GLenum; 3] = [GL_COLOR_ATTACHMENT0, GL_DEPTH_ATTACHMENT, GL_STENCIL_ATTACHMENT];

/// A renderbuffer object (Table 6.23).
#[derive(Clone, Debug)]
pub struct Renderbuffer {
    pub format: GLenum,
    pub width: i32,
    pub height: i32,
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
            format: GL_RGBA4, width: 0, height: 0, stored: false, exec: None, sibling: None, gl_sibling: None,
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
            format, width, height, stored: true, exec: Some(exec), sibling: Some(handle), gl_sibling: None,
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
            format, width, height, stored: true, exec: Some(exec), sibling: None, gl_sibling: Some(image),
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
            _ => [0, 0, 0, 0, 0, 8],
        }
    }
}

/// What one attachment point names (Table 6.24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// `GL_RENDERBUFFER` or `GL_TEXTURE`.
    pub kind: GLenum,
    pub name: GLuint,
    /// For a texture, `GL_TEXTURE_2D` or the cube face attached; 0 for a
    /// renderbuffer. The level is always 0 (§4.4.3).
    pub face: GLenum,
    /// 0 while the attachment is the object `name` names. Deleting the
    /// object while another framebuffer is bound leaves this attachment
    /// naming it and holding it: the object lives on as orphan `orphan`
    /// (`State`'s orphans) while any attachment holds it (ES 2.0.25
    /// Appendix C.1.3), and a new object under the name is another one.
    pub orphan: u32,
}

/// What an attached image is renderable as, with its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renderable {
    /// Color, with its (format, type) as a pixel pair and its RGBA bits.
    Color { format: GLenum, type_: GLenum, bits: [i32; 4] },
    Depth(i32),
    Stencil(i32),
    /// Color-renderable by the letter of `GL_EXT_color_buffer_half_float`
    /// (an `GL_RGB16F_EXT` renderbuffer) but not by WebGL 2: attachment
    /// complete, and the framebuffer `GL_FRAMEBUFFER_UNSUPPORTED`.
    UnsupportedColor,
    /// Renderable at no attachment point.
    Not,
}

/// One attached image as completeness sees it.
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub width: i32,
    pub height: i32,
    pub renderable: Renderable,
    /// A half-float image (`GL_EXT_color_buffer_half_float`): its
    /// components are floating point.
    pub float: bool,
    /// What the executor attaches: (kind, executor name, target), once the
    /// object has an executor object.
    pub exec: Option<(u32, u32, u32)>,
}

/// What a texture image of `format` and `type_` is renderable as: Table
/// 4.5's colors as unsized pairs, RGBA and RGB bytes
/// (`GL_OES_rgb8_rgba8`), RGBA half floats
/// (`GL_EXT_color_buffer_half_float`, which names only "RGBA, RGBA,
/// HALF_FLOAT_OES" textures renderable, and RED and RG ones with
/// `GL_EXT_texture_rg`), and RED and RG bytes (`GL_EXT_texture_rg`).
pub(crate) fn texture_renderable(format: GLenum, type_: GLenum) -> Renderable {
    match color_texture(format, type_) {
        // A BGRA image is RGBA8 storage: the framebuffer reads and copies
        // it as RGBA bytes, as the executor holds it.
        Some(bits) => Renderable::Color { format: super::format::desc_format(format), type_, bits },
        None => Renderable::Not,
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
    match format {
        GL_RGBA4 => Renderable::Color { format: GL_RGBA, type_: GL_UNSIGNED_SHORT_4_4_4_4, bits: [4; 4] },
        GL_RGB5_A1 => Renderable::Color { format: GL_RGBA, type_: GL_UNSIGNED_SHORT_5_5_5_1, bits: [5, 5, 5, 1] },
        GL_RGB565 => Renderable::Color { format: GL_RGB, type_: GL_UNSIGNED_SHORT_5_6_5, bits: [5, 6, 5, 0] },
        GL_RGB8_OES => Renderable::Color { format: GL_RGB, type_: GL_UNSIGNED_BYTE, bits: [8, 8, 8, 0] },
        GL_RGBA8_OES => Renderable::Color { format: GL_RGBA, type_: GL_UNSIGNED_BYTE, bits: [8; 4] },
        // GL_EXT_texture_format_BGRA8888: RGBA8 storage, read and copied
        // as RGBA bytes.
        GL_BGRA_EXT | GL_BGRA8_EXT => Renderable::Color { format: GL_RGBA, type_: GL_UNSIGNED_BYTE, bits: [8; 4] },
        GL_RGBA16F_EXT => Renderable::Color { format: GL_RGBA, type_: GL_HALF_FLOAT_OES, bits: [16; 4] },
        GL_RGB16F_EXT => Renderable::UnsupportedColor,
        GL_R8_EXT => Renderable::Color { format: GL_RED_EXT, type_: GL_UNSIGNED_BYTE, bits: [8, 0, 0, 0] },
        GL_RG8_EXT => Renderable::Color { format: GL_RG_EXT, type_: GL_UNSIGNED_BYTE, bits: [8, 8, 0, 0] },
        GL_R16F_EXT => Renderable::Color { format: GL_RED_EXT, type_: GL_HALF_FLOAT_OES, bits: [16, 0, 0, 0] },
        GL_RG16F_EXT => Renderable::Color { format: GL_RG_EXT, type_: GL_HALF_FLOAT_OES, bits: [16, 16, 0, 0] },
        GL_DEPTH_COMPONENT16 => Renderable::Depth(16),
        GL_STENCIL_INDEX8 => Renderable::Stencil(8),
        _ => Renderable::Not,
    }
}

/// A framebuffer object: its three attachment points, and what its
/// executor framebuffer holds.
#[derive(Clone, Debug, Default)]
pub struct Framebuffer {
    pub points: [Option<Attachment>; 3],
    exec: Option<u32>,
    /// Per point, what the executor framebuffer has attached: (kind,
    /// executor name, target).
    sent: [Option<(u32, u32, u32)>; 3],
}

impl Framebuffer {
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    pub(crate) fn set_exec(&mut self, exec: u32) {
        self.exec = Some(exec);
    }

    pub(crate) fn sent_mut(&mut self) -> &mut [Option<(u32, u32, u32)>; 3] {
        &mut self.sent
    }

    /// Forgets every point the executor detached when it destroyed object
    /// `exec` of `kind`.
    pub(crate) fn forget_exec(&mut self, kind: u32, exec: u32) {
        for sent in self.sent.iter_mut().filter(|s| s.is_some_and(|(k, e, _)| (k, e) == (kind, exec))) {
            *sent = None;
        }
    }
}

/// The attachment point's index, or `GL_INVALID_ENUM`.
fn point(attachment: GLenum) -> Result<usize, GLenum> {
    ATTACHMENTS.iter().position(|&a| a == attachment).ok_or(GL_INVALID_ENUM)
}

impl Context {
    /// Queues the destroy records of the deleted objects whose last
    /// framebuffer attachment let go of them (`State::take_released`).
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

/// `glCheckFramebufferStatus` (§4.4.5). A bad target is `GL_INVALID_ENUM`
/// and answers 0.
pub fn check_framebuffer_status(g: &mut impl Gpu, target: GLenum) -> GLenum {
    state(g, |s| {
        if target != GL_FRAMEBUFFER {
            s.set_error(GL_INVALID_ENUM);
            return 0;
        }
        s.framebuffer_status()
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

/// `glRenderbufferStorage` (§4.4.3): enums, then sizes, then the binding.
pub fn renderbuffer_storage(g: &mut impl Gpu, target: GLenum, internalformat: GLenum, width: GLsizei, height: GLsizei) {
    const CALL: &str = "glRenderbufferStorage";
    fb_call(g, |c, dev| {
        if target != GL_RENDERBUFFER || !RENDERBUFFER_FORMATS.contains(&internalformat) {
            return Err(GL_INVALID_ENUM);
        }
        let max = kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
        if !(0..=max).contains(&width) || !(0..=max).contains(&height) {
            return Err(GL_INVALID_VALUE);
        }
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
            format: internalformat, width, height, stored: true, exec: rb.exec, sibling: None, gl_sibling: None,
            source_of: None,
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
                c.push(dev, CALL, Command::RenderbufferCreate { renderbuffer: exec });
                exec
            }
        };
        let internalformat = exec_renderbuffer_format(internalformat);
        c.push(dev, CALL, Command::RenderbufferStorage { renderbuffer: exec, internalformat, width, height });
        Ok(())
    });
}

/// `glGetRenderbufferParameteriv` (§6.1.3): the bound renderbuffer's
/// Table 6.23 state, or `None` after recording the error.
pub fn get_renderbuffer_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<GLint> {
    const PNAMES: [GLenum; 9] = [
        GL_RENDERBUFFER_WIDTH,
        GL_RENDERBUFFER_HEIGHT,
        GL_RENDERBUFFER_INTERNAL_FORMAT,
        GL_RENDERBUFFER_RED_SIZE,
        GL_RENDERBUFFER_GREEN_SIZE,
        GL_RENDERBUFFER_BLUE_SIZE,
        GL_RENDERBUFFER_ALPHA_SIZE,
        GL_RENDERBUFFER_DEPTH_SIZE,
        GL_RENDERBUFFER_STENCIL_SIZE,
    ];
    state(g, |s| {
        let value = (|| {
            if target != GL_RENDERBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            let i = PNAMES.iter().position(|&p| p == pname).ok_or(GL_INVALID_ENUM)?;
            let name = s.renderbuffer_binding();
            if name == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let rb = s.renderbuffer(name);
            Ok(match i {
                0 => rb.width,
                1 => rb.height,
                2 => rb.format as GLint,
                _ => rb.sizes()[i - 3],
            })
        })();
        value.map_err(|error| s.set_error(error)).ok()
    })
    .flatten()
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
            if target != GL_FRAMEBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            let i = point(attachment)?;
            if renderbuffer != 0 && renderbuffertarget != GL_RENDERBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            if s.framebuffer_binding() == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            if renderbuffer != 0 && !s.renderbuffer_exists(renderbuffer) {
                return Err(GL_INVALID_OPERATION);
            }
            let attached = (renderbuffer != 0)
                .then_some(Attachment { kind: GL_RENDERBUFFER, name: renderbuffer, face: 0, orphan: 0 });
            s.attach(i, attached);
            Ok(())
        })()?;
        c.push_released(dev, CALL);
        Ok(())
    });
}

/// `glFramebufferTexture2D` (§4.4.3): enums, then the level, then the
/// binding, then the texture and its target. With texture 0 the target and
/// level are ignored and the point is detached.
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
            if target != GL_FRAMEBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            let i = point(attachment)?;
            let object = if texture != 0 {
                let object = match textarget {
                    GL_TEXTURE_2D => GL_TEXTURE_2D,
                    GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => GL_TEXTURE_CUBE_MAP,
                    _ => return Err(GL_INVALID_ENUM),
                };
                // §4.4.3: level must be 0 (no GL_OES_fbo_render_mipmap).
                if level != 0 {
                    return Err(GL_INVALID_VALUE);
                }
                Some(object)
            } else {
                None
            };
            if s.framebuffer_binding() == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            if let Some(object) = object {
                match s.texture_target(texture) {
                    Some(t) if t == object => {}
                    _ => return Err(GL_INVALID_OPERATION),
                }
            }
            let attached = object.map(|_| Attachment { kind: GL_TEXTURE, name: texture, face: textarget, orphan: 0 });
            s.attach(i, attached);
            Ok(())
        })()?;
        c.push_released(dev, CALL);
        Ok(())
    });
}

/// `glGetFramebufferAttachmentParameteriv` (§6.1.3): enums, then the
/// binding, then what the point holds; or `None` after recording the
/// error.
pub fn get_framebuffer_attachment_parameter(
    g: &mut impl Gpu,
    target: GLenum,
    attachment: GLenum,
    pname: GLenum,
) -> Option<GLint> {
    const PNAMES: [GLenum; 5] = [
        GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE,
        GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL,
        GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE,
        GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT,
    ];
    state(g, |s| {
        let value = (|| {
            if target != GL_FRAMEBUFFER {
                return Err(GL_INVALID_ENUM);
            }
            let i = point(attachment)?;
            if !PNAMES.contains(&pname) {
                return Err(GL_INVALID_ENUM);
            }
            let name = s.framebuffer_binding();
            if name == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let Some(a) = s.framebuffer(name).points[i] else {
                // NONE answers its type and nothing else.
                return if pname == GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE { Ok(GL_NONE as GLint) } else { Err(GL_INVALID_ENUM) };
            };
            Ok(match pname {
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => a.kind as GLint,
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => a.name as GLint,
                // GL_EXT_color_buffer_half_float §6.1.3: FLOAT for a
                // floating-point image, UNSIGNED_NORMALIZED_EXT for a
                // fixed-point one (depth included). A stencil image's
                // indices are unsigned integers, UNSIGNED_INT, as ES 3.0.6
                // §6.1.13 (where the query became core) answers; an
                // attachment whose object holds no image has none (NONE).
                GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE_EXT => s.attachment_component_type(&a) as GLint,
                _ if a.kind == GL_RENDERBUFFER => return Err(GL_INVALID_ENUM),
                GL_FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => 0,
                // The face of a cube map; 0 for a 2D texture.
                _ => if a.face == GL_TEXTURE_2D { 0 } else { a.face as GLint },
            })
        })();
        value.map_err(|error| s.set_error(error)).ok()
    })
    .flatten()
}
