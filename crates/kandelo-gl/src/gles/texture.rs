//! Texture objects (GLES 2.0.25 §3.7): the per-object model, and the GL
//! calls that specify, update, copy, parameterize, generate, create and
//! delete them.
//!
//! Ownership: each `Texture` holds what GLES makes it hold (§3.7.12): its
//! target, every image's width, height, format and type for each face and
//! level, and its parameters. The model is authoritative: every error is
//! decided here, every query is answered from it with no kgpu call, and
//! completeness (§3.7.10, §3.8.2) is computed from it for slice 4's draws.
//!
//! What reaches the executor is lowered here (Rust policy, not the host's):
//!
//! - Each texture gets an executor name of the driver's choosing the first
//!   time the executor must hold something for it: an image with an area,
//!   or a copy into one. Until then nothing is encoded, so dEQP's per-case
//!   reset (0x0 images and the initial parameters on every unit's default
//!   textures) encodes nothing. A new executor texture has the initial
//!   parameters, and only the ones that differ are encoded after its
//!   `TextureCreate`, and after that only changes.
//! - Uploads are repacked to tight rows in a staging copy in the driver's
//!   heap (`format`), so the caller may reuse its memory once the call
//!   returns. The staging copy goes in the submission's staging arena, a
//!   READ entry of its buffer table, and is held with its stream until the
//!   submission retires, even
//!   past the context's destroy (`CommandBuffer`, Ruling S13). A failed
//!   staging allocation first releases what has retired
//!   (`Context::stage`).
//! - The executor holds at most `tex::MAX_TEXTURES` textures per context;
//!   an image that would need another is `GL_OUT_OF_MEMORY` here.
//! - A sub-image of a type other than its image's is converted to the
//!   image's type.
//! - Copies read the bound framebuffer (`TextureCopy`, `TextureCopySub`),
//!   after the executor is made to target it (`State::sync_target`). A
//!   copied image's type follows the source, as WebGL 2's effective
//!   internal format for an unsized one does (`copy_type`). A copy into the
//!   image the bound framebuffer has attached would read itself (§4.4.4:
//!   undefined texels), which WebGL 2 refuses: CopyTexImage2D then
//!   re-specifies the image without contents, and CopyTexSubImage2D
//!   leaves it.
//! - A sub-copy carries the image's pair and the color buffer's, so the
//!   executor can make one between component sizes, which WebGL 2 refuses
//!   as a single copy, in steps it accepts (Ruling S17). Its rectangle is
//!   clipped to the color buffer first: texels whose source lies outside
//!   are undefined (§4.3.1), and they are left as they were, which is
//!   what WebGL 2's own copy does and what every step of the executor's
//!   does too.
//!
//! The default textures (name 0) are two objects of the context shared by
//! every unit (§3.7.13); named textures live in `State` by GL name.

use super::format;
use super::state::ExecNames;
use super::*;
use alloc::vec::Vec;
use kgpu_stream::{TextureCopy, TextureCopySub, TextureImage, TextureSubImage, tex};

/// Levels 0 through log2(`GL_MAX_TEXTURE_SIZE`).
pub const LEVELS: usize = tex::MAX_LEVEL_2D as usize + 1;
const _: () = assert!(tex::MAX_LEVEL_CUBE <= tex::MAX_LEVEL_2D);

/// One specified image (§3.7.12). A 0x0 image is specified; its texture is
/// incomplete (§3.7.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub width: i32,
    pub height: i32,
    /// The base internal format, which is also its format (§3.7.1).
    pub format: GLenum,
    pub type_: GLenum,
}

/// A texture object's state, and what its executor texture holds.
#[derive(Clone, Debug)]
pub struct Texture {
    /// `GL_TEXTURE_2D`, `GL_TEXTURE_CUBE_MAP` or `GL_TEXTURE_EXTERNAL_OES`.
    pub target: GLenum,
    /// By face (one for 2D, six for a cube map, +X first), then level.
    images: [[Option<Level>; LEVELS]; 6],
    /// `tex::PARAMS` order: min filter, mag filter, wrap S, wrap T.
    params: [GLenum; 4],
    /// The executor's name for it, once it has one.
    exec: Option<u32>,
    /// The parameters the executor texture has.
    sent: [GLenum; 4],
    /// The GEM handle (on the driver's DRM file, `drm::Handles`) of the
    /// BO this texture is an EGLImage sibling of (`GL_OES_EGL_image`):
    /// its level 0 is the BO's storage. The texture holds one reference
    /// until it is re-specified (orphaned) or destroyed.
    sibling: Option<u32>,
    /// Its level 0 is the EGLImage of that handle, of a GL object's
    /// storage (stream version 19, `glEGLImageTargetTexture2DOES`): a
    /// sibling of no BO, which holds no handle reference.
    gl_sibling: Option<usize>,
    /// The images that are sources of GL-object EGLImages (`egl::image`),
    /// one bit per level for each face. EGL 1.5 §3.9.1's resource is the
    /// (face, level) image, so each has its own mark (Task 12 review M3).
    /// A mark lasts until the texture is re-specified there (orphaned) or
    /// deleted; destroying the image leaves it, since siblings may still
    /// share the storage (Task 12 review I1).
    sources: [u16; 6],
    /// The handles of the images it is the source of while any mark
    /// stands: they share its storage (`storage`).
    source_images: Vec<usize>,
}

const _: () = assert!(LEVELS <= 16, "a source mark holds one bit per level");

const INITIAL_PARAMS: [GLenum; 4] = [tex::PARAMS[0].1, tex::PARAMS[1].1, tex::PARAMS[2].1, tex::PARAMS[3].1];

/// An external texture's initial parameters (GL_OES_EGL_image_external
/// §3.7.12): LINEAR filters and CLAMP_TO_EDGE wraps.
const EXTERNAL_PARAMS: [GLenum; 4] = [GL_LINEAR, GL_LINEAR, GL_CLAMP_TO_EDGE, GL_CLAMP_TO_EDGE];

/// The executor target of a texture of `target`. WebGL 2 has no external
/// textures (GL_OES_EGL_image_external), and every EGLImage this driver
/// makes is one RGBA plane, so an external texture is a 2D texture in the
/// executor: created, bound and sampled as one. Its parameters are kept to
/// what an external texture allows, so it samples as one.
pub fn exec_target(target: GLenum) -> GLenum {
    if target == GL_TEXTURE_EXTERNAL_OES { GL_TEXTURE_2D } else { target }
}

