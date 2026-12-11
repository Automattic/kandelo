//! Texture objects (GLES 2.0.25 §3.7): the per-object model, and the GL
//! calls that specify, update, copy, parameterize, generate, create and
//! delete them.
//!
//! Ownership: each `Texture` holds what GLES makes it hold (§3.7.12): its
//! target, every image's width, height, format and type for each face and
//! level (and in an OpenGL ES 3.0 context its internal format, which may
//! be one of ES 3.0.6 Table 3.2's sized ones), and its parameters, ES
//! 3.0's included (`Es3Params`). An ES 3.0 context's 3D and 2D array
//! textures are modeled too, with images that have no texels yet
//! (`tex_image_3d`). The model is authoritative: every error is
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
//! - An image of a sized internal format, and a sub-image of one, reach
//!   the executor as the call named them (`TexImage`, `TexSubImage`):
//!   WebGL 2 takes the same internal formats, formats and types, and
//!   converts a sub-image's pair to its image's as ES 3.0 does. Unsized
//!   images keep GLES 2.0's records in both APIs.
//! - Copies read the bound framebuffer (`TextureCopy`, `TextureCopySub`,
//!   `TexCopySub`), after the executor is made to target it
//!   (`State::sync_target`). A copied unsized image's type follows the
//!   source, as WebGL 2's effective internal format for one does
//!   (`copy_type`). A copy into the image (or layer) the bound framebuffer
//!   has attached would read itself (§4.4.4: undefined texels), which
//!   WebGL 2 refuses: CopyTexImage2D then re-specifies the image without
//!   contents, and the sub-copies leave it.
//! - A copy into a sized image, or with a sized internal format, obeys ES
//!   3.0.6 §3.8.5 (`sized_copy_pairs`): Table 3.16's components, the
//!   color buffer's class (fixed point, signed or unsigned integers, or
//!   floating point by `GL_EXT_color_buffer_float`) and encoding, and its
//!   effective internal format's component sizes, which must match
//!   exactly. WebGL 2 refuses a copy that breaks them, which would fault
//!   the context, so each error is decided here, and a valid copy is one
//!   WebGL 2 copy: `TextureCopy` names the sized format, and a sub-copy
//!   names pairs of equal sizes (`copy_record_pair`).
//! - A sub-copy carries the image's pair and the color buffer's, so the
//!   executor can make one into an unsized image between component sizes,
//!   which WebGL 2 refuses as a single copy, in steps it accepts. Its
//!   rectangle is clipped to the color buffer first: texels whose source
//!   lies outside are undefined (§4.3.1), and they are left as they were,
//!   which is what WebGL 2's own copy does and what every step of the
//!   executor's does too.
//!
//! The default textures (name 0) are two objects of the context shared by
//! every unit (§3.7.13); named textures live in `State` by GL name.

use super::format;
use super::framebuffer::{Color, ColorClass};
use super::sampler::SamplerParams;
use super::state::ExecNames;
use super::*;
use alloc::vec::Vec;
use kgpu_stream::{
    TexCopySub, TexImage, TexStorage, TexSubImage, TexSubImageFromBuffer, TextureCopy, TextureCopySub, TextureImage,
    TextureSubImage,
    tex, uni,
};

/// Levels 0 through log2(`GL_MAX_TEXTURE_SIZE`).
pub const LEVELS: usize = tex::MAX_LEVEL_2D as usize + 1;
const _: () = assert!(tex::MAX_LEVEL_CUBE <= tex::MAX_LEVEL_2D);

/// One specified image (§3.7.12). A 0x0 image is specified; its texture is
/// incomplete (§3.7.10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub width: i32,
    pub height: i32,
    /// 1 for a 2D or cube map image; a 3D image's depth, or an array
    /// image's layer count (ES 3.0.6 §3.8.3).
    pub depth: i32,
    /// The internal format it was specified with: one of OpenGL ES 3.0's
    /// sized formats (`tex::SIZED`) or compressed formats (`etc::FORMATS`),
    /// or for an unsized image its format.
    pub internalformat: GLenum,
    /// An unsized image's format and type, which together say what it
    /// holds (§3.7.1). A sized image's are those of the call that
    /// specified it, its base format and one of its types (ES 3.0.6 Table
    /// 3.2), and are no part of what it holds: its internal format is. A
    /// compressed image's are its internal format and 0: no pixel pair
    /// names its texels (`Level::compressed`).
    pub format: GLenum,
    pub type_: GLenum,
}

impl Level {
    /// An unsized image of `format` and `type_`.
    pub fn of_pair(width: i32, height: i32, format: GLenum, type_: GLenum) -> Self {
        Self { width, height, depth: 1, internalformat: format, format, type_ }
    }

    /// A compressed image of `internalformat` (ES 3.0.6 §3.8.6).
    pub fn compressed_of(width: i32, height: i32, depth: i32, internalformat: GLenum) -> Self {
        Self { width, height, depth, internalformat, format: internalformat, type_: 0 }
    }

    /// Its sized internal format, if it was specified with one.
    pub fn sized(&self) -> Option<&'static tex::Sized> {
        tex::sized(self.internalformat).filter(|_| self.internalformat != self.format)
    }

    /// Its compressed format, if it was specified with one (`etc`). The
    /// executor holds such an image decoded, as the format's
    /// `etc::Format::decoded`, which no call of the program names.
    pub fn compressed(&self) -> Option<&'static super::etc::Format> {
        super::etc::lookup(self.internalformat)
    }

    /// What texture completeness compares between images (ES 3.0.6
    /// §3.8.13: the same effective internal format): a sized image's
    /// internal format; an unsized one's effective internal format from
    /// Table 3.12, where the table names a constant; and the pair itself
    /// for the unsized pairs it does not (luminance and alpha, and the
    /// extensions' formats). GLES 2.0's rule, the same format and type,
    /// gives the same answers for unsized images. A compressed image's is
    /// its compressed format.
    pub fn identity(&self) -> (GLenum, GLenum) {
        if self.sized().is_some() || self.compressed().is_some() {
            return (self.internalformat, 0);
        }
        match tex::effective_internal_format(self.format, self.type_) {
            Some(sized) => (sized, 0),
            None => (self.format, self.type_),
        }
    }

    /// The GLES 2.0 pair the executor holds this image as, for the paths
    /// that name an image by its pair (framebuffer reads and copies,
    /// EGLImage descriptions, kept copies): an unsized image's own pair, or
    /// the pair of a sized format WebGL 2 stores alike (`es2_storage`).
    /// `None` for every other sized image, and for a compressed one.
    pub fn es2_pair(&self) -> Option<(GLenum, GLenum)> {
        if self.compressed().is_some() {
            return None;
        }
        match self.sized() {
            Some(s) => es2_storage(s.internalformat),
            None => Some((self.format, self.type_)),
        }
    }

}

/// The GLES 2.0 pair of the executor's that holds an image of sized
/// format `internalformat` exactly as WebGL 2 holds that format: the five
/// unsized pairs of ES 3.0.6 Table 3.12, and the red, red-green and
/// half-float pairs the executor stores sized (`tex::internal_format`).
fn es2_storage(internalformat: GLenum) -> Option<(GLenum, GLenum)> {
    Some(match internalformat {
        tex::RGBA8 => (GL_RGBA, GL_UNSIGNED_BYTE),
        tex::RGB8 => (GL_RGB, GL_UNSIGNED_BYTE),
        tex::RGBA4 => (GL_RGBA, GL_UNSIGNED_SHORT_4_4_4_4),
        tex::RGB5_A1 => (GL_RGBA, GL_UNSIGNED_SHORT_5_5_5_1),
        tex::RGB565 => (GL_RGB, GL_UNSIGNED_SHORT_5_6_5),
        tex::R8 => (GL_RED_EXT, GL_UNSIGNED_BYTE),
        tex::RG8 => (GL_RG_EXT, GL_UNSIGNED_BYTE),
        tex::R16F => (GL_RED_EXT, GL_HALF_FLOAT_OES),
        tex::RG16F => (GL_RG_EXT, GL_HALF_FLOAT_OES),
        tex::RGBA16F => (GL_RGBA, GL_HALF_FLOAT_OES),
        _ => return None,
    })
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
    /// The OpenGL ES 3.0 parameters the executor texture has; never its
    /// swizzle, which the emitted shaders apply instead (`Es3Params`).
    sent_es3: Es3Params,
    /// Its OpenGL ES 3.0 parameters (`Es3Params`).
    es3: Es3Params,
    /// Its level count once `glTexStorage2D` or `glTexStorage3D` made it
    /// immutable (ES 3.0.6 §3.8.4): `GL_TEXTURE_IMMUTABLE_LEVELS`, and
    /// `GL_TEXTURE_IMMUTABLE_FORMAT` is true.
    immutable_levels: Option<i32>,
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
    /// Writes of `GL_FLOAT_32_UNSIGNED_INT_24_8_REV` texels into faces of
    /// a cube map level whose six faces are not alike, in call order
    /// (`Held`). The executor draws such texels into their image, which it
    /// can attach only while the level's faces are alike
    /// (`Texture::takes_drawn_texels`), so they wait here until a
    /// specification makes them alike (`replay_held`). Until then no face
    /// of the level is observable: the cube map samples as incomplete,
    /// and no face of it can be attached for reading or copying (ES 3.0.6
    /// §3.8.13, §4.4.4.1). Re-specifying an image drops the writes held
    /// for it, `glGenerateMipmap` those of the levels it replaces, and
    /// `glTexStorage2D` all of them.
    held: Vec<Held>,
}

/// A write of `GL_FLOAT_32_UNSIGNED_INT_24_8_REV` texels held for face
/// `face` of a cube map level that cannot take them yet
/// (`Texture::held`): the region of the face's image it writes, and its
/// texels in tight rows, owned, so neither the caller's memory nor a
/// pixel unpack buffer is read again. Replaying the writes in order is
/// exact, whatever the image held before the first of them.
#[derive(Clone, Debug)]
struct Held {
    face: usize,
    region: Region,
    texels: Vec<u8>,
}

impl Held {
    fn level(&self) -> usize {
        self.region.level as usize
    }
}

const _: () = assert!(LEVELS <= 16, "a source mark holds one bit per level");

const INITIAL_PARAMS: [GLenum; 4] = [tex::PARAMS[0].1, tex::PARAMS[1].1, tex::PARAMS[2].1, tex::PARAMS[3].1];

/// An external texture's initial parameters (GL_OES_EGL_image_external
/// §3.7.12): LINEAR filters and CLAMP_TO_EDGE wraps.
const EXTERNAL_PARAMS: [GLenum; 4] = [GL_LINEAR, GL_LINEAR, GL_CLAMP_TO_EDGE, GL_CLAMP_TO_EDGE];

/// A texture's OpenGL ES 3.0 parameters (ES 3.0.6 §3.8.7, Table 3.16),
/// which an ES 2.0 context cannot set. They are model state, answered by
/// `glGetTexParameter*`, and each but the swizzle reaches the executor as
/// `TextureParam` when it differs from what the executor texture has
/// (`Texture::sync_params`): WebGL 2 has the same parameters, with the
/// same initial values and meaning. WebGL 2 has no swizzle at all: the
/// emitted shaders apply it to every lookup, from codes the driver sends
/// at each draw (`Texture::swizzle_code`, `State::swizzle_words`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Es3Params {
    /// `GL_TEXTURE_SWIZZLE_R`, `_G`, `_B` and `_A`.
    pub swizzle: [GLenum; 4],
    pub min_lod: f32,
    pub max_lod: f32,
    pub base_level: i32,
    pub max_level: i32,
    pub compare_mode: GLenum,
    pub compare_func: GLenum,
    pub wrap_r: GLenum,
}

/// Table 6.10's initial values.
pub const ES3_INITIAL: Es3Params = Es3Params {
    swizzle: [es3::GL_RED, es3::GL_GREEN, es3::GL_BLUE, GL_ALPHA],
    min_lod: -1000.0,
    max_lod: 1000.0,
    base_level: 0,
    max_level: 1000,
    compare_mode: GL_NONE,
    compare_func: GL_LEQUAL,
    wrap_r: GL_REPEAT,
};

/// ES 3.0's texture targets beside GLES 2.0's: 3D and 2D array textures,
/// which have one image per level (ES 3.0.6 §3.8.3).
pub fn is_volume_target(target: GLenum) -> bool {
    matches!(target, es3::GL_TEXTURE_3D | es3::GL_TEXTURE_2D_ARRAY)
}

