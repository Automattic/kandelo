//! The GL objects each kgpu context holds, and the state its work applies to
//! the GL context all of them share.

use alloc::rc::Rc;
use alloc::vec::Vec;

use kgpu_stream::{DrawState, draw};

use super::consts::*;
use super::gl::{self, Source};
use super::held::{Current, FIXED_WORDS, Held, switch};
use super::table::Table;
use crate::backend::Twin;

/// The texture a color renderbuffer format's storage moves into: its internal
/// format, format and type in WebGL 2's spelling, as
/// `kgpu_stream::img::texture_pair` and `tex::internal_format` give them. Red,
/// red-green and half-float ones are sized, so the texture keeps the
/// renderbuffer's format exactly and one blit copies it. Depth and stencil
/// formats have none.
pub fn renderbuffer_texture(format: u32) -> Option<(u32, u32, u32)> {
    Some(match format {
        RGBA8 => (RGBA, RGBA, UNSIGNED_BYTE),
        RGB8 => (RGB, RGB, UNSIGNED_BYTE),
        RGBA4 => (RGBA, RGBA, UNSIGNED_SHORT_4_4_4_4),
        RGB5_A1 => (RGBA, RGBA, UNSIGNED_SHORT_5_5_5_1),
        RGB565 => (RGB, RGB, UNSIGNED_SHORT_5_6_5),
        R8 => (R8, RED, UNSIGNED_BYTE),
        RG8 => (RG8, RG, UNSIGNED_BYTE),
        R16F => (R16F, RED, HALF_FLOAT),
        RG16F => (RG16F, RG, HALF_FLOAT),
        RGBA16F => (RGBA16F, RGBA, HALF_FLOAT),
        _ => return None,
    })
}

/// A texture parameter's value as the executor set it, by the integer or the
/// float call, which sets it again.
#[derive(Clone, Copy)]
pub enum Param {
    Int(i32),
    Float(f32),
}