impl Texture {
    pub fn new(target: GLenum) -> Self {
        // The executor's new texture has the 2D initial parameters
        // (`sent`), so an external texture's differing ones are encoded
        // when it gets one (`ensure_exec`).
        let params = if target == GL_TEXTURE_EXTERNAL_OES { EXTERNAL_PARAMS } else { INITIAL_PARAMS };
        Self {
            target, images: [[None; LEVELS]; 6], params, exec: None, sent: INITIAL_PARAMS, sibling: None,
            gl_sibling: None, sources: [0; 6], source_images: Vec::new(),
        }
    }

    /// An EGLImage sibling, of a BO or of a GL object's image.
    pub fn is_sibling(&self) -> bool {
        self.sibling.is_some() || self.gl_sibling.is_some()
    }

    /// The executor storage its images live in (slice 7 Task 1 review
    /// M1): its own executor texture, the BO it is a sibling of, the
    /// GL-object image it is a sibling of, and the images whose source it
    /// is. Two objects that share any of these share storage, whatever
    /// their names.
    pub(crate) fn storage(&self) -> Vec<super::state::Storage> {
        use super::state::Storage;
        let mut out: Vec<Storage> = self.source_images.iter().map(|&i| Storage::Image(i)).collect();
        out.extend(self.exec.map(Storage::Texture));
        out.extend(self.sibling.map(Storage::Bo));
        out.extend(self.gl_sibling.map(Storage::Image));
        out
    }

    /// Makes this 2D texture a sibling of a GL-object EGLImage whose
    /// storage is `level0`, as `become_sibling` does for a BO; it is no
    /// longer any image's source. Returns the BO reference an earlier
    /// relation held.
    pub(crate) fn become_gl_sibling(&mut self, level0: Level, image: usize) -> Option<u32> {
        self.images = [[None; LEVELS]; 6];
        self.images[0][0] = Some(level0);
        self.gl_sibling = Some(image);
        self.sources = [0; 6];
        self.source_images.clear();
        self.sibling.take()
    }

    /// The face's executor target: `GL_TEXTURE_2D`, or a cube face.
    fn face_target(&self, face: usize) -> GLenum {
        if self.target == GL_TEXTURE_CUBE_MAP { GL_TEXTURE_CUBE_MAP_POSITIVE_X + face as GLenum } else { GL_TEXTURE_2D }
    }

    /// Complete for its own filter (§3.7.10), as KHR_gl_image's
    /// `glGenerateMipmap` orphaning rule reads "complete".
    fn complete_for_filter(&self) -> bool {
        match (self.target == GL_TEXTURE_CUBE_MAP, self.needs_mipmaps()) {
            (true, true) => self.mipmap_cube_complete(),
            (true, false) => self.cube_complete(),
            (false, true) => self.mipmap_complete(0),
            (false, false) => self.images[0][0].is_some_and(|l| l.width > 0 && l.height > 0),
        }
    }

    /// Image (`face`, `level`) is the source of a GL-object EGLImage.
    pub(crate) fn is_source(&self, face: usize, level: usize) -> bool {
        self.sources[face] & (1 << level) != 0
    }

    /// Marks image (`face`, `level`) as the source of EGLImage `image`.
    pub(crate) fn mark_source(&mut self, face: usize, level: usize, image: usize) {
        self.sources[face] |= 1 << level;
        self.source_images.push(image);
    }

    /// If this texture is an image's source: the commands that orphan it
    /// (stream version 19), giving it fresh executor storage and copying
    /// back each of its images with an area but `skip`, so only the image's
    /// level leaves it. It is no longer any image's source: WebGL 2 keeps
    /// one storage per texture, so the images of its other faces or levels
    /// keep the old storage and the texture keeps copies of them (Known
    /// gaps).
    fn orphan_source(&mut self, skip: Option<(usize, usize)>) -> Vec<Command> {
        let marked = core::mem::take(&mut self.sources) != [0; 6];
        self.source_images.clear();
        let (true, Some(exec)) = (marked, self.exec) else { return Vec::new() };
        let mut out = alloc::vec![Command::TextureOrphan { texture: exec }];
        for face in 0..self.faces() {
            for (level, image) in self.images[face].iter().enumerate() {
                let Some(l) = image.filter(|l| l.width > 0 && l.height > 0) else { continue };
                if skip == Some((face, level)) {
                    continue;
                }
                out.push(Command::TextureKeep(kgpu_stream::TextureKeep {
                    texture: exec,
                    face: self.face_target(face),
                    level: level as i32,
                    desc: kgpu_stream::ImageDesc {
                        width: l.width,
                        height: l.height,
                        format: format::desc_format(l.format),
                        type_: l.type_,
                    },
                }));
            }
        }
        out
    }

    /// Re-specifying image (`face`, `level`) orphans the source of an image
    /// of exactly that image (KHR_gl_image issue 2), and ends a GL-object
    /// sibling relation (the executor gives it fresh storage itself).
    fn respecify(&mut self, face: usize, level: usize) -> Vec<Command> {
        self.gl_sibling = None;
        if self.is_source(face, level) { self.orphan_source(Some((face, level))) } else { Vec::new() }
    }

    /// The BO handle this texture is a sibling of, if it is one.
    pub fn sibling(&self) -> Option<u32> {
        self.sibling
    }

    /// Ends the sibling relation (re-specification orphans it, OES_EGL_image),
    /// handing back the handle reference it held.
    pub(crate) fn take_sibling(&mut self) -> Option<u32> {
        self.sibling.take()
    }

    /// Makes this 2D texture a sibling of BO `handle`, whose storage is
    /// `level0`: every other image is gone, as `glEGLImageTargetTexture2DOES`
    /// respecifies the texture. Returns the reference an earlier relation
    /// held.
    pub(crate) fn become_sibling(&mut self, handle: u32, level0: Level) -> Option<u32> {
        self.images = [[None; LEVELS]; 6];
        self.images[0][0] = Some(level0);
        self.gl_sibling = None;
        self.sources = [0; 6];
        self.source_images.clear();
        self.sibling.replace(handle)
    }

    fn faces(&self) -> usize {
        if self.target == GL_TEXTURE_CUBE_MAP { 6 } else { 1 }
    }

    /// Image `level` of face `face` (0 for 2D, 0..6 for a cube map).
    pub fn level(&self, face: usize, level: usize) -> Option<Level> {
        self.images[face][level]
    }