/// `GL_MAX_3D_TEXTURE_SIZE` and `GL_MAX_ARRAY_TEXTURE_LAYERS`: ES 3.0's
/// minimums (ES 3.0.6 Table 6.30), which bound `glTexImage3D`'s sizes, are
/// what `glGetIntegerv` answers, and are the executor's limits too
/// (`kgpu_stream::limits`). WebGL 2 guarantees at least as much, so no
/// renderer limit needs checking for them.
pub const MAX_3D_TEXTURE_SIZE: i32 = kgpu_stream::limits::MAX_3D_TEXTURE_SIZE;
pub const MAX_ARRAY_TEXTURE_LAYERS: i32 = kgpu_stream::limits::MAX_ARRAY_TEXTURE_LAYERS;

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
            target, images: [[None; LEVELS]; 6], params, exec: None, sent: INITIAL_PARAMS, sent_es3: ES3_INITIAL,
            es3: ES3_INITIAL, immutable_levels: None, sibling: None, gl_sibling: None, sources: [0; 6],
            source_images: Vec::new(), held: Vec::new(),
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

    /// Complete for its own filter (§3.7.10; ES 3.0.6 §3.8.13 from its
    /// base level), as KHR_gl_image's `glGenerateMipmap` orphaning rule
    /// reads "complete".
    fn complete_for_filter(&self) -> bool {
        match (self.target == GL_TEXTURE_CUBE_MAP, self.needs_mipmaps()) {
            (true, true) => self.mipmap_cube_complete(),
            (true, false) => self.cube_complete(),
            (false, true) => self.mipmap_complete(0),
            (false, false) => self.base_image(0).as_ref().is_some_and(has_texels),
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
                // A source never holds an image without a pair
                // (`keeps_every_image`).
                let (format, type_) = l.es2_pair().expect("an image source's images have GLES 2.0 pairs");
                out.push(Command::TextureKeep(kgpu_stream::TextureKeep {
                    texture: exec,
                    face: self.face_target(face),
                    level: level as i32,
                    desc: kgpu_stream::ImageDesc {
                        width: l.width,
                        height: l.height,
                        format: format::desc_format(format),
                        type_,
                    },
                }));
            }
        }
        out
    }

    /// If this texture is an image's source: the command that gives it
    /// fresh storage with none of its images kept, as a re-specification
    /// of every image does (`tex_storage`). It is no longer any image's
    /// source.
    fn give_up_source(&mut self) -> Vec<Command> {
        let marked = core::mem::take(&mut self.sources) != [0; 6];
        self.source_images.clear();
        match (marked, self.exec) {
            (true, Some(exec)) => alloc::vec![Command::TextureOrphan { texture: exec }],
            _ => Vec::new(),
        }
    }

    /// Re-specifying image (`face`, `level`) orphans the source of an image
    /// of exactly that image (KHR_gl_image issue 2), and ends a GL-object
    /// sibling relation (the executor gives it fresh storage itself).
    /// The image's held texel writes are dropped (`Texture::held`).
    fn respecify(&mut self, face: usize, level: usize) -> Vec<Command> {
        self.gl_sibling = None;
        self.held.retain(|h| (h.face, h.level()) != (face, level));
        if self.is_source(face, level) { self.orphan_source(Some((face, level))) } else { Vec::new() }
    }

    /// Whether the executor can keep a copy of each of its images when it
    /// is orphaned (`orphan_source`): each has a GLES 2.0 pair. An EGLImage
    /// is made only of such a texture, and it gets no other image while it
    /// is one's source.
    pub fn keeps_every_image(&self) -> bool {
        self.images.iter().flatten().flatten().all(|l| l.es2_pair().is_some())
    }

    /// Whether it is the source of an EGLImage of any of its images.
    pub(crate) fn is_any_source(&self) -> bool {
        self.sources != [0; 6]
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

    /// Whether the executor can draw `GL_FLOAT_32_UNSIGNED_INT_24_8_REV`
    /// texels into an image of `level` (`tex::webgl_takes_data`): it
    /// attaches the image to a framebuffer, with its texture's level range
    /// narrowed to that level for the draw. A face of a cube map is
    /// attachable only while the cube map is cube complete there (ES 3.0.6
    /// §4.4.4.1, which WebGL 2 implementations enforce): every face of
    /// the level specified, of one size and internal format. Every other
    /// image is attachable.
    fn takes_drawn_texels(&self, level: usize) -> bool {
        if self.target != GL_TEXTURE_CUBE_MAP {
            return true;
        }
        let Some(first) = self.images[0][level] else { return false };
        let key = |l: Level| (l.width, l.height, l.internalformat);
        let alike = |l: Level| key(l) == key(first);
        (1..6).all(|f| self.images[f][level].is_some_and(alike))
    }

    /// Image `level` of face `face` (0 for 2D, 0..6 for a cube map).
    pub fn level(&self, face: usize, level: usize) -> Option<Level> {
        self.images[face][level]
    }

    /// Image `level` of face `face`, `None` past the last level there can
    /// be (a base or maximum level may name any level, ES 3.0.6 §3.8.7).
    fn image(&self, face: usize, level: usize) -> Option<Level> {
        self.images[face].get(level).copied().flatten()
    }

    /// Whether `glTexStorage2D` or `glTexStorage3D` made it immutable.
    pub fn immutable(&self) -> bool {
        self.immutable_levels.is_some()
    }

    /// The levels sampling, completeness and mipmap generation use (ES
    /// 3.0.6 §3.8.10.4): level_base and level_max, the base and maximum
    /// level parameters, which for an immutable texture are clamped to its
    /// levels: level_base to 0..levels - 1, level_max to level_base..levels
    /// - 1. A mutable texture's level_base may exceed its level_max.
    pub fn level_range(&self) -> (usize, usize) {
        let (base, max) = (self.es3.base_level as usize, self.es3.max_level as usize);
        match self.immutable_levels {
            Some(levels) => {
                let last = levels as usize - 1;
                let base = base.min(last);
                (base, max.clamp(base, last))
            }
            None => (base, max),
        }
    }

    /// The level_base image of face `face` (`level_range`).
    fn base_image(&self, face: usize) -> Option<Level> {
        self.image(face, self.level_range().0)
    }

    /// q of ES 3.0.6 §3.8.10.4 for face `face`: the last level the mipmap
    /// chain from the level_base image `base` reaches, level_base plus
    /// log2 of its largest size (of all three for a 3D texture, whose
    /// depth halves too), and at most level_max.
    fn last_level(&self, base: &Level) -> usize {
        let (base_level, max_level) = self.level_range();
        let is_3d = self.target == es3::GL_TEXTURE_3D;
        let largest = if is_3d { base.width.max(base.height).max(base.depth) } else { base.width.max(base.height) };
        (base_level + (largest.max(1) as u32).ilog2() as usize).min(max_level)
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

    /// Its OpenGL ES 3.0 parameters.
    pub fn es3(&self) -> &Es3Params {
        &self.es3
    }

    /// Its swizzle as the emitted shaders' code (`kandelo_glsl::swizzle_code`),
    /// which the driver's swizzle uniforms carry (`State::swizzle_words`).
    pub fn swizzle_code(&self) -> u32 {
        kandelo_glsl::swizzle_code(self.es3.swizzle.map(|s| match s {
            es3::GL_RED => 0,
            es3::GL_GREEN => 1,
            es3::GL_BLUE => 2,
            GL_ALPHA => 3,
            GL_ZERO => 4,
            // `set_es3_param` takes no other value.
            _ => 5,
        }))
    }

    /// Whether its base or maximum level differs from the initial 0 and
    /// 1000.
    pub fn has_level_range(&self) -> bool {
        (self.es3.base_level, self.es3.max_level) != (ES3_INITIAL.base_level, ES3_INITIAL.max_level)
    }

    /// Face `face` is mipmap complete (ES 3.0.6 §3.8.13): level_base is at
    /// most level_max, its image has texels, and each mipmap array from
    /// level_base + 1 through q (`last_level`) is specified with
    /// level_base's effective internal format and the sizes §3.8.10.4
    /// requires: each half the one before, at least 1. A 3D texture's
    /// depth halves with its width and height; a 2D array's layer count is
    /// the same at every level. Arrays outside level_base..q do not count.
    pub(crate) fn mipmap_complete(&self, face: usize) -> bool {
        let (base_level, max_level) = self.level_range();
        let Some(base) = self.image(face, base_level) else { return false };
        if !has_texels(&base) || base_level > max_level {
            return false;
        }
        let is_3d = self.target == es3::GL_TEXTURE_3D;
        (base_level + 1..=self.last_level(&base)).all(|level| {
            let i = level - base_level;
            let depth = if is_3d { (base.depth >> i).max(1) } else { base.depth };
            let want = ((base.width >> i).max(1), (base.height >> i).max(1), depth);
            self.image(face, level)
                .is_some_and(|l| (l.width, l.height, l.depth) == want && l.identity() == base.identity())
        })
    }

    /// The cube map's six level_base arrays are specified with identical,
    /// positive, square sizes and the same format and type (§3.7.10), or
    /// effective internal format (ES 3.0.6 §3.8.13).
    pub fn cube_complete(&self) -> bool {
        let Some(base) = self.base_image(0) else { return false };
        base.width > 0
            && base.width == base.height
            && (0..6).all(|face| {
                self.base_image(face).is_some_and(|l| {
                    (l.width, l.height) == (base.width, base.height) && l.identity() == base.identity()
                })
            })
    }

    /// Cube complete, and each face mipmap complete (§3.7.10).
    pub fn mipmap_cube_complete(&self) -> bool {
        self.cube_complete() && (0..6).all(|f| self.mipmap_complete(f))
    }

    /// The sampler state it holds itself (ES 3.0.6 Table 6.10's part of
    /// Table 6.11): what a unit with no sampler object bound samples it
    /// with (§3.8.2).
    pub fn own_sampling(&self) -> SamplerParams {
        SamplerParams {
            min_filter: self.params[0],
            mag_filter: self.params[1],
            wrap_s: self.params[2],
            wrap_t: self.params[3],
            wrap_r: self.es3.wrap_r,
            min_lod: self.es3.min_lod,
            max_lod: self.es3.max_lod,
            compare_mode: self.es3.compare_mode,
            compare_func: self.es3.compare_func,
        }
    }

    /// Complete for sampling with its own sampler state (`complete_for`).
    pub fn sampling_complete(&self) -> bool {
        self.complete_for(&self.own_sampling())
    }

    /// A sampler of this texture with sampler state `s` (its own, or the
    /// unit's sampler object's) returns its texels rather than (0, 0, 0,
    /// 1) (§3.8.2): it is complete for `s`'s filters, from its level_base
    /// image (ES 3.0.6 §3.8.13, which judges completeness with the bound
    /// sampler object's state where there is one). `GL_OES_texture_npot`
    /// lifts §3.8.2's further rule for a non-power-of-two texture (clamp to
    /// the edge, no mipmaps), so its wraps and filters are any of the
    /// power-of-two ones. Not queryable; draws use it.
    pub fn complete_for(&self, s: &SamplerParams) -> bool {
        let complete = if self.target == GL_TEXTURE_CUBE_MAP {
            if s.mipmapping() { self.mipmap_cube_complete() } else { self.cube_complete() }
        } else if s.mipmapping() {
            self.mipmap_complete(0)
        } else {
            self.base_image(0).as_ref().is_some_and(has_texels)
        };
        complete && self.filters_its_format(s)
    }

    /// ES 3.0.6 §3.8.13: an image of a sized format that is not
    /// texture-filterable (Table 3.13: the integer and 32-bit float
    /// formats), or of a depth format while `s` does not compare, samples
    /// only with `GL_NEAREST` magnification and `GL_NEAREST` or
    /// `GL_NEAREST_MIPMAP_NEAREST` minification. A depth texture that
    /// compares filters the comparisons' results. Every unsized image
    /// filters.
    fn filters_its_format(&self, s: &SamplerParams) -> bool {
        let Some(sized) = self.base_image(0).and_then(|l| l.sized()) else { return true };
        let compares = sized.depth_bits > 0 && s.compare_mode != GL_NONE;
        sized.filterable
            || compares
            || (s.mag_filter == GL_NEAREST && matches!(s.min_filter, GL_NEAREST | GL_NEAREST_MIPMAP_NEAREST))
    }

    /// What its texels are to a sampler with sampler state `s` (ES 3.0.6
    /// §2.12.9.4, §3.8.16): a signed or unsigned integer format's integers,
    /// a depth format's comparison results while `s` compares (the unit's
    /// sampler object decides that where one is bound), and floats
    /// otherwise (the normalized and float formats, and a depth format
    /// that does not compare), as its level_base image holds them. A
    /// sampler of the same kind reads them; the specification leaves any
    /// other sampler's results undefined.
    pub fn sample_kind(&self, s: &SamplerParams) -> uni::SampleKind {
        let Some(sized) = self.base_image(0).and_then(|l| l.sized()) else { return uni::SampleKind::Float };
        match sized.kind {
            tex::Kind::Int => uni::SampleKind::Int,
            tex::Kind::Uint => uni::SampleKind::Uint,
            tex::Kind::Depth | tex::Kind::DepthStencil if s.compare_mode != GL_NONE => uni::SampleKind::Shadow,
            _ => uni::SampleKind::Float,
        }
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
        self.sent_es3 = ES3_INITIAL;
        out.push(Command::TextureCreate { texture: exec, target: exec_target(self.target) });
        self.sync_params(out);
        exec
    }

    /// The `TextureParam` records that bring the executor texture to the
    /// model's parameters, if it has one. A level of detail goes as its
    /// float's bits (`tex::param_is_float`), and is compared by them, so a
    /// NaN is sent once.
    fn sync_params(&mut self, out: &mut Vec<Command>) {
        let Some(exec) = self.exec else { return };
        for (i, &(pname, _)) in tex::PARAMS.iter().enumerate() {
            if self.sent[i] != self.params[i] {
                out.push(Command::TextureParam { texture: exec, pname, value: self.params[i] });
                self.sent[i] = self.params[i];
            }
        }
        let (now, sent) = (&self.es3, &mut self.sent_es3);
        let words = |p: &Es3Params| {
            [
                (tex::TEXTURE_WRAP_R, p.wrap_r),
                (tex::TEXTURE_BASE_LEVEL, p.base_level as u32),
                (tex::TEXTURE_MAX_LEVEL, p.max_level as u32),
                (tex::TEXTURE_MIN_LOD, p.min_lod.to_bits()),
                (tex::TEXTURE_MAX_LOD, p.max_lod.to_bits()),
                (tex::TEXTURE_COMPARE_MODE, p.compare_mode),
                (tex::TEXTURE_COMPARE_FUNC, p.compare_func),
            ]
        };
        for ((pname, value), (_, had)) in words(now).into_iter().zip(words(sent)) {
            if value != had {
                out.push(Command::TextureParam { texture: exec, pname, value });
            }
        }
        *sent = Es3Params { swizzle: sent.swizzle, ..*now };
    }
}

/// An image with texels: every size positive (a 2D image's depth is 1).
fn has_texels(l: &Level) -> bool {
    l.width > 0 && l.height > 0 && l.depth > 0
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
/// level's maximum. `GL_OES_texture_npot` removes §3.7.1's rule that an
/// image above level 0 be a power of two (Rust GPU slice 7 Task 7).
fn check_image_size(target: GLenum, level: GLint, width: GLsizei, height: GLsizei) -> Result<(), GLenum> {
    let max = max_size(target, level)?;
    if !(0..=max).contains(&width) || !(0..=max).contains(&height) {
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

/// The read framebuffer's read buffer a copy reads, once it is complete:
/// `GL_INVALID_FRAMEBUFFER_OPERATION` if it is not (§4.4.5), and
/// `GL_INVALID_OPERATION` if it is multisampled or has no color buffer
/// (WebGL 2 refuses the copy; ES 3.0 says so outright).
fn copy_source(c: &mut Context) -> Result<Color, GLenum> {
    if !c.gl.read_framebuffer_complete() {
        return Err(GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    // ES 3.0.6 §3.8.5: a multisampled read framebuffer.
    if c.gl.read_multisampled() {
        return Err(GL_INVALID_OPERATION);
    }
    // ES 3.0.6 §3.8.5: a read buffer that selects no image.
    if !c.gl.read_buffer_has_image() {
        return Err(GL_INVALID_OPERATION);
    }
    c.gl.read_color().ok_or(GL_INVALID_OPERATION)
}

/// The color pair a copy from `source` into an unsized image reads (the
/// executor's copy steps convert between such pairs).
fn unsized_copy_source(c: &mut Context, call: &'static str, source: Color) -> Result<(GLenum, GLenum), GLenum> {
    // ES 3.0.6 §3.8.5: an sRGB color buffer copies only into an sRGB
    // format, which no unsized one is.
    if source.srgb {
        return Err(GL_INVALID_OPERATION);
    }
    // Copies to or from half floats are a Known gap: EXT_color_buffer_half_float
    // Issue 9 resolves that they are supported (superseding
    // OES_texture_half_float issue 3), but the executor's copy steps are
    // fixed point. Refused rather than half done: a floating-point color
    // buffer is no copy source into an unsized image here. ES 3.0.6
    // §3.8.5 refuses an integer source for every unsized destination,
    // which needs fixed-point data.
    if matches!(source.class, ColorClass::Float | ColorClass::Int | ColorClass::Uint) {
        return Err(GL_INVALID_OPERATION);
    }
    // An RGB10_A2 source has no GLES 2.0 pair for the executor's copy
    // steps, and ES 3.0.6 §3.8.5 gives its copy into an unsized image an
    // effective format of other sizes (RGB5_A1 for RGBA, RGB8 for RGB).
    if !source.es2 {
        return Err(c.gl.not_implemented(call, "a copy from an RGB10_A2 color buffer into an unsized image"));
    }
    Ok((source.format, source.type_))
}

/// The base internal format a color buffer of `bits` holds: alpha needs
/// red, green and blue in every color-renderable format.
fn copy_source_base(bits: [i32; 4]) -> GLenum {
    match bits {
        [_, _, _, a] if a > 0 => GL_RGBA,
        [_, _, b, _] if b > 0 => GL_RGB,
        [_, g, _, _] if g > 0 => GL_RG_EXT,
        _ => GL_RED_EXT,
    }
}

/// The pair a copy record names for an image of sized format `s`, or for
/// a color buffer of `class` holding `pair` (`kgpu_stream::TextureCopySub`):
/// a GLES 2.0 pair of the same component sizes where one exists, so the
/// executor's size comparison holds, and otherwise ES 3.0.6 Table 3.15's
/// pair for the class (`tex::ES3_COPY_PAIRS`).
fn copy_record_pair(class: ColorClass, bits: [i32; 4], pair: Option<(GLenum, GLenum)>) -> (GLenum, GLenum) {
    match class {
        ColorClass::Int => (es3::GL_RGBA_INTEGER, GL_INT),
        ColorClass::Uint => (es3::GL_RGBA_INTEGER, GL_UNSIGNED_INT),
        ColorClass::Float => (GL_RGBA, GL_FLOAT),
        ColorClass::Fixed if bits == [10, 10, 10, 2] => (GL_RGBA, es3::GL_UNSIGNED_INT_2_10_10_10_REV),
        ColorClass::Fixed => pair.unwrap_or((copy_source_base(bits), GL_UNSIGNED_BYTE)),
    }
}

/// ES 3.0.6 §3.8.5's rules for a copy from `source` into an image of sized
/// internal format `s`, which WebGL 2 applies too and refuses a copy that
/// breaks (a fault of the context): every error is decided here. Returns
/// the destination's and the source's record pairs (`copy_record_pair`).
fn sized_copy_pairs(source: &Color, s: &tex::Sized) -> Result<((GLenum, GLenum), (GLenum, GLenum)), GLenum> {
    // Table 3.16: no copy gives a depth or depth-stencil image; and an
    // RGB9_E5 image is refused outright.
    if !matches!(s.base, tex::RED | tex::RG | tex::RGB | tex::RGBA) || s.internalformat == tex::RGB9_E5 {
        return Err(GL_INVALID_OPERATION);
    }
    // Table 3.16: components may be dropped, never added.
    copy_allowed(copy_source_base(source.bits), s.base)?;
    // Table 3.15: the copy reads the class the destination needs, and the
    // color buffer must hold it: fixed point, signed or unsigned integers,
    // or (`GL_EXT_color_buffer_float`, which gives a floating-point color
    // buffer an effective format) floating point. A signed normalized
    // destination needs data no color buffer holds: no such format is
    // color-renderable (Table 3.13), and WebGL 2 refuses the copy.
    let class = match s.kind {
        tex::Kind::Unorm => ColorClass::Fixed,
        tex::Kind::Int => ColorClass::Int,
        tex::Kind::Uint => ColorClass::Uint,
        tex::Kind::Float => ColorClass::Float,
        _ => return Err(GL_INVALID_OPERATION),
    };
    if source.class != class {
        return Err(GL_INVALID_OPERATION);
    }
    // The color buffer's encoding and the format's must agree: linear into
    // linear, sRGB into sRGB.
    if source.srgb != s.srgb {
        return Err(GL_INVALID_OPERATION);
    }
    // "If the component sizes of internalformat do not exactly match the
    // corresponding component sizes of the source buffer's effective
    // internal format ... an INVALID_OPERATION error is generated": a
    // color buffer's sizes are its effective internal format's (a sized
    // image's own, an unsized texture's Table 3.12 format, the RGBA8
    // surfaces').
    let bits = s.bits.map(i32::from);
    if bits.iter().zip(&source.bits).any(|(&d, &from)| d != 0 && d != from) {
        return Err(GL_INVALID_OPERATION);
    }
    let dest = copy_record_pair(class, bits, es2_storage(s.internalformat));
    let from = copy_record_pair(source.class, source.bits, Some((source.format, source.type_)));
    Ok((dest, from))
}

/// The destination's and the source's record pairs of a sub-copy into
/// `image` (ES 3.0.6 §3.8.5: the image's internal format is checked as
/// CopyTexImage2D checks its argument), once the read framebuffer is a
/// copy source.
fn copy_sub_pairs(c: &mut Context, call: &'static str, image: &Level)
    -> Result<((GLenum, GLenum), (GLenum, GLenum)), GLenum> {
    // A half-float unsized image is no copy destination (the Known gap of
    // `unsized_copy_source`).
    if image.sized().is_none() && image.type_ == GL_HALF_FLOAT_OES {
        return Err(GL_INVALID_OPERATION);
    }
    let source = copy_source(c)?;
    match image.sized() {
        Some(s) => sized_copy_pairs(&source, s),
        None => {
            let pair = unsized_copy_source(c, call, source)?;
            copy_allowed(pair.0, image.format)?;
            Ok(((format::desc_format(image.format), image.type_), pair))
        }
    }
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

/// The error for an unsized `internalformat` that is not a texture
/// format. In an ES 3.0 context Table 3.5's other formats (depth,
/// depth-stencil and the integer ones) are formats Table 3.3 has no
/// unsized row for, so naming one is an invalid combination of
/// internalformat, format and type (ES 3.0.6 §3.8.3,
/// `GL_INVALID_OPERATION`), not an unknown internal format. An ES 2.0
/// context knows none of them and answers `GL_INVALID_VALUE`.
fn unsized_internalformat_error(c: &mut Context, internalformat: GLenum) -> GLenum {
    if c.gl.api() == state::Api::Es3 && tex::ES3_FORMATS.contains(&internalformat) {
        return GL_INVALID_OPERATION;
    }
    c.gl.unmodeled_value(internalformat, GL_INVALID_VALUE)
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
    upload_call(g, CALL, |c, dev, read_back| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        let es3 = c.gl.api() == state::Api::Es3;
        // ES 3.0.6 Tables 3.4 and 3.5 add their types and formats; GLES
        // 2.0's and its extensions' stay valid in both.
        if !(format::is_texture_format(format) || es3 && tex::ES3_FORMATS.contains(&format))
            || !(tex::TYPES.contains(&type_) || es3 && tex::ES3_TYPES.contains(&type_))
        {
            return Err(GL_INVALID_ENUM);
        }
        // GL_EXT_texture_format_BGRA8888 (revision 1.4): GL_BGRA8_EXT is
        // a sized internal format of the base format GL_BGRA_EXT.
        let internalformat = match internalformat as GLenum {
            GL_BGRA8_EXT => GL_BGRA_EXT,
            f => f,
        };
        let sized = es3 && tex::sized(internalformat).is_some();
        if !sized && !format::is_texture_format(internalformat) {
            return Err(unsized_internalformat_error(c, internalformat));
        }
        check_image_size(object, level, width, height)?;
        // ES 3.0.6 §3.8.4: an immutable texture's images are never
        // specified again.
        if c.gl.bound_texture(object).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        if border != 0 || (object == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        if sized {
            let image = SizedImage { target, level, internalformat, width, height, format, type_ };
            // SAFETY: as this function's.
            return unsafe { sized_tex_image(c, dev, image, pixels, read_back) };
        }
        // An unsized image takes only Table 3.3's pairs and the extensions'
        // (ES 3.0.6 §3.8.3), none of them in ES 3.0's new formats or types.
        if !format::is_texture_format(format) || !tex::TYPES.contains(&type_) {
            return Err(GL_INVALID_OPERATION);
        }
        let bpp = format::pixel_size(format, type_)?;
        if internalformat != format {
            return Err(GL_INVALID_OPERATION);
        }
        let region = Region { target, level, at: [0; 3], size: [width, height, 1] };
        // An unsized image is never sRGB, so its source is never a copy.
        let from_buffer = match upload_source(c, pixels, region, (format, type_, bpp), false, false)? {
            Source::Buffer(r) => Some(r),
            _ => None,
        };
        let area = width as usize * height as usize;
        // The executor uploads a buffer's bytes as they are, and the driver
        // converts only bytes it stages: a BGRA image, and a half-float one
        // WebGL 2 holds as RGBA, would need a conversion between buffers.
        if from_buffer.is_some()
            && area != 0
            && (format::exec_format(format, type_) != format || tex::es3_pair_bytes(format, type_).is_none())
        {
            return Err(c.gl.not_implemented(CALL, UNPACK_CONVERSION));
        }
        let (texture, names) = c.gl.bound_texture_and_names(object);
        if texture.exec.is_none() && area != 0 && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        let staging = if from_buffer.is_some() || pixels.is_null() || area == 0 {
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
        texture.images[face][level as usize] = Some(Level::of_pair(width, height, format, type_));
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
        if let Some(r) = from_buffer.filter(|_| area != 0) {
            c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }));
        }
        Ok(())
    });
}

/// Why an upload from a pixel unpack buffer ends the process: the image
/// is one the executor holds in another pair (`format::exec_format`), or
/// the call's pair differs from it, and the bytes would have to be
/// converted between buffers, which no record does.
const UNPACK_CONVERSION: &str = concat!(
    "an upload from a pixel unpack buffer that needs converting ",
    "(BGRA, OES half floats, or another type than the image's)"
);

/// A `glTexImage2D` call's image of a sized internal format.
struct SizedImage {
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
}

/// `glTexImage2D` of one of OpenGL ES 3.0's sized internal formats (ES
/// 3.0.6 §3.8.3), once the target, enums, size and border have passed:
/// the image is what WebGL 2 makes of the same call, so the executor gets
/// the call's own internal format, format and type (`TexImage`), and the
/// tight rows of its pixels.
///
/// # Safety
/// As `tex_image_2d`.
unsafe fn sized_tex_image(
    c: &mut Context,
    dev: &mut impl Device,
    image: SizedImage,
    pixels: *const u8,
    read_back: &mut Option<GLuint>,
) -> Result<(), GLenum> {
    const CALL: &str = "glTexImage2D";
    let SizedImage { target, level, internalformat, width, height, format, type_ } = image;
    let (object, face) = image_target(target).expect("checked by the caller");
    // Table 3.2: the format and type must be one of the internal format's
    // rows.
    let bpp = tex::es3_pixel_bytes(internalformat, format, type_).ok_or(GL_INVALID_OPERATION)? as usize;
    let region = Region { target, level, at: [0; 3], size: [width, height, 1] };
    let source = upload_source(c, pixels, region, (format, type_, bpp), false, is_srgb(internalformat))?;
    let Some((source, _copy)) = source.or_read_back(read_back) else { return Ok(()) };
    let (from_buffer, pixels) = match source {
        Source::Buffer(r) => (Some(r), pixels),
        // The caller's pixels, or a copy of a pixel unpack buffer's.
        Source::Client(p, _) => (None, p),
        Source::Copied(..) | Source::ReadBack(_) => unreachable!("taken apart by or_read_back"),
    };
    let new = Level { width, height, depth: 1, internalformat, format, type_ };
    let area = width as usize * height as usize;
    let data = area != 0 && (from_buffer.is_some() || !pixels.is_null());
    let (texture, names) = c.gl.bound_texture_and_names(object);
    // An EGLImage's source keeps a copy of each image when it is orphaned,
    // which the executor makes by the image's GLES 2.0 pair. Re-specifying
    // a source's own image orphans it now, keeping the others, and it is
    // then no image's source.
    let orphans = texture.is_source(face, level as usize);
    if texture.is_any_source() && !orphans && new.es2_pair().is_none() {
        return Err(c.gl.not_implemented(CALL, "an EGLImage source's image of this OpenGL ES 3.0 sized format"));
    }
    if texture.exec.is_none() && area != 0 && names.full() {
        return Err(GL_OUT_OF_MEMORY);
    }
    let mut staging = if data && from_buffer.is_none() {
        let layout = format::client_layout(width as usize, height as usize, bpp, c.gl.unpack(), pixels as usize)
            .ok_or(GL_INVALID_VALUE)?;
        // SAFETY: the caller's rectangle, as the safety contract says.
        let repack = || unsafe { format::repack(pixels, layout, height as usize, false) };
        Some(c.stage(dev, repack)?)
    } else {
        None
    };
    let (texture, _) = c.gl.bound_texture_and_names(object);
    // Re-specification orphans a sibling and an image's source, as for an
    // unsized image.
    let orphan = texture.respecify(face, level as usize);
    if let Some(handle) = texture.take_sibling() {
        c.gl.release_sibling(handle);
    }
    push_all(c, dev, CALL, orphan);
    let (texture, names) = c.gl.bound_texture_and_names(object);
    texture.images[face][level as usize] = Some(new);
    // Texels the executor would draw into a face it cannot attach yet are
    // held (`Texture::held`), and the image is specified without them.
    // Their type is never read from a buffer (`upload_source`), so they
    // are staged.
    if !tex::webgl_takes_data(type_) && !texture.takes_drawn_texels(level as usize) {
        if let Some(texels) = staging.take() {
            texture.held.push(Held { face, region, texels });
        }
    }
    if texture.exec.is_none() && area == 0 {
        return Ok(());
    }
    let mut commands = Vec::new();
    let exec = texture.ensure_exec(names, &mut commands);
    push_all(c, dev, CALL, commands);
    let image = |buffer, buffer_offset| {
        Command::TexImage(TexImage {
            texture: exec,
            target,
            level,
            internalformat,
            width,
            height,
            depth: 1,
            format,
            type_,
            buffer,
            buffer_offset,
        })
    };
    match staging {
        None => c.push(dev, CALL, image(tex::NO_BUFFER, 0)),
        Some(bytes) => c.push_upload(dev, CALL, image, bytes),
    }
    if let Some(r) = from_buffer.filter(|_| data) {
        c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }));
    }
    replay_held(c, dev, CALL, object, level as usize);
    Ok(())
}

/// Sends the writes held for `level` of the texture bound to `object`
/// (`Texture::held`), in call order, once the executor can draw into its
/// faces: the call that specified one of them has made the six alike.
/// Each is the record `glTexSubImage2D` sends for its region.
///
/// Only `sized_tex_image` makes a level's faces alike while writes are
/// held for it: they are of `GL_DEPTH32F_STENCIL8` images, which no
/// other call specifies a face of (`glCopyTexImage2D` and
/// `glCompressedTexImage2D` take no such format), and `glTexStorage2D`
/// and `glGenerateMipmap`, which specify every face at once, drop the
/// writes of the images they replace.
fn replay_held(c: &mut Context, dev: &mut impl Device, call: &'static str, object: GLenum, level: usize) {
    let (texture, _) = c.gl.bound_texture_and_names(object);
    if !texture.held.iter().any(|h| h.level() == level) || !texture.takes_drawn_texels(level) {
        return;
    }
    let exec = texture.exec.expect("a held write's image has an area");
    let (now, later): (Vec<Held>, Vec<Held>) =
        core::mem::take(&mut texture.held).into_iter().partition(|h| h.level() == level);
    texture.held = later;
    for h in now {
        let command = sub_image_record(exec, h.region, tex::DEPTH_STENCIL, tex::FLOAT_32_UNSIGNED_INT_24_8_REV);
        c.push_upload(dev, call, command, h.texels);
    }
}

/// The `TexSubImage` record that writes `region` of executor texture
/// `exec`'s image from tight rows of `format` and `type_` in a staging
/// buffer.
fn sub_image_record(exec: u32, region: Region, format: GLenum, type_: GLenum) -> impl Fn(u32, u32) -> Command {
    move |buffer, buffer_offset| {
        let ([x, y, z], [width, height, depth]) = (region.at, region.size);
        Command::TexSubImage(TexSubImage {
            texture: exec,
            target: region.target,
            level: region.level,
            x,
            y,
            z,
            width,
            height,
            depth,
            format,
            type_,
            buffer,
            buffer_offset,
        })
    }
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
    upload_call(g, CALL, |c, dev, read_back| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        let es3 = c.gl.api() == state::Api::Es3;
        if !(format::is_texture_format(format) || es3 && tex::ES3_FORMATS.contains(&format))
            || !(tex::TYPES.contains(&type_) || es3 && tex::ES3_TYPES.contains(&type_))
        {
            return Err(GL_INVALID_ENUM);
        }
        max_size(object, level)?;
        if xoffset < 0 || yoffset < 0 || width < 0 || height < 0 {
            return Err(GL_INVALID_VALUE);
        }
        // An image must be specified first (as ES 3.0 says outright).
        let image = c.gl.bound_texture(object).level(face, level as usize).ok_or(GL_INVALID_OPERATION)?;
        // ES 3.0.6 §3.8.6: a compressed image takes only compressed
        // sub-images.
        if image.compressed().is_some() {
            return Err(GL_INVALID_OPERATION);
        }
        if i64::from(xoffset) + i64::from(width) > i64::from(image.width)
            || i64::from(yoffset) + i64::from(height) > i64::from(image.height)
        {
            return Err(GL_INVALID_VALUE);
        }
        if let Some(sized) = image.sized() {
            let sub = SubImage { target, level, xoffset, yoffset, width, height, format, type_ };
            // SAFETY: as this function's.
            return unsafe { sized_tex_sub_image(c, dev, sized.internalformat, sub, pixels, read_back) };
        }
        // An unsized image takes only its own format, in Table 3.3's types
        // and the extensions' (ES 3.0.6 §3.8.5).
        if !format::is_texture_format(format) || !tex::TYPES.contains(&type_) {
            return Err(GL_INVALID_OPERATION);
        }
        let bpp = format::pixel_size(format, type_)?;
        if format != image.format {
            return Err(GL_INVALID_OPERATION);
        }
        let region = Region { target, level, at: [xoffset, yoffset, 0], size: [width, height, 1] };
        let source = upload_source(c, pixels, region, (format, type_, bpp), false, false)?;
        if width == 0 || height == 0 {
            return Ok(());
        }
        if let Source::Buffer(r) = source {
            if type_ != image.type_
                || format::exec_format(format, type_) != format
                || tex::es3_pair_bytes(format, type_).is_none()
            {
                return Err(c.gl.not_implemented(CALL, UNPACK_CONVERSION));
            }
            let exec = c.gl.bound_texture(object).exec.expect("an image with an area has an executor texture");
            c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }));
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

/// A `glTexSubImage2D` call's rectangle and pixel pair.
struct SubImage {
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
}

/// `glTexSubImage2D` into an image of OpenGL ES 3.0 sized format
/// `internalformat` (ES 3.0.6 §3.8.5), once the rectangle has passed: any
/// of the format's Table 3.2 rows, which WebGL 2 converts as ES 3.0 does,
/// so the executor gets the call's own pair (`TexSubImage`).
///
/// # Safety
/// As `tex_image_2d`.
unsafe fn sized_tex_sub_image(
    c: &mut Context,
    dev: &mut impl Device,
    internalformat: GLenum,
    sub: SubImage,
    pixels: *const u8,
    read_back: &mut Option<GLuint>,
) -> Result<(), GLenum> {
    const CALL: &str = "glTexSubImage2D";
    let SubImage { target, level, xoffset, yoffset, width, height, format, type_ } = sub;
    let (object, face) = image_target(target).expect("checked by the caller");
    let bpp = tex::es3_pixel_bytes(internalformat, format, type_).ok_or(GL_INVALID_OPERATION)? as usize;
    let region = Region { target, level, at: [xoffset, yoffset, 0], size: [width, height, 1] };
    let source = upload_source(c, pixels, region, (format, type_, bpp), false, is_srgb(internalformat))?;
    let Some((source, _copy)) = source.or_read_back(read_back) else { return Ok(()) };
    if width == 0 || height == 0 {
        return Ok(());
    }
    // GLES leaves a NULL source undefined; the driver never reads through
    // one (a Kandelo choice, as glReadPixels').
    if matches!(source, Source::Client(p, _) if p.is_null()) {
        return Err(GL_INVALID_VALUE);
    }
    if let Source::Buffer(r) = source {
        let exec = c.gl.bound_texture(object).exec.expect("an image with an area has an executor texture");
        c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }));
        return Ok(());
    }
    // The caller's pixels, or a copy of a pixel unpack buffer's.
    let Source::Client(pixels, _) = source else { unreachable!("taken apart by or_read_back") };
    let layout = format::client_layout(width as usize, height as usize, bpp, c.gl.unpack(), pixels as usize)
        .ok_or(GL_INVALID_VALUE)?;
    // SAFETY: the caller's rectangle, as the safety contract says, or the
    // copy, which `_copy` keeps.
    let tight = c.stage(dev, || unsafe { format::repack(pixels, layout, height as usize, false) })?;
    let (texture, _) = c.gl.bound_texture_and_names(object);
    // Texels the executor would draw into a face it cannot attach yet are
    // held until it can (`Texture::held`).
    if !tex::webgl_takes_data(type_) && !texture.takes_drawn_texels(level as usize) {
        texture.held.push(Held { face, region, texels: tight });
        return Ok(());
    }
    let exec = texture.exec.expect("an image with an area has an executor texture");
    c.push_upload(dev, CALL, sub_image_record(exec, region, format, type_), tight);
    Ok(())
}