pub fn param_of(params: &[(u32, Param)], pname: u32, or: i32) -> i32 {
    params.iter().find(|p| p.0 == pname).map_or(or, |p| match p.1 {
        Param::Int(v) => v,
        Param::Float(v) => v as i32,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Texture,
    Renderbuffer,
}

/// A WebGL object that EGLImages of GL objects share: held by each image, its
/// source and every sibling, and deleted when the last lets go (`unref`).
pub struct Shared {
    pub object: u32,
    pub kind: ShareKind,
}

/// What an image's storage is: image (`face`, `level`) of a texture, or the
/// whole renderbuffer.
#[derive(Clone)]
pub struct ImageStorage {
    pub shared: Rc<Shared>,
    pub face: u32,
    pub level: i32,
}

/// An `ImageStorage` named for one call, held by nobody.
#[derive(Clone, Copy)]
pub struct ImageRef {
    pub object: u32,
    pub kind: ShareKind,
    pub face: u32,
    pub level: i32,
}

pub struct Texture {
    pub object: u32,
    pub target: u32,
    /// The parameters the executor set, so a sibling's sampler, or the fresh
    /// texture an orphaned sibling gets, starts with them.
    pub params: Vec<(u32, Param)>,
    /// Of an EGLImage sibling: the sampler that holds this texture's own
    /// parameters, since `object` is storage others sample too.
    pub sampler: Option<u32>,
    /// `object` is the storage of an EGLImage of a GL object: this texture is
    /// the image's source or, with a `sampler`, a sibling of it. A `sampler`
    /// alone makes it a BO's sibling, whose storage is the device's.
    pub shared: Option<Rc<Shared>>,
}

/// The storage a renderbuffer that is an EGLImage sibling attaches.
pub enum Sibling {
    Bo(u32),
    Image(ImageStorage),
}

#[derive(Default)]
pub struct Renderbuffer {
    /// 0 while it is a sibling, whose storage is elsewhere: its own object is
    /// let go then, and made again when it is re-specified.
    pub object: u32,
    pub sibling: Option<Sibling>,
    /// `object` is an image's source storage (a depth or stencil one; a color
    /// one moves into a texture).
    pub shared: Option<Rc<Shared>>,
}

/// A window surface: its color is the frame BO's texture, its depth and
/// stencil the device's storage for the anchor, neither owned by the surface.
/// A multisampled window draws into the device's color samples for the anchor
/// instead, and `resolved` is its framebuffer of the BO's texture alone, which
/// a resolve writes and reads and copies read (0: none). `samples` is the
/// renderbuffer object of those color samples and its format (0: none).
pub struct Window {
    pub color: Option<u32>,
    pub width: i32,
    pub height: i32,
    pub resolved: u32,
    pub samples: (u32, u32),
}

pub struct Surface {
    pub framebuffer: u32,
    pub renderbuffer: u32,
    /// The depth or depth-stencil renderbuffer, if the config has one.
    pub depth_stencil: u32,
    pub window: Option<Window>,
}

pub struct Program {
    pub object: u32,
    /// Each uniform the guest driver names by its location, resolved once at
    /// creation (0: inactive).
    pub uniforms: Table<u32>,
}

/// What a texture unit holds: a texture name of a target, or 0 for the black
/// texture of that target and sampler kind (`texture_bind_black`'s).
#[derive(Clone, Copy)]
pub struct Unit {
    pub target: u32,
    pub texture: u32,
    pub black: u32,
}

/// One kgpu context's GL state, as `kgpu_stream::StateBlock` documents a new
/// context's: GL's initial values, with the viewport and scissor box empty
/// until the guest driver sets them from the first surface it binds.
pub struct Context {
    pub surfaces: Table<Surface>,
    pub textures: Table<Texture>,
    /// Each kgpu buffer's twins, by `Twin`.
    pub buffers: Table<[u32; 2]>,
    pub renderbuffers: Table<Renderbuffer>,
    pub framebuffers: Table<u32>,
    pub programs: Table<Program>,
    pub samplers: Table<u32>,
    /// Its occlusion query segments' WebGL queries, by the executor's segment
    /// name.
    pub queries: Table<u32>,
    pub vertex_array: u32,
    pub current: Current,
    /// The arrays its vertex array object has enabled, by bit.
    pub enabled: u32,
    /// The program its draws run, or 0.
    pub program: u32,
    /// The bound surface, or 0.
    pub bound: u32,
    /// The bound framebuffer object, or 0, which then is the target instead.
    pub bound_framebuffer: u32,
    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub scissor_test: bool,
    pub dither: bool,
    pub color_mask: [bool; 4],
    pub depth_mask: bool,
    /// Front, back: a clear's masks.
    pub stencil_mask: [u32; 2],
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub clear_stencil: i32,
    /// The draw-time state its draws apply.
    pub draw: DrawState,
    pub units: Table<Unit>,
    /// The sampler each unit samples with, where the guest driver bound one; a
    /// unit not here samples with its texture's own parameters.
    pub unit_samplers: Table<u32>,
}

impl Context {
    pub fn new(vertex_array: u32) -> Self {
        Context {
            surfaces: Table::new(),
            textures: Table::new(),
            buffers: Table::new(),
            renderbuffers: Table::new(),
            framebuffers: Table::new(),
            programs: Table::new(),
            samplers: Table::new(),
            queries: Table::new(),
            vertex_array,
            current: Current::INITIAL,
            enabled: 0,
            program: 0,
            bound: 0,
            bound_framebuffer: 0,
            viewport: [0; 4],
            scissor: [0; 4],
            scissor_test: false,
            dither: true,
            color_mask: [true; 4],
            depth_mask: true,
            stencil_mask: [u32::MAX; 2],
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            draw: DrawState::INITIAL,
            units: Table::new(),
            unit_samplers: Table::new(),
        }
    }

    pub fn twin(&self, buffer: u32, twin: Twin) -> Result<u32, i32> {
        match self.buffers.get(buffer).map_or(0, |twins| twins[twin as usize]) {
            0 => Err(ENOENT),
            object => Ok(object),
        }
    }

    /// The framebuffer of framebuffer object `name`, or of the bound surface
    /// for 0.
    pub fn framebuffer(&self, name: u32) -> Result<u32, i32> {
        let found = if name == 0 {
            self.surfaces.get(self.bound).map(|s| s.framebuffer)
        } else {
            self.framebuffers.get(name).copied()
        };
        found.ok_or(ENOENT)
    }

    /// Bind the target of clears and draws: the bound framebuffer object, else
    /// the bound surface.
    pub fn bind_target(&self, held: &mut Held) -> Result<(), i32> {
        held.bind_framebuffer(FRAMEBUFFER, self.framebuffer(self.bound_framebuffer)?);
        Ok(())
    }

    /// Bind the target for a read or copy of its color: as `bind_target`, but a
    /// multisampled window's resolved frame in place of its samples, which
    /// WebGL 2 never reads or copies from. The guest driver resolves the
    /// samples into the frame first (EGL 1.5 §3.4).
    pub fn bind_read_target(&self, held: &mut Held) -> Result<(), i32> {
        let window = self.surfaces.get(self.bound).and_then(|s| s.window.as_ref());
        match window {
            Some(w) if self.bound_framebuffer == 0 && w.resolved != 0 => {
                held.bind_framebuffer(FRAMEBUFFER, w.resolved);
                Ok(())
            }
            _ => self.bind_target(held),
        }
    }

    pub fn apply_scissor(&self) {
        switch(SCISSOR_TEST, self.scissor_test);
        let [x, y, w, h] = self.scissor;
        gl::scissor(x, y, w, h);
    }

    pub fn apply_masks(&self) {
        switch(DITHER, self.dither);
        let [r, g, b, a] = self.color_mask.map(u32::from);
        gl::colorMask(r, g, b, a);
        gl::depthMask(u32::from(self.depth_mask));
    }

    pub fn apply_viewport(&self) {
        let [x, y, w, h] = self.viewport;
        gl::viewport(x, y, w, h);
    }

    /// Bind the context's target for a clear, under the state every clear
    /// obeys: the scissor, the write masks and dither.
    pub fn bind_clear_target(&self, held: &mut Held) -> Result<(), i32> {
        self.bind_target(held)?;
        held.fixed = None;
        self.apply_scissor();
        self.apply_masks();
        gl::stencilMaskSeparate(FRONT, self.stencil_mask[0]);
        gl::stencilMaskSeparate(BACK, self.stencil_mask[1]);
        self.apply_viewport();
        Ok(())
    }

    /// The fixed-function state a draw applies, as words: compared so, floats
    /// by their bits, NaN and the infinities are values like any other.
    pub fn fixed_words(&self) -> [u32; FIXED_WORDS] {
        let mut words = [0; FIXED_WORDS];
        let (own, draw) = words.split_at_mut(14);
        own[..4].copy_from_slice(&self.viewport.map(|v| v as u32));
        own[4..8].copy_from_slice(&self.scissor.map(|v| v as u32));
        own[8] = u32::from(self.scissor_test);
        own[9] = u32::from(self.dither);
        own[10..].copy_from_slice(&self.color_mask.map(u32::from));
        // The color mask's four bits leave the depth mask the last word.
        own[13] |= u32::from(self.depth_mask) << 1;
        draw.copy_from_slice(&self.draw.to_words());
        words
    }

    pub fn apply_fixed(&self) {
        let d = &self.draw;
        self.apply_viewport();
        self.apply_scissor();
        self.apply_masks();
        for (flag, cap) in [
            (draw::FLAG_BLEND, BLEND),
            (draw::FLAG_DEPTH_TEST, DEPTH_TEST),
            (draw::FLAG_STENCIL_TEST, STENCIL_TEST),
            (draw::FLAG_CULL_FACE, CULL_FACE),
            (draw::FLAG_POLYGON_OFFSET_FILL, POLYGON_OFFSET_FILL),
            (draw::FLAG_SAMPLE_ALPHA_TO_COVERAGE, SAMPLE_ALPHA_TO_COVERAGE),
            (draw::FLAG_SAMPLE_COVERAGE, SAMPLE_COVERAGE),
        ] {
            switch(cap, d.flags & flag != 0);
        }
        gl::blendEquationSeparate(d.blend_equation[0], d.blend_equation[1]);
        let [src_rgb, dst_rgb, src_alpha, dst_alpha] = d.blend_func;
        gl::blendFuncSeparate(src_rgb, dst_rgb, src_alpha, dst_alpha);
        let [r, g, b, a] = d.blend_color;
        gl::blendColor(r, g, b, a);
        gl::depthFunc(d.depth_func);
        gl::depthRange(d.depth_range[0], d.depth_range[1]);
        for (face, [func, fail, zfail, zpass]) in [(FRONT, d.stencil_ops[0]), (BACK, d.stencil_ops[1])] {
            gl::stencilFuncSeparate(face, func, d.stencil_ref, d.stencil_value_mask);
            gl::stencilOpSeparate(face, fail, zfail, zpass);
        }
        // A draw writes stencil through its own writemask, one for both faces
        // as WebGL requires; a clear applies the clear-time masks.
        gl::stencilMask(d.stencil_writemask);
        gl::cullFace(d.cull_face);
        gl::frontFace(d.front_face);
        gl::polygonOffset(d.polygon_offset[0], d.polygon_offset[1]);
        gl::sampleCoverage(d.sample_coverage_value, u32::from(d.flags & draw::FLAG_SAMPLE_COVERAGE_INVERT != 0));
        gl::lineWidth(d.line_width);
    }
}

/// The black textures a unit samples in place of an incomplete one, by target
/// and sampler kind (`kgpu_stream::uni::SampleKind`), shared by every context.
pub type BlackTextures = Vec<((u32, u32), u32)>;

/// (0, 0, 0, 1) of normalized, signed or unsigned integer components, or a
/// depth of 0 compared with NEVER, which a shadow sampler reads as 0. The
/// executor chose which. 0 if WebGL gives no texture.
pub fn black_texture(black: &mut BlackTextures, held: &mut Held, target: u32, kind: u32) -> u32 {
    if let Some((_, texture)) = black.iter().find(|b| b.0 == (target, kind)) {
        return *texture;
    }
    let (internalformat, format, type_, pixel): (u32, u32, u32, &[u8]) = match kind {
        0 => (RGBA, RGBA, UNSIGNED_BYTE, &[0, 0, 0, 255]),
        1 => (RGBA8I, RGBA_INTEGER, BYTE, &[0, 0, 0, 1]),
        2 => (RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE, &[0, 0, 0, 1]),
        3 => (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT, &[0, 0]),
        _ => return 0,
    };
    let texture = gl::createTexture();
    if texture == 0 {
        return 0;
    }
    held.bind_texture(target, texture);
    gl::pixelStorei(UNPACK_ALIGNMENT, 1);
    // The bytes are this module's own, which an upload never refuses.
    let src = Source::Bytes(pixel);
    if matches!(target, TEXTURE_3D | TEXTURE_2D_ARRAY) {
        let _ = gl::tex_image_3d(target, 0, internalformat, [1, 1, 1], format, type_, src);
    } else {
        let cube = TEXTURE_CUBE_MAP_POSITIVE_X..TEXTURE_CUBE_MAP_POSITIVE_X + 6;
        for face in if target == TEXTURE_CUBE_MAP { cube } else { target..target + 1 } {
            let _ = gl::tex_image_2d(face, 0, internalformat, 1, 1, format, type_, src);
        }
    }
    // Integer and depth images are complete only with NEAREST filters (ES
    // 3.0.6 §3.8.13).
    gl::texParameteri(target, TEXTURE_MIN_FILTER, NEAREST as i32);
    gl::texParameteri(target, TEXTURE_MAG_FILTER, NEAREST as i32);
    if format == DEPTH_COMPONENT {
        gl::texParameteri(target, TEXTURE_COMPARE_MODE, COMPARE_REF_TO_TEXTURE as i32);
        gl::texParameteri(target, TEXTURE_COMPARE_FUNC, NEVER as i32);
    }
    black.push(((target, kind), texture));
    texture
}

/// One holder of shared image storage lets go; the last deletes it.
pub fn unref(held: &mut Held, shared: Rc<Shared>) {
    if let Some(last) = Rc::into_inner(shared) {
        match last.kind {
            ShareKind::Texture => held.delete_texture(last.object),
            ShareKind::Renderbuffer => held.delete_renderbuffer(last.object),
        }
    }
}

impl ImageStorage {
    pub fn named(&self) -> ImageRef {
        ImageRef { object: self.shared.object, kind: self.shared.kind, face: self.face, level: self.level }
    }
}

impl Texture {
    /// Set its parameters on its texture object, bound to its target.
    pub fn apply_params(&self) {
        for &(pname, value) in &self.params {
            match value {
                Param::Int(v) => gl::texParameteri(self.target, pname, v),
                Param::Float(v) => gl::texParameterf(self.target, pname, v),
            }
        }
    }

    /// A sampler with its parameters so far, which OES_EGL_image keeps when it
    /// becomes a sibling, but those WebGL 2 keeps in the texture object alone
    /// (WebGL 2.0 §3.7.15: a sampler object has no level range). Its own
    /// texture object is let go then, and the guest driver refuses a level
    /// range on a sibling.
    pub fn sampler_of_params(&self) -> Result<u32, i32> {
        let sampler = gl::createSampler();
        if sampler == 0 {
            return Err(ENOMEM);
        }
        for &(pname, value) in &self.params {
            if !matches!(pname, TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL) {
                set_sampler_param(sampler, pname, value);
            }
        }
        Ok(sampler)
    }

    /// Let go of what it holds: its own WebGL texture or its share of an
    /// image's, and a sibling's sampler (a BO's storage is the device's).
    pub fn release(&mut self, held: &mut Held) {
        let sibling = self.sampler.take().inspect(|&sampler| held.delete_sampler(sampler)).is_some();
        match self.shared.take() {
            Some(shared) => unref(held, shared),
            None if sibling => {}
            None => held.delete_texture(self.object),
        }
    }

    /// End a sibling relation (orphaning, OES_EGL_image): fresh storage of its
    /// own with the parameters it had.
    pub fn orphan(&mut self, held: &mut Held) -> Result<(), i32> {
        if self.sampler.is_none() {
            return Ok(());
        }
        self.release(held);
        self.object = gl::createTexture();
        if self.object == 0 {
            return Err(ENOMEM);
        }
        held.bind_texture(self.target, self.object);
        self.apply_params();
        Ok(())
    }

    pub fn become_sibling(&mut self, held: &mut Held, object: u32, sampler: u32, shared: Option<Rc<Shared>>) {
        self.release(held);
        self.object = object;
        self.sampler = Some(sampler);
        self.shared = shared;
    }
}

pub fn set_sampler_param(sampler: u32, pname: u32, value: Param) {
    match value {
        Param::Int(v) => gl::samplerParameteri(sampler, pname, v),
        Param::Float(v) => gl::samplerParameterf(sampler, pname, v),
    }
}

impl Renderbuffer {
    pub fn end_sibling(&mut self, held: &mut Held) {
        if let Some(Sibling::Image(image)) = self.sibling.take() {
            unref(held, image.shared);
        }
    }

    /// Let go of its own object, or its share of one that is an image's.
    pub fn drop_own(&mut self, held: &mut Held) {
        let object = core::mem::take(&mut self.object);
        match self.shared.take() {
            Some(shared) => unref(held, shared),
            None if object != 0 => held.delete_renderbuffer(object),
            None => {}
        }
    }

    /// Its storage is now an EGLImage's or a BO's. Nothing uses its own object
    /// any more: the executor attaches the sibling's storage again wherever the
    /// renderbuffer was attached.
    pub fn become_sibling(&mut self, held: &mut Held, sibling: Sibling) {
        self.end_sibling(held);
        self.sibling = Some(sibling);
        self.drop_own(held);
    }
}

impl Surface {
    pub fn release(self, held: &mut Held) {
        held.delete_framebuffer(self.framebuffer);
        // A window's buffers belong to the device (its BO and the anchor's
        // storage), not to it.
        match self.window {
            Some(Window { resolved: 0, .. }) => {}
            Some(w) => held.delete_framebuffer(w.resolved),
            None => {
                held.delete_renderbuffer(self.renderbuffer);
                if self.depth_stencil != 0 {
                    held.delete_renderbuffer(self.depth_stencil);
                }
            }
        }
    }
}

/// The depth renderbuffer format and attachment of each config's bits.
pub fn depth_stencil_format(depth_bits: u8, stencil_bits: u8) -> Result<Option<(u32, u32)>, i32> {
    match (depth_bits, stencil_bits) {
        (0, 0) => Ok(None),
        (24, 0) => Ok(Some((DEPTH_COMPONENT24, DEPTH_ATTACHMENT))),
        (24, 8) => Ok(Some((DEPTH24_STENCIL8, DEPTH_STENCIL_ATTACHMENT))),
        _ => Err(EINVAL),
    }
}

/// The storage of `samples` samples (0: single sampled) of the renderbuffer
/// bound.
pub fn renderbuffer_storage(samples: i32, format: u32, width: i32, height: i32) {
    if samples > 0 {
        gl::renderbufferStorageMultisample(RENDERBUFFER, samples, format, width, height);
    } else {
        gl::renderbufferStorage(RENDERBUFFER, format, width, height);
    }
}

/// The little-endian bytes of plain numbers, as WebGL's array views read them.
pub fn bytes_of<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: every `T` used here is a primitive number with no padding, and
    // the slice covers exactly these values.
    unsafe { core::slice::from_raw_parts(values.as_ptr().cast(), core::mem::size_of_val(values)) }
}