    /// The sizes of face `face`'s images from level 0 while each is
    /// specified, for tests.
    pub fn levels(&self, face: usize) -> Vec<(i32, i32)> {
        self.images[face].iter().map_while(|l| l.map(|l| (l.width, l.height))).collect()
    }

    /// The value of parameter `pname`, or `None` if it is not one.
    pub fn param(&self, pname: GLenum) -> Option<GLenum> {
        tex::PARAMS.iter().position(|&(p, _)| p == pname).map(|i| self.params[i])
    }

    fn min_filter(&self) -> GLenum {
        self.params[0]
    }

    /// The minification filter uses mipmaps (§3.7.7).
    pub fn needs_mipmaps(&self) -> bool {
        !matches!(self.min_filter(), GL_NEAREST | GL_LINEAR)
    }

    /// Face `face`'s mipmap arrays 0 through q are specified with level
    /// 0's format and type and the sizes §3.7.7 requires, and level 0 has
    /// an area (§3.7.10).
    pub(crate) fn mipmap_complete(&self, face: usize) -> bool {
        let Some(base) = self.images[face][0] else { return false };
        if base.width <= 0 || base.height <= 0 {
            return false;
        }
        let q = (base.width.max(base.height) as u32).ilog2() as usize;
        (1..=q).all(|i| {
            let want = ((base.width >> i).max(1), (base.height >> i).max(1));
            self.images[face][i]
                .is_some_and(|l| (l.width, l.height) == want && (l.format, l.type_) == (base.format, base.type_))
        })
    }

    /// The cube map's six level 0 arrays are specified with identical,
    /// positive, square sizes and the same format and type (§3.7.10).
    pub fn cube_complete(&self) -> bool {
        let Some(base) = self.images[0][0] else { return false };
        base.width > 0
            && base.width == base.height
            && self.images.iter().all(|face| face[0] == Some(base))
    }

    /// Cube complete, and each face mipmap complete (§3.7.10).
    pub fn mipmap_cube_complete(&self) -> bool {
        self.cube_complete() && (0..6).all(|f| self.mipmap_complete(f))
    }

    /// Any image a sampler would use is not a power of two in some
    /// dimension (§3.7.7: a non-power-of-two texture).
    pub fn npot(&self) -> bool {
        let faces = self.faces();
        self.images[..faces].iter().flatten().flatten().any(|l| {
            !(l.width as u32).is_power_of_two() || !(l.height as u32).is_power_of_two()
        })
    }

    /// A sampler of this texture returns its texels rather than (0, 0, 0,
    /// 1) (§3.8.2): it is complete for its filter, and an NPOT texture
    /// also clamps to the edge in both directions and needs no mipmaps.
    /// Not queryable; slice 4's draws use it.
    pub fn sampling_complete(&self) -> bool {
        let complete = if self.target == GL_TEXTURE_CUBE_MAP {
            if self.needs_mipmaps() { self.mipmap_cube_complete() } else { self.cube_complete() }
        } else if self.needs_mipmaps() {
            self.mipmap_complete(0)
        } else {
            self.images[0][0].is_some_and(|l| l.width > 0 && l.height > 0)
        };
        let clamps = self.params[2] == GL_CLAMP_TO_EDGE && self.params[3] == GL_CLAMP_TO_EDGE;
        complete && (!self.npot() || (clamps && !self.needs_mipmaps()))
    }

    /// Its executor texture's name, if it has one.
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    /// The commands that give the texture its executor texture, named by
    /// `names`, if it has none yet: `TextureCreate`, then each parameter
    /// that differs from the initial ones. The caller has checked that
    /// `names` is not full.
    fn ensure_exec(&mut self, names: &mut ExecNames, out: &mut Vec<Command>) -> u32 {
        if let Some(exec) = self.exec {
            return exec;
        }
        let exec = names.take();
        self.exec = Some(exec);
        self.sent = INITIAL_PARAMS;
        out.push(Command::TextureCreate { texture: exec, target: exec_target(self.target) });
        self.sync_params(out);
        exec
    }

    /// The `TextureParam` records that bring the executor texture to the
    /// model's parameters, if it has one.
    fn sync_params(&mut self, out: &mut Vec<Command>) {
        let Some(exec) = self.exec else { return };
        for (i, &(pname, _)) in tex::PARAMS.iter().enumerate() {
            if self.sent[i] != self.params[i] {
                out.push(Command::TextureParam { texture: exec, pname, value: self.params[i] });
                self.sent[i] = self.params[i];
            }
        }
    }
}