/// The most bytes one locked call stages of a 3D or array upload from
/// client memory. A larger upload is split into slabs of whole images
/// (or of rows, when one image is larger), each staged, queued and
/// submitted by a call of its own (`upload_slabs`), so the submission
/// throttle waits between slabs (`cmdbuf`, `gles::call`). The driver then
/// holds at most about `RECLAIM_BYTES` of submitted staging plus two
/// slabs, rather than a whole 3D image (up to 256 MiB at 256x256x256 of
/// 16-byte pixels, past both the heap a guest can expect and the 64 MiB
/// the GPU worker stages for one upload). A quarter of `RECLAIM_BYTES`
/// keeps that peak near the throttle's own bound.
const SLAB_BYTES: usize = super::cmdbuf::RECLAIM_BYTES / 4;

/// The region of an image an upload writes: its image target, level,
/// offset and size, (x, y, z) and (width, height, depth).
#[derive(Clone, Copy, Debug)]
struct Region {
    target: GLenum,
    level: GLint,
    at: [i32; 3],
    size: [i32; 3],
}

impl Region {
    fn is_empty(&self) -> bool {
        self.size.contains(&0)
    }
}

/// Where an upload reads its pixels (ES 3.0.6 §3.7.1).
enum Source {
    /// Client memory at `pixels`, laid out under the unpack state.
    Client(*const u8, format::VolumeLayout),
    /// The bound pixel unpack buffer: the record that uploads the region
    /// from it, `texture` 0 until the caller names its executor texture.
    Buffer(TexSubImageFromBuffer),
    /// The bytes an upload reads from the bound pixel unpack buffer,
    /// copied from the driver's copy of its store, laid out as client
    /// memory at the copy's start, for an upload the executor cannot read
    /// from the buffer in place: into an sRGB image
    /// ([RUNTIME-WORKAROUND: WEBGL-SRGB-UNPACK-BUFFER-UNDECODED]: WebGL 2 in
    /// Chromium and WebKit leaves such an image undecoded when it reads the
    /// buffer in place),
    /// or of type `GL_FLOAT_32_UNSIGNED_INT_24_8_REV`, which WebGL 2 never
    /// reads from a buffer (`tex::webgl_takes_data`).
    Copied(Vec<u8>, format::VolumeLayout),
    /// The bound pixel unpack buffer, whose store the driver must read
    /// back before such an upload can copy from it (`Copied`,
    /// `upload_call`).
    ReadBack(GLuint),
}

impl Source {
    /// `ReadBack` asks `upload_call` for the read-back, through
    /// `read_back`, and is `None`; `Copied` is client memory at the copy,
    /// which the caller keeps while it reads the pointer.
    fn or_read_back(self, read_back: &mut Option<GLuint>) -> Option<(Source, Option<Vec<u8>>)> {
        match self {
            Source::ReadBack(name) => {
                *read_back = Some(name);
                None
            }
            // Moving the copy leaves its bytes where they are.
            Source::Copied(copy, layout) => Some((Source::Client(copy.as_ptr(), layout), Some(copy))),
            source => Some((source, None)),
        }
    }
}

/// Whether sized format `internalformat` is sRGB-encoded (ES 3.0.6
/// §3.8.16).
fn is_srgb(internalformat: GLenum) -> bool {
    matches!(internalformat, es3::GL_SRGB8 | es3::GL_SRGB8_ALPHA8)
}

/// Where an upload of `region` in `format` and `type_` (`bpp` bytes per
/// pixel) reads `pixels`. `volume` for the 3D calls, which also read the
/// image height and skip (ES 3.0.6 §3.7.1).
///
/// With a buffer bound to `GL_PIXEL_UNPACK_BUFFER` (an ES 3.0 context),
/// `pixels` is an offset into its store, and the upload is
/// `GL_INVALID_OPERATION` if the offset is not a whole number of the
/// type's units (Table 3.4), the store is mapped, or the region's bytes
/// would run past the store. The executor reads the store in place, so
/// nothing is staged and the unpack skips become part of the offset,
/// except for an sRGB image (`srgb`) or a `GL_FLOAT_32_UNSIGNED_INT_24_8_REV`
/// upload, which are staged from the driver's copy of the store
/// (`Source::Copied`).
///
/// From client memory a range past what any wasm32 buffer holds, or past
/// the address space, is `GL_INVALID_VALUE`, as `format::client_layout`
/// explains.
fn upload_source(
    c: &Context,
    pixels: *const u8,
    region: Region,
    (format, type_, bpp): (GLenum, GLenum, usize),
    volume: bool,
    srgb: bool,
) -> Result<Source, GLenum> {
    let (image_height, skip_images) = if volume { c.gl.unpack_images() } else { (0, 0) };
    let unpack = c.gl.unpack();
    let layout = format::volume_layout(region.size.map(|v| v as usize), bpp, unpack, image_height, skip_images);
    let bound = match c.gl.api() {
        state::Api::Es3 => c.gl.buffer_binding(es3::GL_PIXEL_UNPACK_BUFFER).filter(|&b| b != 0),
        state::Api::Es2 => None,
    };
    let Some(name) = bound else {
        let layout = layout.ok_or(GL_INVALID_VALUE)?;
        let fits = (pixels as usize as u64).checked_add(layout.end).is_some_and(|end| end <= usize::MAX as u64);
        if layout.end > MAX_READ_BYTES || !fits {
            return Err(GL_INVALID_VALUE);
        }
        return Ok(Source::Client(pixels, layout));
    };
    let buffer = c.gl.buffer(name);
    let offset = pixels as usize as u64;
    let unit = u64::from(tex::type_unit(type_).ok_or(GL_INVALID_ENUM)?);
    let layout = layout.ok_or(GL_INVALID_OPERATION)?;
    let past = !region.is_empty() && offset.checked_add(layout.end).is_none_or(|end| end > u64::from(buffer.size));
    if buffer.mapped() || offset % unit != 0 || past {
        return Err(GL_INVALID_OPERATION);
    }
    // [RUNTIME-WORKAROUND: WEBGL-SRGB-UNPACK-BUFFER-UNDECODED] An sRGB
    // image reads its bytes from the driver's copy of the store, as from
    // client memory, since WebGL 2 in Chromium and WebKit leaves the image
    // undecoded when it reads the buffer in place.
    //
    // WebGL 2 reads no `GL_FLOAT_32_UNSIGNED_INT_24_8_REV` texels from a
    // buffer either (`tex::webgl_takes_data`): the executor writes them
    // from the submission's bytes, so they come from the driver's copy too.
    if (srgb || !tex::webgl_takes_data(type_)) && !region.is_empty() {
        let Some(store) = buffer.contents() else { return Ok(Source::ReadBack(name)) };
        // Within the store, as checked above.
        let bytes = &store[offset as usize..(offset + layout.end) as usize];
        let mut copy = format::staging(bytes.len()).ok_or(GL_OUT_OF_MEMORY)?;
        copy.extend_from_slice(bytes);
        return Ok(Source::Copied(copy, layout));
    }
    let [x, y, z] = region.at;
    let [width, height, depth] = region.size;
    Ok(Source::Buffer(TexSubImageFromBuffer {
        texture: 0,
        target: region.target,
        level: region.level,
        x,
        y,
        z,
        width,
        height,
        depth,
        format,
        type_,
        // An empty region reads nothing and is never recorded.
        buffer: buffer.exec().unwrap_or(0),
        // Within the store, which a kgpu buffer's u32 length bounds.
        offset: (offset + layout.start) as u32,
        row_length: unpack.row_length,
        image_height,
        alignment: unpack.alignment as u32,
    }))
}

/// A client upload too large for one call's staging (`SLAB_BYTES`): the
/// region of executor texture `exec`'s image it fills, and its source.
struct Slabs {
    exec: u32,
    region: Region,
    format: GLenum,
    type_: GLenum,
    pixels: *const u8,
    layout: format::VolumeLayout,
    /// The copy `pixels` points into, when it is one (`Source::Copied`),
    /// kept until the last slab is staged.
    _copy: Option<Vec<u8>>,
}

/// Uploads `s` in slabs of at most `SLAB_BYTES`, each in a call of its
/// own that submits it (`SLAB_BYTES`). It stops at the first slab that
/// cannot be staged (`GL_OUT_OF_MEMORY`) or submitted (the context is
/// lost), as a native driver's upload that runs out of memory leaves the
/// image's contents undefined.
///
/// # Safety
/// `s.pixels` is readable for every byte `s.layout` selects.
unsafe fn upload_slabs(g: &mut impl Gpu, call: &'static str, s: Slabs) {
    let row = s.layout.row as usize;
    let [x, y, z] = s.region.at;
    let [width, height, depth] = s.region.size.map(|v| v as usize);
    let image = row * height;
    let (images, rows) =
        if image <= SLAB_BYTES { ((SLAB_BYTES / image).max(1), height) } else { (1, (SLAB_BYTES / row).max(1)) };
    let mut z0 = 0;
    while z0 < depth {
        let n = images.min(depth - z0);
        let mut y0 = 0;
        while y0 < height {
            let m = rows.min(height - y0);
            let mut sent = false;
            texture_call(g, |c, dev| {
                // SAFETY: images z0..z0 + n, rows y0..y0 + m lie inside the
                // region, as the caller's contract says.
                let bgra = s.format == GL_BGRA_EXT;
                let repack = || unsafe { format::repack_region(s.pixels, s.layout, z0..z0 + n, y0..y0 + m, bgra) };
                let tight = c.stage(dev, repack)?;
                // The region fits an image, so its offsets fit an i32.
                let sub = |buffer, buffer_offset| {
                    Command::TexSubImage(TexSubImage {
                        texture: s.exec,
                        target: s.region.target,
                        level: s.region.level,
                        x,
                        y: y + y0 as i32,
                        z: z + z0 as i32,
                        width: width as i32,
                        height: m as i32,
                        depth: n as i32,
                        format: volume_exec_format(s.format),
                        type_: s.type_,
                        buffer,
                        buffer_offset,
                    })
                };
                c.push_upload(dev, call, sub, tight);
                sent = c.flush(dev, call).is_ok();
                Ok(())
            });
            if !sent {
                return;
            }
            y0 += m;
        }
        z0 += n;
    }
}