/// The texture target an image target belongs to, and the face index:
/// `GL_TEXTURE_2D` itself, or one of the six cube faces (§3.7.1).
fn image_target(target: GLenum) -> Option<(GLenum, usize)> {
    match target {
        GL_TEXTURE_2D => Some((GL_TEXTURE_2D, 0)),
        GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => {
            Some((GL_TEXTURE_CUBE_MAP, (target - GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize))
        }
        _ => None,
    }
}

/// The largest image size at `level` of `target`, or `GL_INVALID_VALUE`
/// for a level outside 0..=log2(max) (§3.7.1, §3.7.2).
fn max_size(target: GLenum, level: GLint) -> Result<i32, GLenum> {
    tex::max_size(target, level).ok_or(GL_INVALID_VALUE)
}

/// §3.7.1's size rules for a new image: non-negative and at most the
/// level's maximum; a power of two above level 0; square for a cube face.
fn check_image_size(target: GLenum, level: GLint, width: GLsizei, height: GLsizei) -> Result<(), GLenum> {
    let max = max_size(target, level)?;
    if !(0..=max).contains(&width) || !(0..=max).contains(&height) {
        return Err(GL_INVALID_VALUE);
    }
    let pot = |v: i32| v == 0 || (v as u32).is_power_of_two();
    if level > 0 && (!pot(width) || !pot(height)) {
        return Err(GL_INVALID_VALUE);
    }
    Ok(())
}

/// The calling thread's current context, and the call's error if `f`
/// returns one.
fn texture_call<G: Gpu>(g: &mut G, f: impl FnOnce(&mut Context, &mut G::Dev) -> Result<(), GLenum>) {
    with_context(g, |c, dev| {
        if let Err(error) = f(c, dev) {
            c.gl.set_error(error);
        }
    });
}

/// The bound framebuffer's color pair a copy reads, once it is complete:
/// `GL_INVALID_FRAMEBUFFER_OPERATION` if it is not (§4.4.5), and
/// `GL_INVALID_OPERATION` if it has no color buffer (WebGL 2 refuses the
/// copy; ES 3.0 says so outright).
fn copy_source(c: &Context) -> Result<(GLenum, GLenum), GLenum> {
    if !c.gl.framebuffer_complete() {
        return Err(GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    let source = c.gl.read_color().ok_or(GL_INVALID_OPERATION)?;
    // Copies to or from half floats are a Known gap: EXT_color_buffer_half_float
    // Issue 9 resolves that they are supported (superseding
    // OES_texture_half_float issue 3), but the executor's copy steps are
    // fixed point. Refused rather than half done: a floating-point color
    // buffer is no copy source here.
    if source.1 == GL_HALF_FLOAT_OES {
        return Err(GL_INVALID_OPERATION);
    }
    Ok(source)
}

/// Table 3.9, with `GL_EXT_texture_rg`'s rows: a copy of `source`'s
/// components can give `format`. Alpha needs an alpha source; luminance
/// and red a red one; red-green red and green; RGB red, green and blue.
/// A color buffer is RGBA, RGB, RG or RED.
fn copy_allowed(source: GLenum, format: GLenum) -> Result<(), GLenum> {
    let rank = |f: GLenum| match f {
        GL_RED_EXT => 1,
        GL_RG_EXT => 2,
        GL_RGB => 3,
        _ => 4,
    };
    let need = match format {
        GL_LUMINANCE | GL_RED_EXT => 1,
        GL_RG_EXT => 2,
        GL_RGB => 3,
        _ => 4,
    };
    if rank(source) >= need { Ok(()) } else { Err(GL_INVALID_OPERATION) }
}

/// The type of an image copied as `format` from a `source` pair: what
/// WebGL 2 (ES 3.0 §3.8.5) chooses as the effective internal format of an
/// unsized one. Alpha and luminance copies are bytes; RGB is RGB565 from a
/// source of at most 5/6/5 bits and bytes from RGBA8; RGBA keeps the
/// source's type.
fn copy_type(format: GLenum, source: (GLenum, GLenum)) -> GLenum {
    match (format, source.1) {
        (GL_RGB, GL_UNSIGNED_BYTE) | (GL_ALPHA | GL_LUMINANCE | GL_LUMINANCE_ALPHA | GL_RED_EXT | GL_RG_EXT, _) => {
            GL_UNSIGNED_BYTE
        }
        (GL_RGB, _) => GL_UNSIGNED_SHORT_5_6_5,
        (_, type_) => type_,
    }
}

/// Queues `commands`, in order.
fn push_all(c: &mut Context, dev: &mut impl Device, call: &'static str, commands: Vec<Command>) {
    for command in commands {
        c.push(dev, call, command);
    }
}

/// `glTexImage2D` (§3.7.1). `pixels` is NULL for unspecified contents.
///
/// # Safety
/// `pixels` is NULL or readable for `height` rows of `width` pixels of
/// `format`/`type_`, each but the last padded to `GL_UNPACK_ALIGNMENT`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn tex_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    format: GLenum,
    type_: GLenum,
    pixels: *const u8,
) {
    const CALL: &str = "glTexImage2D";
    texture_call(g, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        if !format::is_texture_format(format) || !tex::TYPES.contains(&type_) {
            return Err(GL_INVALID_ENUM);
        }
        // GL_EXT_texture_format_BGRA8888 (revision 1.4): GL_BGRA8_EXT is
        // a sized internal format of the base format GL_BGRA_EXT.
        let internalformat = match internalformat as GLenum {
            GL_BGRA8_EXT => GL_BGRA_EXT,
            f => f,
        };
        if !format::is_texture_format(internalformat) {
            return Err(GL_INVALID_VALUE);
        }
        check_image_size(object, level, width, height)?;
        if border != 0 || (object == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        let bpp = format::pixel_size(format, type_)?;
        if internalformat != format {
            return Err(GL_INVALID_OPERATION);
        }
        let area = width as usize * height as usize;
        let (texture, names) = c.gl.bound_texture_and_names(object);
        if texture.exec.is_none() && area != 0 && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        let staging = if pixels.is_null() || area == 0 {
            None
        } else {
            let layout = format::client_layout(width as usize, height as usize, bpp, c.gl.unpack(), pixels as usize)
                .ok_or(GL_INVALID_VALUE)?;
            let bgra = format == GL_BGRA_EXT;
            // SAFETY: the caller's rectangle, as the safety contract says.
            let repack = || unsafe { format::repack(pixels, layout, height as usize, bgra) };
            let tight = c.stage(dev, repack)?;
            // A half-float image of a format WebGL 2 has no half-float
            // format for reaches the executor as RGBA
            // (`format::expand_half_to_rgba`, `tex::executor_pair`).
            Some(if format != GL_BGRA_EXT && !tex::executor_pair(format, type_) {
                c.stage(dev, || format::expand_half_to_rgba(&tight, format))?
            } else {
                tight
            })
        };
        // What the executor stores: the image's own pair, except that a
        // BGRA image and a half-float RGB, luminance or alpha image are
        // RGBA.
        let exec_format = format::exec_format(format, type_);
        let (texture, _) = c.gl.bound_texture_and_names(object);
        // Re-specifying a sibling orphans it (OES_EGL_image): the executor
        // gives it fresh storage, and its BO reference is let go. An
        // image's source is orphaned at the image's level (Task 12).
        let orphan = texture.respecify(face, level as usize);
        if let Some(handle) = texture.take_sibling() {
            c.gl.release_sibling(handle);
        }
        push_all(c, dev, CALL, orphan);
        let (texture, names) = c.gl.bound_texture_and_names(object);
        texture.images[face][level as usize] = Some(Level { width, height, format, type_ });
        // Nothing to give the executor: it holds no texture for this one,
        // and an image without an area changes nothing it could sample.
        if texture.exec.is_none() && area == 0 {
            return Ok(());
        }
        let mut commands = Vec::new();
        let exec = texture.ensure_exec(names, &mut commands);
        push_all(c, dev, CALL, commands);
        let image = |buffer, buffer_offset| {
            Command::TextureImage(TextureImage {
                texture: exec,
                face: target,
                level,
                internalformat: exec_format,
                width,
                height,
                format: exec_format,
                type_,
                buffer,
                buffer_offset,
            })
        };
        match staging {
            None => c.push(dev, CALL, image(tex::NO_BUFFER, 0)),
            Some(bytes) => c.push_upload(dev, CALL, image, bytes),
        }
        Ok(())
    });
}

/// `glTexSubImage2D` (§3.7.2).
///
/// # Safety
/// As `tex_image_2d`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn tex_sub_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *const u8,
) {
    const CALL: &str = "glTexSubImage2D";
    texture_call(g, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        if !format::is_texture_format(format) || !tex::TYPES.contains(&type_) {
            return Err(GL_INVALID_ENUM);
        }
        max_size(object, level)?;
        if xoffset < 0 || yoffset < 0 || width < 0 || height < 0 {
            return Err(GL_INVALID_VALUE);
        }
        let bpp = format::pixel_size(format, type_)?;
        // An image must be specified first (as ES 3.0 says outright).
        let image = c.gl.bound_texture(object).level(face, level as usize).ok_or(GL_INVALID_OPERATION)?;
        if i64::from(xoffset) + i64::from(width) > i64::from(image.width)
            || i64::from(yoffset) + i64::from(height) > i64::from(image.height)
        {
            return Err(GL_INVALID_VALUE);
        }
        if format != image.format {
            return Err(GL_INVALID_OPERATION);
        }
        if width == 0 || height == 0 {
            return Ok(());
        }
        // GLES leaves a NULL source undefined; the driver never reads
        // through one (a Kandelo choice, as glReadPixels').
        if pixels.is_null() {
            return Err(GL_INVALID_VALUE);
        }
        let layout = format::client_layout(width as usize, height as usize, bpp, c.gl.unpack(), pixels as usize)
            .ok_or(GL_INVALID_VALUE)?;
        let bgra = format == GL_BGRA_EXT;
        // SAFETY: the caller's rectangle, as the safety contract says.
        let repack = || unsafe { format::repack(pixels, layout, height as usize, bgra) };
        let mut tight = c.stage(dev, repack)?;
        if type_ != image.type_ {
            tight = c.stage(dev, || format::convert(&tight, format, type_, image.type_))?;
        }
        // A BGRA image is RGBA8 in the executor (swizzled above), and a
        // half-float RGB, luminance or alpha image is RGBA.
        let exec_format = format::exec_format(format, image.type_);
        if exec_format != format && !bgra {
            tight = c.stage(dev, || format::expand_half_to_rgba(&tight, format))?;
        }
        let exec = c.gl.bound_texture(object).exec.expect("an image with an area has an executor texture");
        let sub = |buffer, buffer_offset| {
            Command::TextureSubImage(TextureSubImage {
                texture: exec,
                face: target,
                level,
                x: xoffset,
                y: yoffset,
                width,
                height,
                format: exec_format,
                type_: image.type_,
                buffer,
                buffer_offset,
            })
        };
        c.push_upload(dev, CALL, sub, tight);
        Ok(())
    });
}

/// `glCopyTexImage2D` (§3.7.2), from the bound framebuffer.
#[allow(clippy::too_many_arguments)]
pub fn copy_tex_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
) {
    // A Wayland window's frame is reserved first, without the driver
    // lock (slice 5 Task 10, `egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    const CALL: &str = "glCopyTexImage2D";
    texture_call(g, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        if !tex::FORMATS.contains(&internalformat) {
            return Err(GL_INVALID_VALUE);
        }
        check_image_size(object, level, width, height)?;
        if border != 0 || (object == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        let source = copy_source(c)?;
        copy_allowed(source.0, internalformat)?;
        let type_ = copy_type(internalformat, source);
        let feedback = level == 0 && c.gl.color_attachment_is(c.gl.texture_binding(object), target);
        let (texture, names) = c.gl.bound_texture_and_names(object);
        let area = width != 0 && height != 0;
        if texture.exec.is_none() && area && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        let encodes = texture.exec.is_some() || area;
        // Every check passed once the target is synced (which may run out
        // of executor framebuffers); only then does the model change.
        // A window's frame is reserved at its first color use; with no
        // free slot the copy is skipped (slice 5 ruling G9).
        if encodes && !feedback && !c.color_ready(dev) {
            return Ok(());
        }
        let sync = if encodes && !feedback { c.gl.sync_target()? } else { Vec::new() };
        let (texture, _) = c.gl.bound_texture_and_names(object);
        let orphan = texture.respecify(face, level as usize);
        if let Some(handle) = texture.take_sibling() {
            c.gl.release_sibling(handle);
        }
        let (texture, names) = c.gl.bound_texture_and_names(object);
        texture.images[face][level as usize] = Some(Level { width, height, format: internalformat, type_ });
        if !encodes {
            return Ok(());
        }
        let mut commands = orphan;
        let exec = texture.ensure_exec(names, &mut commands);
        commands.extend(sync);
        // From a window surface the rectangle is at storage y, copied with
        // its rows reversed (COPY_FLIP_Y, ruling G9).
        let (flip_y, storage_y) = (c.gl.flip_height().is_some(), c.gl.storage_y(y, height));
        if feedback {
            // The texels a copy from itself would give are undefined
            // (§4.4.4): the image is re-specified without contents.
            commands.push(Command::TextureImage(TextureImage {
                texture: exec,
                face: target,
                level,
                internalformat,
                width,
                height,
                format: internalformat,
                type_,
                buffer: tex::NO_BUFFER,
                buffer_offset: 0,
            }));
        } else {
            commands.push(Command::TextureCopy(TextureCopy {
                texture: exec,
                face: target,
                level,
                internalformat,
                x,
                y: storage_y,
                width,
                height,
                flip_y,
            }));
        }
        push_all(c, dev, CALL, commands);
        Ok(())
    });
}