/// Queues a client upload of `source` into `region` of executor texture
/// `exec`: one `TexSubImage` if it fits a call's staging, else slabs
/// returned for the caller to upload once the lock is released.
///
/// # Safety
/// As `upload_slabs`'s, for the client source.
unsafe fn upload_client(
    c: &mut Context,
    dev: &mut impl Device,
    call: &'static str,
    exec: u32,
    region: Region,
    (format, type_): (GLenum, GLenum),
    (pixels, layout): (*const u8, format::VolumeLayout),
) -> Result<Option<Slabs>, GLenum> {
    let [width, height, depth] = region.size.map(|v| v as usize);
    if layout.row as usize * height * depth > SLAB_BYTES {
        return Ok(Some(Slabs { exec, region, format, type_, pixels, layout, _copy: None }));
    }
    // SAFETY: the caller's region, as the safety contract says.
    let bgra = format == GL_BGRA_EXT;
    let tight = c.stage(dev, || unsafe { format::repack_region(pixels, layout, 0..depth, 0..height, bgra) })?;
    let [x, y, z] = region.at;
    let sub = |buffer, buffer_offset| {
        Command::TexSubImage(TexSubImage {
            texture: exec,
            target: region.target,
            level: region.level,
            x,
            y,
            z,
            width: width as i32,
            height: height as i32,
            depth: depth as i32,
            format: volume_exec_format(format),
            type_,
            buffer,
            buffer_offset,
        })
    };
    c.push_upload(dev, call, sub, tight);
    Ok(None)
}

/// The largest width and height, and depth, of `target`'s level `level`
/// (ES 3.0.6 §3.8.3: `GL_MAX_3D_TEXTURE_SIZE` for each of a 3D texture's
/// sizes, halving with the level; `GL_MAX_ARRAY_TEXTURE_LAYERS` layers at
/// every level of an array), or `GL_INVALID_VALUE` past the last level.
fn volume_limits(target: GLenum, level: GLint) -> Result<(i32, i32), GLenum> {
    Ok((max_size(target, level)?, tex::max_depth(target, level).ok_or(GL_INVALID_VALUE)?))
}

/// ES 3.0.6 Tables 3.3, 3.4 and 3.5's formats and types for a 3D call,
/// with OES_texture_half_float's type, which names glTexImage3D too, and
/// GL_EXT_texture_format_BGRA8888's format, whose row of Table 3.2 holds
/// for these calls as for glTexImage2D; `GL_INVALID_ENUM` otherwise.
fn check_volume_pair(format: GLenum, type_: GLenum) -> Result<(), GLenum> {
    if !(tex::FORMATS.contains(&format) || tex::ES3_FORMATS.contains(&format) || format == GL_BGRA_EXT)
        || !(tex::TYPES.contains(&type_) || tex::ES3_TYPES.contains(&type_))
    {
        return Err(GL_INVALID_ENUM);
    }
    Ok(())
}

/// The format a 3D or array upload of `format` reaches the executor in:
/// a `GL_BGRA_EXT` image is RGBA there (WebGL 2 has no BGRA format, and
/// the driver swaps each staged pixel, `format::repack_region`), every
/// other format itself.
fn volume_exec_format(format: GLenum) -> GLenum {
    if format == GL_BGRA_EXT { GL_RGBA } else { format }
}

/// `glTexImage3D` (ES 3.0.6 §3.8.3) of a 3D or 2D array texture, with
/// that section's errors, from client memory or a pixel unpack buffer
/// (`upload_source`). The image reaches the executor as the call named
/// it (`TexImage`): WebGL 2 takes the same internal formats, formats and
/// types for these targets. An unsized image of an extension's format or
/// type (`GL_RED_EXT`, `GL_RG_EXT`, `GL_HALF_FLOAT_OES`), which WebGL 2
/// has no 3D form of, ends the process (`State::not_implemented`).
///
/// # Safety
/// `pixels` is NULL, an offset into the bound pixel unpack buffer, or
/// readable for the region under the unpack state (§3.7.1).
#[allow(clippy::too_many_arguments)]
pub unsafe fn tex_image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    border: GLint,
    format: GLenum,
    type_: GLenum,
    pixels: *const u8,
) {
    const CALL: &str = "glTexImage3D";
    let mut slabs = None;
    upload_call(g, CALL, |c, dev, read_back| {
        if !require_es3(c) {
            return Ok(());
        }
        if !is_volume_target(target) {
            return Err(GL_INVALID_ENUM);
        }
        check_volume_pair(format, type_)?;
        // GL_EXT_texture_format_BGRA8888 (revision 1.4): GL_BGRA8_EXT is
        // a sized internal format of the base format GL_BGRA_EXT, which
        // Table 3.2's one BGRA row specifies as glTexImage2D does.
        let internalformat = match internalformat as GLenum {
            GL_BGRA8_EXT => GL_BGRA_EXT,
            f => f,
        };
        let sized = tex::sized(internalformat);
        if sized.is_none() && !tex::FORMATS.contains(&internalformat) && internalformat != GL_BGRA_EXT {
            return Err(unsized_internalformat_error(c, internalformat));
        }
        let (max, layers) = volume_limits(target, level)?;
        let sizes_ok = (0..=max).contains(&width) && (0..=max).contains(&height) && (0..=layers).contains(&depth);
        if !sizes_ok || border != 0 {
            return Err(GL_INVALID_VALUE);
        }
        // As for glTexImage2D (ES 3.0.6 §3.8.4).
        if c.gl.bound_texture(target).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        let new = match sized {
            Some(s) => {
                // Table 3.2: the format and type must be one of the
                // internal format's rows.
                tex::es3_pixel_bytes(internalformat, format, type_).ok_or(GL_INVALID_OPERATION)?;
                // Depth and depth-stencil images are 2D, array and cube
                // map images only.
                if s.depth_bits > 0 && target == es3::GL_TEXTURE_3D {
                    return Err(GL_INVALID_OPERATION);
                }
                Level { width, height, depth, internalformat, format, type_ }
            }
            None => {
                // An unsized image takes only its own format, in Table
                // 3.3's pairs and the extensions'.
                if !tex::TYPES.contains(&type_) || internalformat != format {
                    return Err(GL_INVALID_OPERATION);
                }
                format::pixel_size(format, type_)?;
                if format != GL_BGRA_EXT && tex::es3_pixel_bytes(format, format, type_).is_none() {
                    let case = "an unsized 3D or array image of an extension's format or type";
                    return Err(c.gl.not_implemented(CALL, case));
                }
                Level { depth, ..Level::of_pair(width, height, format, type_) }
            }
        };
        let bpp = match format {
            GL_BGRA_EXT => 4,
            _ => tex::es3_pixel_bytes(internalformat, format, type_).expect("checked above") as usize,
        };
        let region = Region { target, level, at: [0; 3], size: [width, height, depth] };
        let srgb = sized.is_some_and(|s| is_srgb(s.internalformat));
        let source = upload_source(c, pixels, region, (format, type_, bpp), true, srgb)?;
        let Some((source, copy)) = source.or_read_back(read_back) else { return Ok(()) };
        // The executor uploads a buffer's bytes as they are, and only the
        // driver swaps a BGRA image's.
        if format == GL_BGRA_EXT && !region.is_empty() && matches!(source, Source::Buffer(_)) {
            return Err(c.gl.not_implemented(CALL, UNPACK_CONVERSION));
        }
        let data = !region.is_empty() && !matches!(source, Source::Client(p, _) if p.is_null());
        let (texture, names) = c.gl.bound_texture_and_names(target);
        if texture.exec.is_none() && !region.is_empty() && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        texture.images[0][level as usize] = Some(new);
        // As for a 2D image: nothing to give an executor that holds no
        // texture for this one, for an image without texels.
        if texture.exec.is_none() && region.is_empty() {
            return Ok(());
        }
        let mut commands = Vec::new();
        let exec = texture.ensure_exec(names, &mut commands);
        push_all(c, dev, CALL, commands);
        let image = |buffer, buffer_offset| {
            Command::TexImage(TexImage {
                texture: exec,
                target,
                level,
                internalformat: volume_exec_format(internalformat),
                width,
                height,
                depth,
                format: volume_exec_format(format),
                type_,
                buffer,
                buffer_offset,
            })
        };
        match source {
            // One record with the image's data, when it fits a call's
            // staging.
            Source::Client(p, layout)
                if data && layout.row as usize * height as usize * depth as usize <= SLAB_BYTES =>
            {
                // SAFETY: the caller's region, as the safety contract says,
                // or the copy.
                let bgra = format == GL_BGRA_EXT;
                let tight = c.stage(dev, || unsafe {
                    format::repack_region(p, layout, 0..depth as usize, 0..height as usize, bgra)
                })?;
                c.push_upload(dev, CALL, image, tight);
            }
            Source::Client(p, layout) if data => {
                c.push(dev, CALL, image(tex::NO_BUFFER, 0));
                slabs = Some(Slabs { exec, region, format, type_, pixels: p, layout, _copy: copy });
            }
            Source::Buffer(r) if data => {
                c.push(dev, CALL, image(tex::NO_BUFFER, 0));
                c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }));
            }
            _ => c.push(dev, CALL, image(tex::NO_BUFFER, 0)),
        }
        Ok(())
    });
    if let Some(s) = slabs {
        // SAFETY: the caller's region, as the safety contract says.
        unsafe { upload_slabs(g, CALL, s) };
    }
}

/// `glTexSubImage3D` (ES 3.0.6 §3.8.5) into an image of a 3D or 2D array
/// texture, from client memory or a pixel unpack buffer (`upload_source`).
/// A sized image takes any of its Table 3.2 rows, which WebGL 2 converts
/// as ES 3.0 does; an unsized one only its own format and type, the one
/// row of Table 3.2 its effective internal format has.
///
/// # Safety
/// As `tex_image_3d`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn tex_sub_image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: *const u8,
) {
    const CALL: &str = "glTexSubImage3D";
    let mut slabs = None;
    upload_call(g, CALL, |c, dev, read_back| {
        if !require_es3(c) {
            return Ok(());
        }
        if !is_volume_target(target) {
            return Err(GL_INVALID_ENUM);
        }
        check_volume_pair(format, type_)?;
        volume_limits(target, level)?;
        if [xoffset, yoffset, zoffset, width, height, depth].iter().any(|&v| v < 0) {
            return Err(GL_INVALID_VALUE);
        }
        let image = c.gl.bound_texture(target).level(0, level as usize).ok_or(GL_INVALID_OPERATION)?;
        // As for glTexSubImage2D (ES 3.0.6 §3.8.6).
        if image.compressed().is_some() {
            return Err(GL_INVALID_OPERATION);
        }
        let past = |at: i32, size: i32, max: i32| i64::from(at) + i64::from(size) > i64::from(max);
        if past(xoffset, width, image.width) || past(yoffset, height, image.height) || past(zoffset, depth, image.depth)
        {
            return Err(GL_INVALID_VALUE);
        }
        let bpp = match image.sized() {
            Some(s) => tex::es3_pixel_bytes(s.internalformat, format, type_).ok_or(GL_INVALID_OPERATION)?,
            None if (format, type_) == (GL_BGRA_EXT, GL_UNSIGNED_BYTE) && image.format == GL_BGRA_EXT => 4,
            None if (format, type_) == (image.format, image.type_) => {
                tex::es3_pixel_bytes(format, format, type_).expect("an unsized image's own pair")
            }
            None => return Err(GL_INVALID_OPERATION),
        } as usize;
        let region = Region { target, level, at: [xoffset, yoffset, zoffset], size: [width, height, depth] };
        let srgb = image.sized().is_some_and(|s| is_srgb(s.internalformat));
        let source = upload_source(c, pixels, region, (format, type_, bpp), true, srgb)?;
        let Some((source, copy)) = source.or_read_back(read_back) else { return Ok(()) };
        if region.is_empty() {
            return Ok(());
        }
        // GLES leaves a NULL source undefined; the driver never reads
        // through one (a Kandelo choice, as glTexSubImage2D's).
        if matches!(source, Source::Client(p, _) if p.is_null()) {
            return Err(GL_INVALID_VALUE);
        }
        let exec = c.gl.bound_texture(target).exec.expect("an image with texels has an executor texture");
        match source {
            // As for glTexImage3D: only the driver swaps BGRA pixels.
            Source::Buffer(_) if format == GL_BGRA_EXT => return Err(c.gl.not_implemented(CALL, UNPACK_CONVERSION)),
            Source::Buffer(r) => {
                c.push(dev, CALL, Command::TexSubImageFromBuffer(TexSubImageFromBuffer { texture: exec, ..r }))
            }
            // SAFETY: the caller's region, as the safety contract says, or
            // the copy, which the slabs keep.
            Source::Client(p, layout) => {
                let upload = unsafe { upload_client(c, dev, CALL, exec, region, (format, type_), (p, layout)) }?;
                slabs = upload.map(|s| Slabs { _copy: copy, ..s });
            }
            Source::Copied(..) | Source::ReadBack(_) => unreachable!("taken apart by or_read_back"),
        }
        Ok(())
    });
    if let Some(s) = slabs {
        // SAFETY: the caller's region, as the safety contract says.
        unsafe { upload_slabs(g, CALL, s) };
    }
}