/// `glCopyTexSubImage2D` (§3.7.2).
#[allow(clippy::too_many_arguments)]
pub fn copy_tex_sub_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    // A Wayland window's frame is reserved first, without the driver
    // lock (slice 5 Task 10, `egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    const CALL: &str = "glCopyTexSubImage2D";
    texture_call(g, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        max_size(object, level)?;
        if xoffset < 0 || yoffset < 0 || width < 0 || height < 0 {
            return Err(GL_INVALID_VALUE);
        }
        let image = c.gl.bound_texture(object).level(face, level as usize).ok_or(GL_INVALID_OPERATION)?;
        if i64::from(xoffset) + i64::from(width) > i64::from(image.width)
            || i64::from(yoffset) + i64::from(height) > i64::from(image.height)
        {
            return Err(GL_INVALID_VALUE);
        }
        // Nor is a half-float image a copy destination (the same Known gap,
        // EXT_color_buffer_half_float Issue 9).
        if image.type_ == GL_HALF_FLOAT_OES {
            return Err(GL_INVALID_OPERATION);
        }
        let source = copy_source(c)?;
        copy_allowed(source.0, image.format)?;
        // A copy from itself leaves undefined texels (§4.4.4): it is left.
        let feedback = level == 0 && c.gl.color_attachment_is(c.gl.texture_binding(object), target);
        // Source texels outside the color buffer are undefined (§4.3.1)
        // and stay as they are (module docs).
        let (source_w, source_h) = c.gl.target_size().expect("a complete framebuffer has a size");
        let x0 = i64::from(x).max(0);
        let y0 = i64::from(y).max(0);
        let x1 = (i64::from(x) + i64::from(width)).min(i64::from(source_w));
        let y1 = (i64::from(y) + i64::from(height)).min(i64::from(source_h));
        if x0 >= x1 || y0 >= y1 || feedback {
            return Ok(());
        }
        if !c.color_ready(dev) {
            return Ok(());
        }
        let exec = c.gl.bound_texture(object).exec.expect("an image with an area has an executor texture");
        let mut commands = c.gl.sync_target()?;
        // Each clipped value lies between the call's and the buffer's, so
        // it fits an i32.
        commands.push(Command::TextureCopySub(TextureCopySub {
            texture: exec,
            face: target,
            level,
            xoffset: (i64::from(xoffset) + x0 - i64::from(x)) as i32,
            yoffset: (i64::from(yoffset) + y0 - i64::from(y)) as i32,
            x: x0 as i32,
            // From a window surface: at storage y, rows reversed (G9).
            y: c.gl.storage_y(y0 as i32, (y1 - y0) as i32),
            width: (x1 - x0) as i32,
            height: (y1 - y0) as i32,
            format: format::desc_format(image.format),
            type_: image.type_,
            source_format: source.0,
            source_type: source.1,
            flip_y: c.gl.flip_height().is_some(),
        }));
        push_all(c, dev, CALL, commands);
        Ok(())
    });
}

/// `glCompressedTexImage2D` and `glCompressedTexSubImage2D` (§3.7.3): the
/// implementation has no compressed formats
/// (`GL_NUM_COMPRESSED_TEXTURE_FORMATS` is 0), so every internal format
/// or format is unsupported: `GL_INVALID_ENUM`.
pub fn compressed_unsupported(g: &mut impl Gpu) {
    texture_call(g, |_, _| Err(GL_INVALID_ENUM));
}

/// `glCompressedTexImage2D`.
///
/// # Safety
/// Never reads `data`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_image_2d(
    g: &mut impl Gpu,
    _target: GLenum,
    _level: GLint,
    _internalformat: GLenum,
    _width: GLsizei,
    _height: GLsizei,
    _border: GLint,
    _image_size: GLsizei,
    _data: *const u8,
) {
    compressed_unsupported(g)
}

/// `glCompressedTexSubImage2D`.
///
/// # Safety
/// Never reads `data`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_sub_image_2d(
    g: &mut impl Gpu,
    _target: GLenum,
    _level: GLint,
    _xoffset: GLint,
    _yoffset: GLint,
    _width: GLsizei,
    _height: GLsizei,
    _format: GLenum,
    _image_size: GLsizei,
    _data: *const u8,
) {
    compressed_unsupported(g)
}

/// The texture target `glTexParameter*`, `glGetTexParameter*` and
/// `glGenerateMipmap` take (§3.7.4, §3.7.11, §6.1.3), and
/// `GL_TEXTURE_EXTERNAL_OES` (GL_OES_EGL_image_external changes to §6.1.3),
/// which `glGenerateMipmap` refuses itself.
fn object_target(target: GLenum) -> Result<GLenum, GLenum> {
    match target {
        GL_TEXTURE_2D | GL_TEXTURE_CUBE_MAP | GL_TEXTURE_EXTERNAL_OES => Ok(target),
        _ => Err(GL_INVALID_ENUM),
    }
}

/// A legal value of `pname` for a texture of `target`: Table 3.10's, and
/// for an external texture only NEAREST or LINEAR minification and
/// CLAMP_TO_EDGE wraps (GL_OES_EGL_image_external §3.7.4).
fn param_valid(target: GLenum, pname: GLenum, value: GLenum) -> bool {
    if target == GL_TEXTURE_EXTERNAL_OES {
        return match pname {
            GL_TEXTURE_MIN_FILTER => matches!(value, GL_NEAREST | GL_LINEAR),
            GL_TEXTURE_WRAP_S | GL_TEXTURE_WRAP_T => value == GL_CLAMP_TO_EDGE,
            _ => tex::param_valid(pname, value),
        };
    }
    tex::param_valid(pname, value)
}

/// `glTexParameter{if}[v]` with the value as an integer, or `None` for a
/// float that is not one (which names no legal value).
fn tex_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum, value: Option<i64>) {
    const CALL: &str = "glTexParameter";
    texture_call(g, |c, dev| {
        let target = object_target(target)?;
        if c.gl.bound_texture(target).param(pname).is_none() {
            return Err(GL_INVALID_ENUM);
        }
        let value = value.and_then(|v| u32::try_from(v).ok()).ok_or(GL_INVALID_ENUM)?;
        if !param_valid(target, pname, value) {
            return Err(GL_INVALID_ENUM);
        }
        let texture = c.gl.bound_texture_mut(target);
        let i = tex::PARAMS.iter().position(|&(p, _)| p == pname).expect("checked above");
        texture.params[i] = value;
        let mut commands = Vec::new();
        texture.sync_params(&mut commands);
        push_all(c, dev, CALL, commands);
        Ok(())
    });
}

/// `glTexParameteri` and `glTexParameteriv`.
pub fn tex_parameter_i(g: &mut impl Gpu, target: GLenum, pname: GLenum, param: GLint) {
    tex_parameter(g, target, pname, Some(i64::from(param)));
}

/// `glTexParameterf` and `glTexParameterfv`: every legal value is an enum,
/// so a float names one only when it is that integer.
pub fn tex_parameter_f(g: &mut impl Gpu, target: GLenum, pname: GLenum, param: GLfloat) {
    // `as` saturates and maps NaN to 0, so only an integral value
    // survives the round trip.
    let integral = (param == (param as i64) as f32).then(|| param as i64);
    tex_parameter(g, target, pname, integral);
}