/// `glTexStorage2D` (`volume` false: the 2D and cube map targets) and
/// `glTexStorage3D` (the 3D and 2D array targets), ES 3.0.6 §3.8.4: every
/// level 0 through `levels - 1` of the bound texture at once, of one sized
/// internal format, each half the size of the one before (an array's
/// layers stay), with unspecified contents; the texture is then
/// immutable. Its other images are gone.
///
/// The executor gets one `TexStorage`, which WebGL 2 makes real immutable
/// storage of (`texStorage2D`, `texStorage3D`) rather than one image
/// specification per level: WebGL then refuses a later specification and
/// checks every sub-image against the storage's format as ES 3.0 does,
/// clamps the base and maximum levels to the storage's levels as
/// §3.8.10.4 does, and takes the depth, stencil and integer formats
/// without a pixel pair to name.
///
/// A storage of an ETC2 or EAC format (ES 3.0.6 Table 3.19), which these
/// calls take as sized formats, is one of the decoded format the
/// executor holds instead (`etc::Format::decoded`); the model keeps the
/// compressed format, and compressed sub-images fill the levels.
///
/// Re-specifying an EGLImage sibling this way orphans it, and an image's
/// source gives the image its old storage, as for glTexImage2D.
#[allow(clippy::too_many_arguments)]
fn tex_storage(
    g: &mut impl Gpu,
    call: &'static str,
    volume: bool,
    target: GLenum,
    levels: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
) {
    texture_call(g, |c, dev| {
        if !require_es3(c) {
            return Ok(());
        }
        let target_ok =
            if volume { is_volume_target(target) } else { matches!(target, GL_TEXTURE_2D | GL_TEXTURE_CUBE_MAP) };
        if !target_ok {
            return Err(GL_INVALID_ENUM);
        }
        // GL_EXT_texture_format_BGRA8888 names GL_BGRA8_EXT a sized
        // format; whether a storage takes it, WebGL 2 having no BGRA
        // storage, is not modeled.
        if internalformat == GL_BGRA8_EXT {
            return Err(c.gl.not_implemented(call, "a GL_BGRA8_EXT storage"));
        }
        // Only Tables 3.13, 3.14 and 3.19's sized formats: an unsized one,
        // or any other value, is GL_INVALID_ENUM. `sized` is what the
        // executor holds.
        let compressed = super::etc::lookup(internalformat);
        let sized = tex::sized(compressed.map_or(internalformat, |f| f.decoded)).ok_or(GL_INVALID_ENUM)?;
        if levels < 1 || width < 1 || height < 1 || depth < 1 {
            return Err(GL_INVALID_VALUE);
        }
        // Level 0's sizes obey glTexImage*'s limits; a 2D or cube map
        // storage has depth 1, as glTexStorage2D names none.
        let (max, max_depth) = volume_limits(target, 0)?;
        if width > max || height > max || depth > max_depth || (target == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        if levels > tex::storage_max_levels(target, width, height, depth) {
            return Err(GL_INVALID_OPERATION);
        }
        // Depth and depth-stencil images are 2D, array and cube map images
        // only (§3.8.3), and so are ETC2 and EAC images: §3.8.4 makes a
        // compressed storage the images glCompressedTexImage3D would
        // specify, which refuses a 3D target (§3.8.6).
        if target == es3::GL_TEXTURE_3D && (sized.depth_bits + sized.stencil_bits > 0 || compressed.is_some()) {
            return Err(GL_INVALID_OPERATION);
        }
        let name = c.gl.texture_binding(target);
        if name == 0 || c.gl.bound_texture(target).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        // Its format and type are Table 3.2's first row for the format: a
        // sized image's pair is no part of what it holds (`Level`).
        let level0 = if compressed.is_some() {
            Level::compressed_of(width, height, depth, internalformat)
        } else {
            let &(_, format, type_, _) =
                tex::SIZED_PAIRS.iter().find(|r| r.0 == internalformat).expect("every sized format has a row");
            Level { width, height, depth, internalformat, format, type_ }
        };
        let texture = c.gl.bound_texture(target);
        let faces = texture.faces();
        let (texture, names) = c.gl.bound_texture_and_names(target);
        if texture.exec.is_none() && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        // Every image is replaced: an image's source gives its storage up
        // with nothing kept, and a sibling relation ends.
        let orphan = texture.give_up_source();
        texture.gl_sibling = None;
        if let Some(handle) = texture.take_sibling() {
            c.gl.release_sibling(handle);
        }
        let (texture, names) = c.gl.bound_texture_and_names(target);
        texture.images = [[None; LEVELS]; 6];
        // Every face of each level is alike, so no write waits.
        texture.held.clear();
        let is_3d = target == es3::GL_TEXTURE_3D;
        for face in 0..faces {
            for i in 0..levels as usize {
                let size = |v: i32| (v >> i).max(1);
                let depth = if is_3d { size(depth) } else { depth };
                texture.images[face][i] = Some(Level { width: size(width), height: size(height), depth, ..level0 });
            }
        }
        texture.immutable_levels = Some(levels);
        let mut commands = orphan;
        let exec = texture.ensure_exec(names, &mut commands);
        commands.push(Command::TexStorage(TexStorage {
            texture: exec,
            target,
            levels,
            internalformat: sized.internalformat,
            width,
            height,
            depth,
        }));
        push_all(c, dev, call, commands);
        Ok(())
    });
}

/// `glTexStorage2D` (ES 3.0.6 §3.8.4; `tex_storage`).
pub fn tex_storage_2d(
    g: &mut impl Gpu,
    target: GLenum,
    levels: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    tex_storage(g, "glTexStorage2D", false, target, levels, internalformat, width, height, 1);
}

/// `glTexStorage3D` (ES 3.0.6 §3.8.4; `tex_storage`).
pub fn tex_storage_3d(
    g: &mut impl Gpu,
    target: GLenum,
    levels: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
) {
    tex_storage(g, "glTexStorage3D", true, target, levels, internalformat, width, height, depth);
}

/// `glCopyTexSubImage3D` (ES 3.0.6 §3.8.5), from the bound framebuffer
/// into layer `zoffset` of a 3D or 2D array image, as
/// `glCopyTexSubImage2D` copies into a 2D image (`TexCopySub`).
#[allow(clippy::too_many_arguments)]
pub fn copy_tex_sub_image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    // A Wayland window's frame is reserved first, as for
    // glCopyTexSubImage2D.
    crate::egl::window::reserve_present(g);
    const CALL: &str = "glCopyTexSubImage3D";
    texture_call(g, |c, dev| {
        if !require_es3(c) {
            return Ok(());
        }
        if !is_volume_target(target) {
            return Err(GL_INVALID_ENUM);
        }
        volume_limits(target, level)?;
        if xoffset < 0 || yoffset < 0 || zoffset < 0 || width < 0 || height < 0 {
            return Err(GL_INVALID_VALUE);
        }
        let image = c.gl.bound_texture(target).level(0, level as usize).ok_or(GL_INVALID_OPERATION)?;
        if i64::from(xoffset) + i64::from(width) > i64::from(image.width)
            || i64::from(yoffset) + i64::from(height) > i64::from(image.height)
            || zoffset >= image.depth
        {
            return Err(GL_INVALID_VALUE);
        }
        // ES 3.0.6 §3.8.6: no copy into a compressed image.
        if image.compressed().is_some() {
            return Err(GL_INVALID_OPERATION);
        }
        let (dest, source) = copy_sub_pairs(c, CALL, &image)?;
        // A copy from the layer itself leaves undefined texels (§4.4.4): it
        // is left, as glCopyTexSubImage2D leaves its image.
        let feedback = c.gl.read_attachment_is(c.gl.texture_binding(target), target, level, zoffset);
        // Source texels outside the color buffer are undefined (§4.3.1)
        // and stay as they are (module docs).
        let (source_w, source_h) = c.gl.read_target_size().expect("a complete framebuffer has a size");
        let x0 = i64::from(x).max(0);
        let y0 = i64::from(y).max(0);
        let x1 = (i64::from(x) + i64::from(width)).min(i64::from(source_w));
        let y1 = (i64::from(y) + i64::from(height)).min(i64::from(source_h));
        if x0 >= x1 || y0 >= y1 || feedback {
            return Ok(());
        }
        if !c.read_color_resolved(dev) {
            return Ok(());
        }
        let exec = c.gl.bound_texture(target).exec.expect("an image with texels has an executor texture");
        let mut commands = c.gl.sync_read_target()?;
        // Each clipped value lies between the call's and the buffer's, so
        // it fits an i32.
        commands.push(Command::TexCopySub(TexCopySub {
            texture: exec,
            target,
            level,
            xoffset: (i64::from(xoffset) + x0 - i64::from(x)) as i32,
            yoffset: (i64::from(yoffset) + y0 - i64::from(y)) as i32,
            zoffset,
            x: x0 as i32,
            // From a window surface: at storage y, rows reversed.
            y: c.gl.read_storage_y(y0 as i32, (y1 - y0) as i32),
            width: (x1 - x0) as i32,
            height: (y1 - y0) as i32,
            format: dest.0,
            type_: dest.1,
            source_format: source.0,
            source_type: source.1,
            flip_y: c.gl.read_flip_height().is_some(),
        }));
        push_all(c, dev, CALL, commands);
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
    // lock (`egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    const CALL: &str = "glCopyTexImage2D";
    texture_call(g, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        // ES 3.0.6 §3.8.5: internalformat takes TexImage2D's values, among
        // them Table 3.13's sized formats.
        let sized = if c.gl.api() == state::Api::Es3 { tex::sized(internalformat) } else { None };
        if sized.is_none() && !tex::FORMATS.contains(&internalformat) {
            return Err(unsized_internalformat_error(c, internalformat));
        }
        check_image_size(object, level, width, height)?;
        if border != 0 || (object == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        // As for glTexImage2D (ES 3.0.6 §3.8.4).
        if c.gl.bound_texture(object).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        let source = copy_source(c)?;
        let image = match sized {
            Some(s) => {
                sized_copy_pairs(&source, s)?;
                // A sized image's pair is no part of what it holds
                // (`Level`): Table 3.2's first row for the format.
                let &(_, format, type_, _) =
                    tex::SIZED_PAIRS.iter().find(|r| r.0 == internalformat).expect("every sized format has a row");
                Level { width, height, depth: 1, internalformat, format, type_ }
            }
            None => {
                let pair = unsized_copy_source(c, CALL, source)?;
                copy_allowed(pair.0, internalformat)?;
                Level::of_pair(width, height, internalformat, copy_type(internalformat, pair))
            }
        };
        let feedback = c.gl.read_attachment_is(c.gl.texture_binding(object), target, level, 0);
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
        if encodes && !feedback && !c.read_color_resolved(dev) {
            return Ok(());
        }
        let sync = if encodes && !feedback { c.gl.sync_read_target()? } else { Vec::new() };
        let (texture, _) = c.gl.bound_texture_and_names(object);
        let orphan = texture.respecify(face, level as usize);
        if let Some(handle) = texture.take_sibling() {
            c.gl.release_sibling(handle);
        }
        let (texture, names) = c.gl.bound_texture_and_names(object);
        texture.images[face][level as usize] = Some(image);
        if !encodes {
            return Ok(());
        }
        let mut commands = orphan;
        let exec = texture.ensure_exec(names, &mut commands);
        commands.extend(sync);
        // From a window surface the rectangle is at storage y, copied with
        // its rows reversed (COPY_FLIP_Y, ruling G9).
        let (flip_y, storage_y) = (c.gl.read_flip_height().is_some(), c.gl.read_storage_y(y, height));
        if feedback {
            // The texels a copy from itself would give are undefined
            // (§4.4.4): the image is re-specified without contents.
            let (format, type_) = (image.format, image.type_);
            commands.push(if sized.is_some() {
                Command::TexImage(TexImage {
                    texture: exec, target, level, internalformat, width, height, depth: 1, format, type_,
                    buffer: tex::NO_BUFFER, buffer_offset: 0,
                })
            } else {
                Command::TextureImage(TextureImage {
                    texture: exec, face: target, level, internalformat, width, height, format, type_,
                    buffer: tex::NO_BUFFER, buffer_offset: 0,
                })
            });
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
    // lock (`egl::window::reserve_present`).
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
        // ES 3.0.6 §3.8.6: no copy into a compressed image.
        if image.compressed().is_some() {
            return Err(GL_INVALID_OPERATION);
        }
        let (dest, source) = copy_sub_pairs(c, CALL, &image)?;
        // A copy from itself leaves undefined texels (§4.4.4): it is left.
        let feedback = c.gl.read_attachment_is(c.gl.texture_binding(object), target, level, 0);
        // Source texels outside the color buffer are undefined (§4.3.1)
        // and stay as they are (module docs).
        let (source_w, source_h) = c.gl.read_target_size().expect("a complete framebuffer has a size");
        let x0 = i64::from(x).max(0);
        let y0 = i64::from(y).max(0);
        let x1 = (i64::from(x) + i64::from(width)).min(i64::from(source_w));
        let y1 = (i64::from(y) + i64::from(height)).min(i64::from(source_h));
        if x0 >= x1 || y0 >= y1 || feedback {
            return Ok(());
        }
        if !c.read_color_resolved(dev) {
            return Ok(());
        }
        let exec = c.gl.bound_texture(object).exec.expect("an image with an area has an executor texture");
        let mut commands = c.gl.sync_read_target()?;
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
            y: c.gl.read_storage_y(y0 as i32, (y1 - y0) as i32),
            width: (x1 - x0) as i32,
            height: (y1 - y0) as i32,
            format: dest.0,
            type_: dest.1,
            source_format: source.0,
            source_type: source.1,
            flip_y: c.gl.read_flip_height().is_some(),
        }));
        push_all(c, dev, CALL, commands);
        Ok(())
    });
}

/// Where a compressed upload reads its blocks (ES 3.0.6 §3.8.6).
#[derive(Clone, Copy)]
enum Blocks {
    /// Client memory: the call's `imageSize` bytes, or none at NULL.
    Client(*const u8),
    /// The bound pixel unpack buffer's store from `offset`, which the
    /// driver reads from its own copy (`Buffer::contents`): decoding
    /// happens here, so the executor cannot read the store in place as it
    /// does for an uncompressed upload.
    Buffer { name: GLuint, offset: usize },
}

/// Where a compressed upload of `image_size` bytes reads them, `data`
/// being an offset into the store with a buffer bound to
/// `GL_PIXEL_UNPACK_BUFFER` (an ES 3.0 context): `GL_INVALID_OPERATION`
/// if that store is mapped or the bytes run past it (ES 3.0.6 §3.8.6, as
/// §3.7.1 for uncompressed uploads). `Err(Ok(name))` when the region has
/// texels and the driver holds no copy of that buffer's store yet, which
/// must be read back first (`compressed_call`). From client memory, a
/// range past the address space is `GL_INVALID_VALUE`, as for
/// `upload_source`.
fn compressed_source(
    c: &Context,
    data: *const u8,
    image_size: usize,
    region: Region,
) -> Result<Blocks, Result<GLuint, GLenum>> {
    let bound = match c.gl.api() {
        state::Api::Es3 => c.gl.buffer_binding(es3::GL_PIXEL_UNPACK_BUFFER).filter(|&b| b != 0),
        state::Api::Es2 => None,
    };
    let Some(name) = bound else {
        let fits = (data as usize).checked_add(image_size).is_some();
        if !fits || image_size as u64 > MAX_READ_BYTES {
            return Err(Err(GL_INVALID_VALUE));
        }
        return Ok(Blocks::Client(data));
    };
    let buffer = c.gl.buffer(name);
    let offset = data as usize;
    let end = offset.checked_add(image_size);
    let past = !region.is_empty() && end.is_none_or(|end| end as u64 > u64::from(buffer.size));
    if buffer.mapped() || past {
        return Err(Err(GL_INVALID_OPERATION));
    }
    if !region.is_empty() && buffer.contents().is_none() {
        return Err(Ok(name));
    }
    Ok(Blocks::Buffer { name, offset })
}

/// A compressed upload's region, once its image is specified and its
/// executor texture named, and the blocks it decodes from.
#[derive(Clone, Copy)]
struct Decode {
    exec: u32,
    region: Region,
    format: &'static super::etc::Format,
    blocks: Blocks,
}

impl Decode {
    /// The decoded bytes of the whole region.
    fn decoded_bytes(&self) -> usize {
        let [width, height, depth] = self.region.size.map(|v| v as usize);
        width * height * depth * self.format.texel_bytes
    }

    /// The decoded texels of layers `layers` and rows `rows` (each
    /// starting on a block row) of the region, staged.
    fn stage(
        &self,
        c: &mut Context,
        dev: &mut impl Device,
        layers: core::ops::Range<usize>,
        rows: core::ops::Range<usize>,
    ) -> Result<Vec<u8>, GLenum> {
        let [width, height, depth] = self.region.size;
        let len = self.format.image_bytes(width, height, depth).expect("a checked size") as usize;
        let start = match self.blocks {
            Blocks::Client(p) => p,
            Blocks::Buffer { name, offset } => {
                // The store's copy, which `compressed_source` found or had
                // read back; nothing writes the store during the call.
                let shadow = c.gl.buffer(name).contents().expect("a store the driver holds a copy of");
                shadow[offset..offset + len].as_ptr()
            }
        };
        // SAFETY: `len` bytes from `start`: the caller's memory, as the
        // calls' safety contracts say, or the buffer's copy, which
        // staging does not touch.
        let src = unsafe { core::slice::from_raw_parts(start, len) };
        let size = (width as usize, height as usize);
        c.stage(dev, || self.format.decode_region(src, size, layers.clone(), rows.clone()))
    }

    /// The record that writes `layers` and `rows` of the region from a
    /// staging buffer.
    fn sub_image(
        &self,
        layers: core::ops::Range<usize>,
        rows: core::ops::Range<usize>,
    ) -> impl Fn(u32, u32) -> Command + use<> {
        let (d, f) = (*self, self.format);
        move |buffer, buffer_offset| {
            let [x, y, z] = d.region.at;
            // Within the region, which fits an image, so each fits an i32.
            Command::TexSubImage(TexSubImage {
                texture: d.exec,
                target: d.region.target,
                level: d.region.level,
                x,
                y: y + rows.start as i32,
                z: z + layers.start as i32,
                width: d.region.size[0],
                height: rows.len() as i32,
                depth: layers.len() as i32,
                format: f.format,
                type_: f.type_,
                buffer,
                buffer_offset,
            })
        }
    }
}

/// What one pass of a compressed call left to do (`compressed_call`).
enum Step {
    /// Done, or done but for decoding the region in slabs.
    Done(Option<Decode>),
    /// The driver must read back this pixel unpack buffer's store first.
    ReadBack(GLuint),
}

/// Runs an upload call: `f`, its checks and work, under the driver lock
/// (`texture_call`). If `f` needs the driver's copy of a pixel unpack
/// buffer's store that it does not hold, it names the buffer in its last
/// argument and changes nothing; the store is read back
/// (`buffer::read_back`: a wait, without the lock) and `f` runs again
/// from the start.
fn upload_call<G: Gpu>(
    g: &mut G,
    call: &'static str,
    mut f: impl FnMut(&mut Context, &mut G::Dev, &mut Option<GLuint>) -> Result<(), GLenum>,
) {
    for pass in 0..2 {
        let mut read_back = None;
        texture_call(g, |c, dev| f(c, dev, &mut read_back));
        let Some(name) = read_back else { return };
        assert_eq!(pass, 0, "{call}: a store read back has a copy");
        if !super::buffer::read_back(g, call, |_| alloc::vec![name]) {
            return;
        }
    }
}

/// Runs a compressed call (`upload_call`), whose blocks the driver
/// decodes. A decode too large for one call's staging then goes in slabs,
/// as large 3D uploads do (`SLAB_BYTES`).
fn compressed_call<G: Gpu>(
    g: &mut G,
    call: &'static str,
    mut f: impl FnMut(&mut Context, &mut G::Dev) -> Result<Step, GLenum>,
) {
    let mut slabs = None;
    upload_call(g, call, |c, dev, read_back| {
        match f(c, dev)? {
            Step::Done(decode) => slabs = decode,
            Step::ReadBack(name) => *read_back = Some(name),
        }
        Ok(())
    });
    if let Some(decode) = slabs {
        decode_slabs(g, call, decode);
    }
}

/// Decodes `d`'s region into its image in slabs of at most `SLAB_BYTES`
/// of texels: whole layers, or block rows of one layer when a layer is
/// larger. Each is staged, queued and submitted by a call of its own, and
/// it stops at the first that cannot be (`upload_slabs`).
fn decode_slabs(g: &mut impl Gpu, call: &'static str, d: Decode) {
    let [width, height, depth] = d.region.size.map(|v| v as usize);
    let row = width * d.format.texel_bytes;
    let layer = row * height;
    let (layers, rows) = if layer <= SLAB_BYTES {
        ((SLAB_BYTES / layer).max(1), height)
    } else {
        (1, (SLAB_BYTES / row / 4 * 4).max(4))
    };
    let mut z0 = 0;
    while z0 < depth {
        let n = layers.min(depth - z0);
        let mut y0 = 0;
        while y0 < height {
            let m = rows.min(height - y0);
            let mut sent = false;
            texture_call(g, |c, dev| {
                let tight = d.stage(c, dev, z0..z0 + n, y0..y0 + m)?;
                c.push_upload(dev, call, d.sub_image(z0..z0 + n, y0..y0 + m), tight);
                sent = c.flush(dev, call).is_ok();
                Ok(())
            });
            if !sent {
                return;
            }
            y0 += m;
        }
        z0 += n;
    }
}

/// The ETC2 or EAC format `format` names in a compressed call, or
/// `GL_INVALID_ENUM`: any other value, and every value in an ES 2.0
/// context, which supports no compressed format
/// (`GL_NUM_COMPRESSED_TEXTURE_FORMATS` is 0 there).
fn compressed_format(c: &Context, format: GLenum) -> Result<&'static super::etc::Format, GLenum> {
    match c.gl.api() {
        state::Api::Es3 => super::etc::lookup(format).ok_or(GL_INVALID_ENUM),
        state::Api::Es2 => Err(GL_INVALID_ENUM),
    }
}

/// `image_size` when it is the byte count of `region` in `f` (ES 3.0.6
/// §3.8.6), else `GL_INVALID_VALUE`.
fn compressed_size(f: &super::etc::Format, region: Region, image_size: GLsizei) -> Result<usize, GLenum> {
    let [width, height, depth] = region.size;
    match f.image_bytes(width, height, depth) {
        Some(bytes) if image_size >= 0 && bytes == image_size as u64 => Ok(image_size as usize),
        _ => Err(GL_INVALID_VALUE),
    }
}

/// `glCompressedTexImage2D` and `glCompressedTexImage3D` once the target,
/// format, level, sizes and border have passed: the image of `region`
/// (its target, level and size) in face `face` of the texture bound to
/// `object`, of compressed format `f`. The executor gets an image of the
/// decoded format (`TexImage`), with the decoded texels when they fit a
/// call's staging, and in slabs after the call otherwise (`Step`). NULL
/// client data leaves the image without contents, as for
/// glTexImage2D.
fn compressed_image(
    c: &mut Context,
    dev: &mut impl Device,
    call: &'static str,
    f: &'static super::etc::Format,
    (object, face): (GLenum, usize),
    region: Region,
    (image_size, data): (GLsizei, *const u8),
) -> Result<Step, GLenum> {
    let image_size = compressed_size(f, region, image_size)?;
    let blocks = match compressed_source(c, data, image_size, region) {
        Ok(blocks) => blocks,
        Err(Ok(name)) => return Ok(Step::ReadBack(name)),
        Err(Err(error)) => return Err(error),
    };
    let [width, height, depth] = region.size;
    let level = region.level as usize;
    let (texture, names) = c.gl.bound_texture_and_names(object);
    // As for a sized image (`sized_tex_image`): an EGLImage source's other
    // images must keep a GLES 2.0 pair.
    if texture.is_any_source() && !texture.is_source(face, level) {
        return Err(c.gl.not_implemented(call, "an EGLImage source's image of a compressed format"));
    }
    if texture.exec.is_none() && !region.is_empty() && names.full() {
        return Err(GL_OUT_OF_MEMORY);
    }
    let data = !region.is_empty() && !matches!(blocks, Blocks::Client(p) if p.is_null());
    // Re-specification orphans a sibling and an image's source, as for
    // any other image.
    let orphan = texture.respecify(face, level);
    if let Some(handle) = texture.take_sibling() {
        c.gl.release_sibling(handle);
    }
    push_all(c, dev, call, orphan);
    let (texture, names) = c.gl.bound_texture_and_names(object);
    texture.images[face][level] = Some(Level::compressed_of(width, height, depth, f.internalformat));
    if texture.exec.is_none() && region.is_empty() {
        return Ok(Step::Done(None));
    }
    let mut commands = Vec::new();
    let exec = texture.ensure_exec(names, &mut commands);
    push_all(c, dev, call, commands);
    let image = |buffer, buffer_offset| {
        Command::TexImage(TexImage {
            texture: exec,
            target: region.target,
            level: region.level,
            internalformat: f.decoded,
            width,
            height,
            depth,
            format: f.format,
            type_: f.type_,
            buffer,
            buffer_offset,
        })
    };
    let decode = Decode { exec, region, format: f, blocks };
    if !data {
        c.push(dev, call, image(tex::NO_BUFFER, 0));
        return Ok(Step::Done(None));
    }
    if decode.decoded_bytes() > SLAB_BYTES {
        c.push(dev, call, image(tex::NO_BUFFER, 0));
        return Ok(Step::Done(Some(decode)));
    }
    let tight = decode.stage(c, dev, 0..depth as usize, 0..height as usize)?;
    c.push_upload(dev, call, image, tight);
    Ok(Step::Done(None))
}

/// `glCompressedTexSubImage2D` and `glCompressedTexSubImage3D` once the
/// target, format, level and signs have passed: `region` of `image`, an
/// image of the texture bound to `object`, from compressed data of
/// format `f` (ES 3.0.6 §3.8.6). The image must be of that format, and
/// the region whole blocks of it: offsets that are multiples of four,
/// and sizes too unless the region reaches the image's edge. The
/// executor gets the decoded texels (`TexSubImage`), in slabs after the
/// call when they do not fit its staging (`Step`).
fn compressed_sub_image(
    c: &mut Context,
    dev: &mut impl Device,
    call: &'static str,
    f: &'static super::etc::Format,
    (object, image): (GLenum, Level),
    region: Region,
    (image_size, data): (GLsizei, *const u8),
) -> Result<Step, GLenum> {
    if image.internalformat != f.internalformat {
        return Err(GL_INVALID_OPERATION);
    }
    let [x, y, z] = region.at;
    let [width, height, depth] = region.size;
    let past = |at: i32, size: i32, max: i32| i64::from(at) + i64::from(size) > i64::from(max);
    if past(x, width, image.width) || past(y, height, image.height) || past(z, depth, image.depth) {
        return Err(GL_INVALID_VALUE);
    }
    let edge = |at: i32, size: i32, max: i32| size % 4 == 0 || at + size == max;
    if x % 4 != 0 || y % 4 != 0 || !edge(x, width, image.width) || !edge(y, height, image.height) {
        return Err(GL_INVALID_OPERATION);
    }
    let image_size = compressed_size(f, region, image_size)?;
    let blocks = match compressed_source(c, data, image_size, region) {
        Ok(blocks) => blocks,
        Err(Ok(name)) => return Ok(Step::ReadBack(name)),
        Err(Err(error)) => return Err(error),
    };
    if region.is_empty() {
        return Ok(Step::Done(None));
    }
    // GLES leaves a NULL source undefined; the driver never reads through
    // one (a Kandelo choice, as glTexSubImage2D's).
    if matches!(blocks, Blocks::Client(p) if p.is_null()) {
        return Err(GL_INVALID_VALUE);
    }
    let exec = c.gl.bound_texture(object).exec.expect("an image with texels has an executor texture");
    let decode = Decode { exec, region, format: f, blocks };
    if decode.decoded_bytes() > SLAB_BYTES {
        return Ok(Step::Done(Some(decode)));
    }
    let (layers, rows) = (0..depth as usize, 0..height as usize);
    let tight = decode.stage(c, dev, layers.clone(), rows.clone())?;
    c.push_upload(dev, call, decode.sub_image(layers, rows), tight);
    Ok(Step::Done(None))
}

/// `glCompressedTexImage2D` (ES 3.0.6 §3.8.6) of a 2D image or a cube
/// map face, in one of the ETC2 and EAC formats (`etc`), which the
/// executor holds decoded; from client memory or a pixel unpack buffer.
/// An ES 2.0 context supports no compressed format: `GL_INVALID_ENUM`.
///
/// # Safety
/// `data` is NULL, an offset into the bound pixel unpack buffer, or
/// readable for `image_size` bytes.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    image_size: GLsizei,
    data: *const u8,
) {
    const CALL: &str = "glCompressedTexImage2D";
    compressed_call(g, CALL, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        let f = compressed_format(c, internalformat)?;
        check_image_size(object, level, width, height)?;
        if border != 0 || (object == GL_TEXTURE_CUBE_MAP && width != height) {
            return Err(GL_INVALID_VALUE);
        }
        // As for glTexImage2D (ES 3.0.6 §3.8.4).
        if c.gl.bound_texture(object).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        let region = Region { target, level, at: [0; 3], size: [width, height, 1] };
        compressed_image(c, dev, CALL, f, (object, face), region, (image_size, data))
    });
}

/// `glCompressedTexSubImage2D` (ES 3.0.6 §3.8.6; `compressed_sub_image`).
///
/// # Safety
/// As `compressed_tex_image_2d`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_sub_image_2d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    image_size: GLsizei,
    data: *const u8,
) {
    const CALL: &str = "glCompressedTexSubImage2D";
    compressed_call(g, CALL, |c, dev| {
        let (object, face) = image_target(target).ok_or(GL_INVALID_ENUM)?;
        let f = compressed_format(c, format)?;
        max_size(object, level)?;
        if xoffset < 0 || yoffset < 0 || width < 0 || height < 0 {
            return Err(GL_INVALID_VALUE);
        }
        let image = c.gl.bound_texture(object).level(face, level as usize).ok_or(GL_INVALID_OPERATION)?;
        let region = Region { target, level, at: [xoffset, yoffset, 0], size: [width, height, 1] };
        compressed_sub_image(c, dev, CALL, f, (object, image), region, (image_size, data))
    });
}

/// The ETC2 or EAC format of a compressed 3D call on `target`, a 3D or
/// 2D array target: those formats are 2D, array and cube map formats
/// only, so a 3D texture's is `GL_INVALID_OPERATION` (ES 3.0.6 §3.8.6).
fn compressed_volume_format(
    c: &Context,
    target: GLenum,
    format: GLenum,
) -> Result<&'static super::etc::Format, GLenum> {
    if !is_volume_target(target) {
        return Err(GL_INVALID_ENUM);
    }
    let f = compressed_format(c, format)?;
    if target == es3::GL_TEXTURE_3D {
        return Err(GL_INVALID_OPERATION);
    }
    Ok(f)
}

/// `glCompressedTexImage3D` (ES 3.0.6 §3.8.6) of a 2D array image, as
/// `glCompressedTexImage2D` specifies a 2D one (`compressed_image`). An
/// ES 2.0 context has no such call: `GL_INVALID_OPERATION`.
///
/// # Safety
/// As `compressed_tex_image_2d`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    border: GLint,
    image_size: GLsizei,
    data: *const u8,
) {
    const CALL: &str = "glCompressedTexImage3D";
    compressed_call(g, CALL, |c, dev| {
        if !require_es3(c) {
            return Ok(Step::Done(None));
        }
        let f = compressed_volume_format(c, target, internalformat)?;
        let (max, layers) = volume_limits(target, level)?;
        let sizes_ok = (0..=max).contains(&width) && (0..=max).contains(&height) && (0..=layers).contains(&depth);
        if !sizes_ok || border != 0 {
            return Err(GL_INVALID_VALUE);
        }
        if c.gl.bound_texture(target).immutable() {
            return Err(GL_INVALID_OPERATION);
        }
        let region = Region { target, level, at: [0; 3], size: [width, height, depth] };
        compressed_image(c, dev, CALL, f, (target, 0), region, (image_size, data))
    });
}

/// `glCompressedTexSubImage3D` (ES 3.0.6 §3.8.6) into a 2D array image
/// (`compressed_sub_image`): any layers, in whole blocks of each. An ES
/// 2.0 context has no such call: `GL_INVALID_OPERATION`.
///
/// # Safety
/// As `compressed_tex_image_2d`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn compressed_tex_sub_image_3d(
    g: &mut impl Gpu,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    zoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    depth: GLsizei,
    format: GLenum,
    image_size: GLsizei,
    data: *const u8,
) {
    const CALL: &str = "glCompressedTexSubImage3D";
    compressed_call(g, CALL, |c, dev| {
        if !require_es3(c) {
            return Ok(Step::Done(None));
        }
        let f = compressed_volume_format(c, target, format)?;
        volume_limits(target, level)?;
        if [xoffset, yoffset, zoffset, width, height, depth].iter().any(|&v| v < 0) {
            return Err(GL_INVALID_VALUE);
        }
        let image = c.gl.bound_texture(target).level(0, level as usize).ok_or(GL_INVALID_OPERATION)?;
        let region = Region { target, level, at: [xoffset, yoffset, zoffset], size: [width, height, depth] };
        compressed_sub_image(c, dev, CALL, f, (target, image), region, (image_size, data))
    });
}