/// `glGetTexParameter{if}v` (§6.1.3): the bound texture's parameter, or
/// `None` after recording `GL_INVALID_ENUM`.
pub fn get_tex_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<state::Value> {
    with_context(g, |c, _| {
        // GL_OES_EGL_image_external's REQUIRED_TEXTURE_IMAGE_UNITS_OES:
        // an external texture here is one RGBA plane, one unit, as every
        // other target's is.
        let value = object_target(target).ok().and_then(|t| match pname {
            GL_REQUIRED_TEXTURE_IMAGE_UNITS_OES => Some(1),
            _ => c.gl.bound_texture(t).param(pname),
        });
        match value {
            Some(v) => Some(state::Value::Ints { n: 1, v: [v as i32, 0, 0, 0] }),
            None => {
                c.gl.set_error(GL_INVALID_ENUM);
                None
            }
        }
    })
    .flatten()
}

/// `glGenerateMipmap` (§3.7.11).
pub fn generate_mipmap_target(g: &mut impl Gpu, target: GLenum) {
    const CALL: &str = "glGenerateMipmap";
    texture_call(g, |c, dev| {
        let target = object_target(target)?;
        // GL_OES_EGL_image_external §3.7.11 (Issue 1): always refused.
        if target == GL_TEXTURE_EXTERNAL_OES {
            return Err(GL_INVALID_ENUM);
        }
        let texture = c.gl.bound_texture_mut(target);
        if target == GL_TEXTURE_CUBE_MAP && !texture.cube_complete() {
            return Err(GL_INVALID_OPERATION);
        }
        // An EGLImage sibling's levels past 0 would live in the BO's
        // shared texture, changing every other sibling of it; the executor
        // refuses it, and OES_EGL_image leaves mipmaps of a sibling to the
        // implementation (slice 5 Task 7).
        if texture.is_sibling() {
            return Err(GL_INVALID_OPERATION);
        }
        // Level 0's sizes must be powers of two; zero, or no level 0, is
        // not one.
        let base = texture.images[0][0].ok_or(GL_INVALID_OPERATION)?;
        let pot = |v: i32| v > 0 && (v as u32).is_power_of_two();
        if !pot(base.width) || !pot(base.height) {
            return Err(GL_INVALID_OPERATION);
        }
        let q = (base.width.max(base.height) as u32).ilog2() as usize;
        // An image's source that was not complete is orphaned (KHR_gl_image
        // issue 5): it keeps its images in fresh storage, and the image
        // keeps the old one. A complete one is not (issue 4).
        let orphan = if texture.complete_for_filter() { Vec::new() } else { texture.orphan_source(None) };
        for face in 0..texture.faces() {
            let base = texture.images[face][0].expect("cube complete");
            for i in 1..=q {
                let (width, height) = ((base.width >> i).max(1), (base.height >> i).max(1));
                texture.images[face][i] = Some(Level { width, height, ..base });
            }
        }
        let exec = texture.exec.expect("an image with an area has an executor texture");
        push_all(c, dev, CALL, orphan);
        c.push(dev, CALL, Command::GenerateMipmap { texture: exec });
        Ok(())
    });
}

/// `glGenTextures` (§3.7.13): `n` names in use by no texture and returned
/// by no earlier call.
///
/// # Safety
/// `textures` is NULL or writable for `n` names.
pub unsafe fn gen_textures(g: &mut impl Gpu, n: GLsizei, textures: *mut GLuint) {
    texture_call(g, |c, _| {
        if n < 0 {
            return Err(GL_INVALID_VALUE);
        }
        // GLES leaves a NULL array undefined; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if textures.is_null() && n > 0 {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = c.gl.reserve_texture_name();
            // SAFETY: the caller's array holds n names.
            unsafe { textures.add(i).write(name) };
        }
        Ok(())
    });
}

/// `glDeleteTextures` (§3.7.13): unused names and 0 are ignored; a
/// deleted texture bound to any unit is unbound from it.
///
/// # Safety
/// `textures` is NULL or readable for `n` names.
pub unsafe fn delete_textures(g: &mut impl Gpu, n: GLsizei, textures: *const GLuint) {
    const CALL: &str = "glDeleteTextures";
    texture_call(g, |c, dev| {
        if n < 0 {
            return Err(GL_INVALID_VALUE);
        }
        if textures.is_null() && n > 0 {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { textures.add(i).read_unaligned() };
            if let Some(exec) = c.gl.delete_texture(name) {
                c.push(dev, CALL, Command::TextureDestroy { texture: exec });
            }
        }
        Ok(())
    });
}

/// `glIsTexture` (§6.1.4): a name bound at least once and not deleted.
pub fn is_texture(g: &mut impl Gpu, texture: GLuint) -> GLboolean {
    with_context(g, |c, _| c.gl.texture_exists(texture)).map_or(GL_FALSE, |e| if e { GL_TRUE } else { GL_FALSE })
}