/// The texture target `glTexParameter*`, `glGetTexParameter*` and
/// `glGenerateMipmap` take (§3.7.4, §3.7.11, §6.1.3), with ES 3.0's 3D and
/// 2D array targets in an ES 3.0 context (ES 3.0.6 §3.8.7), and
/// `GL_TEXTURE_EXTERNAL_OES` (GL_OES_EGL_image_external changes to §6.1.3),
/// which `glGenerateMipmap` refuses itself.
fn object_target(c: &Context, target: GLenum) -> Result<GLenum, GLenum> {
    match target {
        GL_TEXTURE_2D | GL_TEXTURE_CUBE_MAP | GL_TEXTURE_EXTERNAL_OES => Ok(target),
        t if is_volume_target(t) && c.gl.api() == state::Api::Es3 => Ok(target),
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

/// The value a `glTexParameter*` call passes, as the call typed it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ParamValue {
    Int(GLint),
    Float(GLfloat),
}

impl ParamValue {
    /// As an enum: an integer, or a float that is one exactly. A float
    /// that is not names no legal value.
    pub(crate) fn enumerant(self) -> Option<GLenum> {
        match self {
            ParamValue::Int(v) => u32::try_from(v).ok(),
            // `as` saturates and maps NaN to 0, so only an integral value
            // survives the round trip.
            ParamValue::Float(f) => (f == (f as i64) as f32).then(|| f as i64).and_then(|v| u32::try_from(v).ok()),
        }
    }

    /// As an integer parameter: a float rounds to the nearest integer
    /// (ES 3.0.6 §2.3.1's conversion), saturating.
    fn integer(self) -> i32 {
        match self {
            ParamValue::Int(v) => v,
            ParamValue::Float(f) => state::round_to_int(f),
        }
    }

    /// As a floating-point parameter.
    pub(crate) fn float(self) -> f32 {
        match self {
            ParamValue::Int(v) => v as f32,
            ParamValue::Float(f) => f,
        }
    }
}

/// ES 3.0.6 §3.8.7's checks of an OpenGL ES 3.0 parameter's value, and
/// the parameter set: `GL_INVALID_ENUM` for a value of an enum parameter
/// outside Table 3.16's, `GL_INVALID_VALUE` for a negative base or
/// maximum level, and `GL_INVALID_ENUM` if `pname` is not one of ES
/// 3.0's parameters.
fn set_es3_param(p: &mut Es3Params, pname: GLenum, value: ParamValue) -> Result<(), GLenum> {
    let enumerant = |valid: &[GLenum]| value.enumerant().filter(|v| valid.contains(v)).ok_or(GL_INVALID_ENUM);
    let swizzle = [es3::GL_RED, es3::GL_GREEN, es3::GL_BLUE, GL_ALPHA, GL_ZERO, GL_ONE];
    let level = || Some(value.integer()).filter(|&v| v >= 0).ok_or(GL_INVALID_VALUE);
    match pname {
        es3::GL_TEXTURE_SWIZZLE_R..=es3::GL_TEXTURE_SWIZZLE_A => {
            p.swizzle[(pname - es3::GL_TEXTURE_SWIZZLE_R) as usize] = enumerant(&swizzle)?
        }
        es3::GL_TEXTURE_MIN_LOD => p.min_lod = value.float(),
        es3::GL_TEXTURE_MAX_LOD => p.max_lod = value.float(),
        es3::GL_TEXTURE_BASE_LEVEL => p.base_level = level()?,
        es3::GL_TEXTURE_MAX_LEVEL => p.max_level = level()?,
        es3::GL_TEXTURE_COMPARE_MODE => p.compare_mode = enumerant(&[GL_NONE, es3::GL_COMPARE_REF_TO_TEXTURE])?,
        es3::GL_TEXTURE_COMPARE_FUNC => p.compare_func = enumerant(&state::COMPARE_FUNCS)?,
        es3::GL_TEXTURE_WRAP_R => p.wrap_r = enumerant(&[GL_REPEAT, GL_CLAMP_TO_EDGE, GL_MIRRORED_REPEAT])?,
        _ => return Err(GL_INVALID_ENUM),
    }
    Ok(())
}

/// `glTexParameter{if}[v]` (§3.7.4; ES 3.0.6 §3.8.7).
fn tex_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum, value: ParamValue) {
    const CALL: &str = "glTexParameter";
    texture_call(g, |c, dev| {
        let target = object_target(c, target)?;
        let es3 = c.gl.api() == state::Api::Es3;
        if c.gl.bound_texture(target).param(pname).is_none() {
            // ES 3.0's parameters, every one of Table 3.16's beside GLES
            // 2.0's four, so any other is GL_INVALID_ENUM in both APIs.
            if !es3 || es3_param(&ES3_INITIAL, pname).is_none() {
                return Err(GL_INVALID_ENUM);
            }
            // GL_OES_EGL_image_external gives an external texture none of
            // ES 3.0's parameters; what it should do with them is not
            // modeled.
            if target == GL_TEXTURE_EXTERNAL_OES {
                return Err(c.gl.not_implemented(CALL, "OpenGL ES 3.0 parameters of an external texture"));
            }
            let texture = c.gl.bound_texture_mut(target);
            let mut es3 = texture.es3;
            set_es3_param(&mut es3, pname, value)?;
            // An EGLImage's source and siblings share one WebGL texture
            // object, whose level range would be every holder's, and a
            // sibling samples through a sampler object, which has none
            // (WebGL 2.0 §3.7.15).
            let ranged = (es3.base_level, es3.max_level) != (ES3_INITIAL.base_level, ES3_INITIAL.max_level);
            if ranged && (texture.is_sibling() || texture.is_any_source()) {
                let case = "GL_TEXTURE_BASE_LEVEL or GL_TEXTURE_MAX_LEVEL of an EGLImage source or sibling";
                return Err(c.gl.not_implemented(CALL, case));
            }
            // A GL-object image's sibling samples through a sampler whose
            // maximum level of detail stays 0, which keeps it on the
            // image's level of a shared texture that may have others; a
            // range of its own would undo that.
            if lod_range(&es3) && texture.gl_sibling.is_some() {
                let case = "GL_TEXTURE_MIN_LOD or GL_TEXTURE_MAX_LOD of a GL-object EGLImage's sibling";
                return Err(c.gl.not_implemented(CALL, case));
            }
            let texture = c.gl.bound_texture_mut(target);
            texture.es3 = es3;
            let mut commands = Vec::new();
            texture.sync_params(&mut commands);
            push_all(c, dev, CALL, commands);
            return Ok(());
        }
        let value = value.enumerant().ok_or(GL_INVALID_ENUM)?;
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
    tex_parameter(g, target, pname, ParamValue::Int(param));
}

/// `glTexParameterf` and `glTexParameterfv`.
pub fn tex_parameter_f(g: &mut impl Gpu, target: GLenum, pname: GLenum, param: GLfloat) {
    tex_parameter(g, target, pname, ParamValue::Float(param));
}

/// The value of OpenGL ES 3.0 parameter `pname` in `p`, or `None` if it
/// is not one.
fn es3_param(p: &Es3Params, pname: GLenum) -> Option<state::Value> {
    let int = state::Value::int;
    let float = state::Value::float;
    Some(match pname {
        es3::GL_TEXTURE_SWIZZLE_R..=es3::GL_TEXTURE_SWIZZLE_A => {
            int(p.swizzle[(pname - es3::GL_TEXTURE_SWIZZLE_R) as usize] as i32)
        }
        es3::GL_TEXTURE_MIN_LOD => float(p.min_lod),
        es3::GL_TEXTURE_MAX_LOD => float(p.max_lod),
        es3::GL_TEXTURE_BASE_LEVEL => int(p.base_level),
        es3::GL_TEXTURE_MAX_LEVEL => int(p.max_level),
        es3::GL_TEXTURE_COMPARE_MODE => int(p.compare_mode as i32),
        es3::GL_TEXTURE_COMPARE_FUNC => int(p.compare_func as i32),
        es3::GL_TEXTURE_WRAP_R => int(p.wrap_r as i32),
        _ => return None,
    })
}

/// `glGetTexParameter{if}v` (§6.1.3; ES 3.0.6 §6.1.3): the bound
/// texture's parameter, or `None` after recording `GL_INVALID_ENUM`.
pub fn get_tex_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<state::Value> {
    with_context(g, |c, _| {
        let Ok(target) = object_target(c, target) else {
            c.gl.set_error(GL_INVALID_ENUM);
            return None;
        };
        let texture = c.gl.bound_texture(target);
        let int = |v: i32| Some(state::Value::int(v));
        let es3 = c.gl.api() == state::Api::Es3;
        let value = match pname {
            // GL_OES_EGL_image_external's REQUIRED_TEXTURE_IMAGE_UNITS_OES:
            // an external texture here is one RGBA plane, one unit, as
            // every other target's is.
            GL_REQUIRED_TEXTURE_IMAGE_UNITS_OES => int(1),
            // ES 3.0.6 §3.8.4: set by glTexStorage2D and glTexStorage3D.
            es3::GL_TEXTURE_IMMUTABLE_FORMAT if es3 => int(texture.immutable() as i32),
            es3::GL_TEXTURE_IMMUTABLE_LEVELS if es3 => int(texture.immutable_levels.unwrap_or(0)),
            _ if es3 && es3_param(&ES3_INITIAL, pname).is_some() => es3_param(texture.es3(), pname),
            _ => texture.param(pname).map(|v| state::Value::int(v as i32)),
        };
        if value.is_none() {
            c.gl.set_error(GL_INVALID_ENUM);
        }
        value
    })
    .flatten()
}

/// `glGenerateMipmap` (§3.7.11).
pub fn generate_mipmap_target(g: &mut impl Gpu, target: GLenum) {
    const CALL: &str = "glGenerateMipmap";
    texture_call(g, |c, dev| {
        let target = object_target(c, target)?;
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
        // ES 3.0.6 §3.8.11 generates from the level_base image
        // (`Texture::level_range`); one with no texels has no levels to
        // generate. With `GL_OES_texture_npot` its sizes need not be
        // powers of two; the levels are floor(size / 2^i), down to 1 x 1.
        let base = texture.base_image(0).ok_or(GL_INVALID_OPERATION)?;
        // ES 3.0.6 §3.8.11: never from a compressed image.
        if base.compressed().is_some() || !has_texels(&base) {
            return Err(GL_INVALID_OPERATION);
        }
        // ES 3.0.6 §3.8.11: a sized base must be color-renderable and
        // texture-filterable (Table 3.13). `GL_EXT_color_buffer_float`
        // makes R16F, RG16F and RGBA16F color-renderable; RGB16F is not
        // (`framebuffer::sized_renderable`).
        if let Some(sized) = base.sized() {
            let half = matches!(sized.internalformat, tex::R16F | tex::RG16F | tex::RGBA16F);
            if !sized.filterable || !(sized.color_renderable || half) {
                return Err(GL_INVALID_OPERATION);
            }
        }
        // ES 3.0.6 §3.8.11: levels level_base + 1 through q (§3.8.10.4,
        // `Texture::last_level`) are replaced. A 3D texture's depth halves
        // with its width and height, and its levels follow the largest of
        // the three; a 2D array's levels keep its layer count. A mutable
        // texture whose level_base is past its level_max has none to
        // replace, and WebGL 2 is not asked.
        let is_3d = target == es3::GL_TEXTURE_3D;
        let base_level = texture.level_range().0;
        let q = texture.last_level(&base);
        if q <= base_level {
            return Ok(());
        }
        // An image's source that was not complete is orphaned (KHR_gl_image
        // issue 5): it keeps its images in fresh storage, and the image
        // keeps the old one. A complete one is not (issue 4).
        let orphan = if texture.complete_for_filter() { Vec::new() } else { texture.orphan_source(None) };
        for face in 0..texture.faces() {
            let base = texture.image(face, base_level).expect("cube complete");
            for level in base_level + 1..=q {
                let i = level - base_level;
                let (width, height) = ((base.width >> i).max(1), (base.height >> i).max(1));
                let depth = if is_3d { (base.depth >> i).max(1) } else { base.depth };
                texture.images[face][level] = Some(Level { width, height, depth, ..base });
            }
        }
        // Writes held for the replaced images go with them.
        texture.held.retain(|h| !(base_level + 1..=q).contains(&h.level()));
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
            if let Err(error) = sibling_allowed(c, target, call, false) {
                return c.gl.set_error(error);
            }
            let (texture, names) = c.gl.bound_texture_and_names(target);
            if texture.exec.is_none() && names.full() {
                return c.gl.set_error(GL_OUT_OF_MEMORY);
            }
            let exec = texture.ensure_exec(names, &mut commands);
            let level0 = Level::of_pair(img.width, img.height, format, tex::UNSIGNED_BYTE);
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
    // A case the model does not cover (`sibling_allowed`) ends the process
    // once the lock is released, as `with_context` ends a GL call.
    if let Some(what) = super::call(g, |drv, _| drv.context_mut(r).and_then(|c| c.gl.take_unmodeled_case())) {
        crate::not_implemented(&what);
    }
}

/// Whether the texture bound to `target` may become an EGLImage sibling:
/// not an immutable one, whose images ES 3.0.6 §3.8.4 never lets be
/// specified again (`GL_INVALID_OPERATION`), and not one with a level
/// range, which its sampler object could not hold (WebGL 2.0 §3.7.15), a
/// case that ends the process (`State::not_implemented`).
///
/// The sibling of a GL object's image (`gl_image`) has no level of detail
/// range of its own either: its sampler's maximum stays 0 (`tex_parameter`).
fn sibling_allowed(c: &mut Context, target: GLenum, call: &'static str, gl_image: bool) -> Result<(), GLenum> {
    let texture = c.gl.bound_texture(target);
    if texture.immutable() {
        return Err(GL_INVALID_OPERATION);
    }
    if texture.has_level_range() {
        let case = "an EGLImage sibling with GL_TEXTURE_BASE_LEVEL or GL_TEXTURE_MAX_LEVEL";
        return Err(c.gl.not_implemented(call, case));
    }
    if gl_image && lod_range(&texture.es3) {
        return Err(c.gl.not_implemented(call, "a GL-object EGLImage's sibling with GL_TEXTURE_MIN_LOD or _MAX_LOD"));
    }
    Ok(())
}

/// Whether `p`'s minimum or maximum level of detail differs from the
/// initial -1000 and 1000.
fn lod_range(p: &Es3Params) -> bool {
    (p.min_lod.to_bits(), p.max_lod.to_bits()) != (ES3_INITIAL.min_lod.to_bits(), ES3_INITIAL.max_lod.to_bits())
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
        if let Err(error) = sibling_allowed(c, target, call, true) {
            return c.gl.set_error(error);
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
        let old = texture.become_gl_sibling(Level::of_pair(gl.desc.width, gl.desc.height, format, type_), image);
        commands.push(Command::TextureFromImage { texture: exec, image: name });
        old
    };
    if let Some(old) = old {
        c.gl.release_sibling(old);
    }
    push_all(c, dev, call, commands);
    drv.settle_siblings(dev, r);
}