/// `glEGLImageTargetTexture2DOES` (`renderbuffer` false) and
/// `glEGLImageTargetRenderbufferStorageOES` (GL_OES_EGL_image, slice 5
/// ruling G9): the bound 2D texture or renderbuffer becomes a sibling of
/// `image`'s kgpu BO, holding a reference of its own to the BO's handle. Its
/// level 0 (or its storage) is the BO's: RGBA/`UNSIGNED_BYTE`, or RGB for
/// an `XRGB8888`/`XBGR8888` BO, at the image's size; a texture is complete
/// per §3.7.10 with its own parameters. Each later command that touches
/// the sibling lists the BO with the access it needs (ruling F19,
/// `gles::listing`).
pub fn egl_image_target<G: Gpu>(g: &mut G, target: GLenum, image: usize, renderbuffer: bool) {
    let call: &'static str =
        if renderbuffer { "glEGLImageTargetRenderbufferStorageOES" } else { "glEGLImageTargetTexture2DOES" };
    let Some((_, r)) = crate::egl::current() else { return };
    super::call(g, |drv, dev| {
        if let Some(gl) = drv.gl_image(image) {
            return gl_image_target(drv, dev, r, target, image, &gl, renderbuffer, call);
        }
        let img = drv.image(image);
        let fd = drv.drm.fd();
        let Some(c) = drv.context_mut(r) else { return };
        if c.is_lost() {
            return c.gl.context_lost();
        }
        // GL_OES_EGL_image_external adds the external target, which
        // makes the bound external texture the sibling.
        let ok = if renderbuffer { target == GL_RENDERBUFFER } else { matches!(target, GL_TEXTURE_2D | GL_TEXTURE_EXTERNAL_OES) };
        if !ok {
            return c.gl.set_error(GL_INVALID_ENUM);
        }
        let (Some(img), Some(fd)) = (img, fd) else { return c.gl.set_error(GL_INVALID_VALUE) };
        let format = if img.rgb_only { tex::RGB } else { tex::RGBA };
        let mut commands = Vec::new();
        let (old, command) = if renderbuffer {
            let name = c.gl.renderbuffer_binding();
            if name == 0 {
                return c.gl.set_error(GL_INVALID_OPERATION);
            }
            let (rb, names) = c.gl.renderbuffer_and_names(name);
            if rb.exec().is_none() && names.full() {
                return c.gl.set_error(GL_OUT_OF_MEMORY);
            }
            let (old, exec) = rb.become_sibling(img.handle, img.width, img.height, img.rgb_only, names, &mut commands);
            (old, Command::RenderbufferFromBo { renderbuffer: exec, buffer: 0 })
        } else {
            let (texture, names) = c.gl.bound_texture_and_names(target);
            if texture.exec.is_none() && names.full() {
                return c.gl.set_error(GL_OUT_OF_MEMORY);
            }
            let exec = texture.ensure_exec(names, &mut commands);
            let level0 = Level { width: img.width, height: img.height, format, type_: tex::UNSIGNED_BYTE };
            let old = texture.become_sibling(img.handle, level0);
            (old, Command::TextureFromBo { texture: exec, buffer: 0 })
        };
        if let Some(old) = old {
            c.gl.release_sibling(old);
        }
        c.gl.siblings_changed = true;
        push_all(c, dev, call, commands);
        let with_buffer = |buffer| match command {
            Command::RenderbufferFromBo { renderbuffer, .. } => Command::RenderbufferFromBo { renderbuffer, buffer },
            Command::TextureFromBo { texture, .. } => Command::TextureFromBo { texture, buffer },
            other => other,
        };
        // READ: making a sibling reads nothing yet; one already attached
        // to a framebuffer is attached again, a write the listing adds.
        c.push_bo(dev, call, with_buffer, (fd, img.handle), crate::kgpu::KGPU_ACCESS_READ);
        drv.drm.retain(img.handle);
        drv.settle_siblings(dev, r);
    });
}

/// Says once per process why a GL-object EGLImage cannot make a sibling
/// WebGL 2 would have to alias (Task 12, Known gaps).
fn refuse_once(seen: &core::sync::atomic::AtomicBool, call: &str, why: &str) {
    if !seen.swap(true, core::sync::atomic::Ordering::Relaxed) {
        crate::diag(format_args!("{call}: {why} (GL_INVALID_OPERATION; slice 5 Task 12 Known gaps)"));
    }
}

static TEXTURE_REFUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static RENDERBUFFER_REFUSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `glEGLImageTargetTexture2DOES` and `glEGLImageTargetRenderbufferStorageOES`
/// of an EGLImage of a GL object (stream version 19): the bound object
/// shares the image's storage in the executor, through `r`'s own image
/// table (imported first if `r` did not hold the image). A texture sibling
/// takes the storage's format and size as its level 0, a renderbuffer
/// sibling the matching renderbuffer format. Nothing is listed: there is
/// no BO.
#[allow(clippy::too_many_arguments)]
fn gl_image_target(
    drv: &mut crate::egl::Driver,
    dev: &mut impl crate::kgpu::Device,
    r: crate::egl::ContextRef,
    target: GLenum,
    image: usize,
    gl: &crate::egl::image::GlImage,
    renderbuffer: bool,
    call: &'static str,
) {
    let Some(c) = drv.context_mut(r) else { return };
    if c.is_lost() {
        return c.gl.context_lost();
    }
    let ok = if renderbuffer { target == GL_RENDERBUFFER } else { matches!(target, GL_TEXTURE_2D | GL_TEXTURE_EXTERNAL_OES) };
    if !ok {
        return c.gl.set_error(GL_INVALID_ENUM);
    }
    let rb_format = kgpu_stream::img::renderbuffer_format(&gl.desc);
    if renderbuffer {
        let name = c.gl.renderbuffer_binding();
        if name == 0 {
            return c.gl.set_error(GL_INVALID_OPERATION);
        }
        if rb_format.is_none() {
            refuse_once(&RENDERBUFFER_REFUSED, call,
                "an image that is not color-renderable (luminance, alpha, or half-float RGB) cannot be a renderbuffer");
            return c.gl.set_error(GL_INVALID_OPERATION);
        }
        let (rb, names) = c.gl.renderbuffer_and_names(name);
        if rb.exec().is_none() && names.full() {
            return c.gl.set_error(GL_OUT_OF_MEMORY);
        }
    } else {
        if !gl.texture_ok {
            refuse_once(&TEXTURE_REFUSED, call,
                "WebGL 2 has no texture views: only a 2D texture's level 0 or a color renderbuffer's image can be \
                 sampled as a texture, not a cube face, another level, or a depth or stencil renderbuffer");
            return c.gl.set_error(GL_INVALID_OPERATION);
        }
        let (texture, names) = c.gl.bound_texture_and_names(target);
        if texture.exec.is_none() && names.full() {
            return c.gl.set_error(GL_OUT_OF_MEMORY);
        }
    }
    let Some(name) = drv.gl_image_in(dev, image, r, call) else { return };
    let Some(c) = drv.context_mut(r) else { return };
    let mut commands = Vec::new();
    let old = if renderbuffer {
        let bound = c.gl.renderbuffer_binding();
        let (rb, names) = c.gl.renderbuffer_and_names(bound);
        let format = rb_format.expect("checked");
        let (old, exec) = rb.become_gl_sibling(format, gl.desc.width, gl.desc.height, image, names, &mut commands);
        commands.push(Command::RenderbufferFromImage { renderbuffer: exec, image: name });
        old
    } else {
        let (texture, names) = c.gl.bound_texture_and_names(target);
        let exec = texture.ensure_exec(names, &mut commands);
        let (format, type_) = kgpu_stream::img::texture_pair(&gl.desc).expect("texture_ok");
        let old = texture.become_gl_sibling(Level { width: gl.desc.width, height: gl.desc.height, format, type_ }, image);
        commands.push(Command::TextureFromImage { texture: exec, image: name });
        old
    };
    if let Some(old) = old {
        c.gl.release_sibling(old);
    }
    push_all(c, dev, call, commands);
    drv.settle_siblings(dev, r);
}
