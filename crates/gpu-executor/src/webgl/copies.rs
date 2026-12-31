//! Copies WebGL 2 has no call for, made with a draw, and the blit that makes
//! the others.
//!
//! Each draw here owns the GL context for its length, as the presenter does:
//! what `Held` names is released first, everything is unbound after, and the
//! fixed-function state is left for the next draw or clear to apply again.

use super::consts::*;
use super::gl::{self, Source};
use super::held::{Held, switch};
use super::objects::{ImageRef, Param, ShareKind, Texture, param_of};

/// The level copy's vertex shader, which the depth-stencil upload also
/// draws with: a full-screen triangle.
const TRIANGLE_VERTEX: &str = "#version 300 es
void main() {
  vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
";
/// Writes texel (x, y) of a 2D texture's base level, or of a cube face's (ES
/// 3.0.6 Table 3.21 inverted at texel centers), into an RGBA8 target.
const LEVEL_COPY_FRAGMENT: &str = "#version 300 es
precision highp float;
uniform highp sampler2D uFlat;
uniform highp samplerCube uCube;
uniform int uFace;
uniform vec2 uSize;
out vec4 color;
void main() {
  if (uFace < 0) {
    color = texelFetch(uFlat, ivec2(gl_FragCoord.xy), 0);
    return;
  }
  vec2 st = gl_FragCoord.xy / uSize * 2.0 - 1.0;
  vec3 d;
  if (uFace == 0) d = vec3(1.0, -st.y, -st.x);
  else if (uFace == 1) d = vec3(-1.0, -st.y, st.x);
  else if (uFace == 2) d = vec3(st.x, 1.0, st.y);
  else if (uFace == 3) d = vec3(st.x, -1.0, -st.y);
  else if (uFace == 4) d = vec3(st.x, -st.y, 1.0);
  else d = vec3(-st.x, -st.y, -1.0);
  color = texture(uCube, d);
}
";
/// The depth-stencil upload's, drawn over the viewport of the rectangle: each
/// fragment reads its texel, at its window position less `uOrigin`, of the
/// R32F depths and the R8UI stencil indices. It writes the depth as its own;
/// with `uBit` 0 to 7 it is also discarded where that bit of the stencil
/// index is clear, so a stencil REPLACE of 0xFF through the bit's writemask
/// sets exactly the bits that are set.
const DEPTH_STENCIL_FRAGMENT: &str = "#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D uDepth;
uniform highp usampler2D uStencil;
uniform ivec2 uOrigin;
uniform int uBit;
void main() {
  ivec2 p = ivec2(gl_FragCoord.xy) - uOrigin;
  gl_FragDepth = texelFetch(uDepth, p, 0).r;
  if (uBit >= 0 && (texelFetch(uStencil, p, 0).r & (1u << uint(uBit))) == 0u) discard;
}
";

/// The read of depth and stencil for a checkpoint, drawn over an RGBA8
/// target. With `uBit` below 0 each fragment writes the four bytes of the
/// float that is the depth of its pixel in `uDepth`, the low byte in red.
/// With `uBit` 0 to 7 it writes that bit of a byte in every component: a
/// draw for each bit, through a stencil test that passes where the bit is
/// set and a blend that adds, leaves the stencil index of each pixel.
const DEPTH_STENCIL_READ_FRAGMENT: &str = "#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D uDepth;
uniform int uBit;
out vec4 color;
void main() {
  if (uBit >= 0) {
    color = vec4(float(1 << uBit) / 255.0);
    return;
  }
  uint bits = floatBitsToUint(texelFetch(uDepth, ivec2(gl_FragCoord.xy), 0).r);
  color = vec4(float(bits & 255u), float((bits >> 8) & 255u), float((bits >> 16) & 255u), float(bits >> 24)) / 255.0;
}
";

/// The capabilities a full-screen draw turns off, whatever a context left on.
pub const DRAW_CAPS: [u32; 9] = [
    SCISSOR_TEST, BLEND, DEPTH_TEST, STENCIL_TEST, CULL_FACE, DITHER, SAMPLE_ALPHA_TO_COVERAGE, SAMPLE_COVERAGE,
    POLYGON_OFFSET_FILL,
];

/// A program of this module's own, its compile and link issued without asking
/// for their status.
#[derive(Clone, Copy)]
pub struct Built {
    vertex: u32,
    fragment: u32,
    pub program: u32,
}

impl Built {
    pub fn begin(vertex_source: &str, fragment_source: &str) -> Result<Built, i32> {
        let built = Built {
            vertex: gl::createShader(VERTEX_SHADER),
            fragment: gl::createShader(FRAGMENT_SHADER),
            program: gl::createProgram(),
        };
        if built.vertex == 0 || built.fragment == 0 || built.program == 0 {
            return Err(ENOMEM);
        }
        for (shader, source) in [(built.vertex, vertex_source), (built.fragment, fragment_source)] {
            gl::shader_source(shader, Source::Bytes(source.as_bytes()))?;
            gl::compileShader(shader);
            gl::attachShader(built.program, shader);
        }
        gl::linkProgram(built.program);
        Ok(built)
    }

    /// Ask whether it built; `what` names it on the console if not.
    pub fn finish(self, what: &str) -> Result<u32, i32> {
        for shader in [self.vertex, self.fragment] {
            if gl::getShaderParameter(shader, COMPILE_STATUS) == 0 {
                gl::say(&alloc::format!("kgpu: the {what} shader did not compile: {}", gl::shader_log(shader)));
                return Err(EIO);
            }
        }
        gl::deleteShader(self.vertex);
        gl::deleteShader(self.fragment);
        if gl::getProgramParameter(self.program, LINK_STATUS) == 0 {
            gl::say(&alloc::format!("kgpu: the {what} program did not link: {}", gl::program_log(self.program)));
            return Err(EIO);
        }
        Ok(self.program)
    }
}

/// A sampler that reads exactly the texel asked for.
pub fn nearest_sampler() -> Result<u32, i32> {
    let sampler = gl::createSampler();
    if sampler == 0 {
        return Err(ENOMEM);
    }
    for (pname, value) in [
        (TEXTURE_MIN_FILTER, NEAREST),
        (TEXTURE_MAG_FILTER, NEAREST),
        (TEXTURE_WRAP_S, CLAMP_TO_EDGE),
        (TEXTURE_WRAP_T, CLAMP_TO_EDGE),
    ] {
        gl::samplerParameteri(sampler, pname, value as i32);
    }
    Ok(sampler)
}

/// Create the framebuffer kept in `slot` the first time.
pub fn scratch_framebuffer(slot: &mut u32) -> Result<u32, i32> {
    if *slot == 0 {
        *slot = gl::createFramebuffer();
    }
    if *slot == 0 { Err(ENOMEM) } else { Ok(*slot) }
}

#[derive(Clone, Copy)]
struct LevelCopy {
    program: u32,
    vertex_array: u32,
    sampler: u32,
    /// uFlat, uCube, uFace, uSize.
    uniforms: [u32; 4],
}

struct DepthStencilDraw {
    program: u32,
    vertex_array: u32,
    /// uDepth, uStencil, uOrigin, uBit.
    uniforms: [u32; 4],
}

struct DepthStencilRead {
    program: u32,
    vertex_array: u32,
    /// uDepth, uBit.
    uniforms: [u32; 2],
}

pub struct Copies {
    /// The framebuffers an image's pixels are copied through.
    read: u32,
    draw: u32,
    level: Option<LevelCopy>,
    depth_stencil: Option<DepthStencilDraw>,
    /// What the image a depth-stencil upload draws into is attached to, and
    /// the texture a depth-stencil read copies the depth into.
    depth_stencil_target: u32,
    depth_stencil_read: Option<DepthStencilRead>,
}

fn int(location: u32, value: i32) {
    gl::uniform(location, INT, &[value as u32]);
}

impl Copies {
    pub const fn new() -> Self {
        Copies { read: 0, draw: 0, level: None, depth_stencil: None, depth_stencil_target: 0, depth_stencil_read: None }
    }

    /// Copy `width` x `height` pixels of `from` into `to`, both color images
    /// WebGL 2 can attach, with a blit: no fragment operation but the scissor
    /// test applies, which is turned off (each context's draws and clears
    /// apply theirs again).
    pub fn blit_image(&mut self, held: &mut Held, from: ImageRef, to: ImageRef, width: i32, height: i32)
        -> Result<(), i32> {
        let (read, draw) = (scratch_framebuffer(&mut self.read)?, scratch_framebuffer(&mut self.draw)?);
        if attach_image(held, READ_FRAMEBUFFER, read, from) && attach_image(held, DRAW_FRAMEBUFFER, draw, to) {
            held.fixed = None;
            gl::disable(SCISSOR_TEST);
            gl::blitFramebuffer(0, 0, width, height, 0, 0, width, height, COLOR_BUFFER_BIT, NEAREST);
        }
        for (target, framebuffer) in [(READ_FRAMEBUFFER, read), (DRAW_FRAMEBUFFER, draw)] {
            if held.holds_framebuffer(target, framebuffer) {
                gl::framebufferTexture2D(target, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
                gl::framebufferRenderbuffer(target, COLOR_ATTACHMENT0, RENDERBUFFER, 0);
            }
        }
        held.bind_sentinel();
        Ok(())
    }

    /// Copy image (`face`, `level`) of the texture `from` (of `target`, with
    /// `params`) into the same image of `to`, for a luminance or alpha format
    /// WebGL 2 cannot attach: a copy of the RGBA8 texture that `level_by_draw`
    /// draws into LUMINANCE, ALPHA or LUMINANCE_ALPHA keeps red and alpha.
    #[allow(clippy::too_many_arguments)]
    pub fn keep_by_draw(&mut self, held: &mut Held, from: u32, target: u32, params: &[(u32, Param)], face: u32,
        level: i32, width: i32, height: i32, to: &Texture) -> Result<(), i32> {
        self.level_by_draw(held, from, target, params, face, level, width, height, || {
            gl::bindTexture(to.target, to.object);
            gl::copyTexSubImage2D(face, level, 0, 0, 0, 0, width, height);
            gl::bindTexture(to.target, 0);
        })
    }

    /// The level copy, built the first time.
    fn level_copy(&mut self) -> Result<LevelCopy, i32> {
        if self.level.is_none() {
            let vertex_array = gl::createVertexArray();
            if vertex_array == 0 {
                return Err(ENOMEM);
            }
            let sampler = nearest_sampler()?;
            let program = Built::begin(TRIANGLE_VERTEX, LEVEL_COPY_FRAGMENT)?.finish("level copy")?;
            let uniforms = ["uFlat", "uCube", "uFace", "uSize"].map(|name| gl::uniform_location(program, name));
            self.level = Some(LevelCopy { program, vertex_array, sampler, uniforms });
        }
        self.level.ok_or(EIO)
    }

    /// Give every sample of each pixel of the color of `framebuffer` its
    /// texel of the `width` x `height` RGBA8 texels at `src`. No blit
    /// writes a multisampled image (ES 3.0.6 §4.3.3), so the texels go
    /// into a scratch texture that the level copy draws.
    pub fn color_by_draw(&mut self, held: &mut Held, framebuffer: u32, width: i32, height: i32, src: Source<'_>)
        -> Result<(), i32> {
        let copy = self.level_copy()?;
        let scratch = gl::createTexture();
        if scratch == 0 {
            return Err(ENOMEM);
        }
        held.unbind_all();
        held.fixed = None;
        gl::activeTexture(TEXTURE0);
        gl::bindTexture(TEXTURE_2D, scratch);
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let uploaded = gl::tex_image_2d(TEXTURE_2D, 0, RGBA8, width, height, RGBA, UNSIGNED_BYTE, src);
        held.bind_sampler(0, copy.sampler);
        gl::bindFramebuffer(FRAMEBUFFER, framebuffer);
        gl::viewport(0, 0, width, height);
        DRAW_CAPS.into_iter().for_each(|cap| gl::disable(cap));
        gl::colorMask(1, 1, 1, 1);
        gl::useProgram(copy.program);
        gl::bindVertexArray(copy.vertex_array);
        let [flat, cubemap, face_at, _] = copy.uniforms;
        int(flat, 0);
        int(cubemap, 1);
        int(face_at, -1);
        if uploaded.is_ok() {
            gl::drawArrays(TRIANGLES, 0, 3);
        }
        held.bind_sampler(0, 0);
        gl::bindTexture(TEXTURE_2D, 0);
        gl::bindFramebuffer(FRAMEBUFFER, held.sentinel);
        gl::useProgram(0);
        gl::bindVertexArray(0);
        gl::deleteTexture(scratch);
        uploaded
    }

    /// A renderbuffer object with one sample that holds the resolve of the
    /// multisampled renderbuffer object `from`, whose storage is `width` x
    /// `height` of `format`. WebGL 2 reads no multisampled image, and
    /// resolves one only into the same format, rectangle for rectangle.
    /// The caller deletes the object.
    pub fn resolved(&mut self, held: &mut Held, from: u32, format: u32, width: i32, height: i32) -> Result<u32, i32> {
        let (read, draw) = (scratch_framebuffer(&mut self.read)?, scratch_framebuffer(&mut self.draw)?);
        let to = gl::createRenderbuffer();
        if to == 0 {
            return Err(ENOMEM);
        }
        let (attachment, mask) = point(format);
        held.bind_renderbuffer(to);
        gl::renderbufferStorage(RENDERBUFFER, format, width, height);
        let ends = [(READ_FRAMEBUFFER, read, from), (DRAW_FRAMEBUFFER, draw, to)];
        let attach = |held: &mut Held, (target, framebuffer, image): (u32, u32, u32)| {
            let bound = held.bind_framebuffer(target, framebuffer);
            if bound {
                gl::framebufferRenderbuffer(target, attachment, RENDERBUFFER, image);
            }
            bound
        };
        if attach(held, ends[0]) && attach(held, ends[1]) {
            held.fixed = None;
            gl::disable(SCISSOR_TEST);
            gl::blitFramebuffer(0, 0, width, height, 0, 0, width, height, mask, NEAREST);
        }
        for (target, framebuffer, _) in ends {
            if held.holds_framebuffer(target, framebuffer) {
                gl::framebufferRenderbuffer(target, attachment, RENDERBUFFER, 0);
            }
        }
        held.bind_sentinel();
        Ok(to)
    }

    /// Draw image (`face`, `level`) of the texture `from` (of `target`, with
    /// `params`) into an RGBA8 texture, for a luminance or alpha format
    /// WebGL 2 cannot attach, and run `then` while that texture is the color
    /// of the bound framebuffer. The draw takes red and alpha exactly from
    /// the 8-bit texels.
    #[allow(clippy::too_many_arguments)]
    pub fn level_by_draw<T>(&mut self, held: &mut Held, from: u32, target: u32, params: &[(u32, Param)], face: u32,
        level: i32, width: i32, height: i32, then: impl FnOnce() -> T) -> Result<T, i32> {
        let copy = self.level_copy()?;
        let framebuffer = scratch_framebuffer(&mut self.draw)?;
        let scratch = gl::createTexture();
        if scratch == 0 {
            return Err(ENOMEM);
        }
        held.unbind_all();
        held.fixed = None;
        gl::bindTexture(TEXTURE_2D, scratch);
        gl::tex_image_2d(TEXTURE_2D, 0, RGBA8, width, height, RGBA, UNSIGNED_BYTE, Source::None)?;
        gl::bindTexture(TEXTURE_2D, 0);
        gl::bindFramebuffer(FRAMEBUFFER, framebuffer);
        gl::framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, scratch, 0);
        gl::viewport(0, 0, width, height);
        DRAW_CAPS.into_iter().for_each(|cap| gl::disable(cap));
        gl::colorMask(1, 1, 1, 1);
        gl::useProgram(copy.program);
        gl::bindVertexArray(copy.vertex_array);
        // The 2D sampler on unit 0 and the cube one on unit 1, so the two types
        // never share a unit. Only `level` is sampled: the base and maximum
        // levels are set to it for the draw, and afterwards to what the texture
        // object held, which siblings still sampling the old storage read. The
        // sampler goes through `held`, so it names what GL holds.
        let cube = target == TEXTURE_CUBE_MAP;
        let unit = u32::from(cube);
        gl::activeTexture(TEXTURE0 + unit);
        gl::bindTexture(target, from);
        held.bind_sampler(unit, copy.sampler);
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, level);
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, level);
        let [flat, cubemap, face_at, size] = copy.uniforms;
        int(flat, 0);
        int(cubemap, 1);
        int(face_at, if cube { face as i32 - TEXTURE_CUBE_MAP_POSITIVE_X as i32 } else { -1 });
        gl::uniform(size, 0x8b50, &[(width as f32).to_bits(), (height as f32).to_bits()]);
        gl::drawArrays(TRIANGLES, 0, 3);
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, param_of(params, TEXTURE_BASE_LEVEL, 0));
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, param_of(params, TEXTURE_MAX_LEVEL, 1000));
        held.bind_sampler(unit, 0);
        gl::bindTexture(target, 0);
        gl::activeTexture(TEXTURE0);
        // The scratch framebuffer is the read framebuffer of `then`.
        let done = then();
        gl::framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        gl::bindFramebuffer(FRAMEBUFFER, held.sentinel);
        gl::useProgram(0);
        gl::bindVertexArray(0);
        gl::deleteTexture(scratch);
        Ok(done)
    }

    /// Write `depth` and `stencil` into a rectangle of an image of the
    /// DEPTH32F_STENCIL8 texture `own`, as an upload of
    /// FLOAT_32_UNSIGNED_INT_24_8_REV texels would: WebGL 2 takes no data of
    /// that type (WebGL 2.0, "Differences Between WebGL and OpenGL ES 3.0"),
    /// so the texels are drawn.
    ///
    /// The depths and stencil indices go into R32F and R8UI scratch textures;
    /// the image is attached as the depth and stencil of a framebuffer of its
    /// own, with its texture's base and maximum levels set to the image's for
    /// the draw, since WebGL 2 attaches a level past the base of a texture
    /// that is not mipmap complete as an incomplete attachment (ES 3.0.6
    /// §4.4.4.1); then one draw writes each depth through the depth test with
    /// ALWAYS, and after a clear of the rectangle's stencil to 0, one draw per
    /// bit sets the bits that are set. The scissor box is the rectangle.
    /// `ENOTSUP`, with nothing written, if the image cannot be attached.
    pub fn depth_stencil_by_draw(&mut self, held: &mut Held, own: &Texture, r: &crate::backend::DepthStencilRegion,
        depth: &[u8], stencil: &[u8]) -> Result<(), i32> {
        let framebuffer = scratch_framebuffer(&mut self.depth_stencil_target)?;
        let level_range = |base: i32, max: i32| {
            gl::bindTexture(own.target, own.object);
            gl::texParameteri(own.target, TEXTURE_BASE_LEVEL, base);
            gl::texParameteri(own.target, TEXTURE_MAX_LEVEL, max);
            gl::bindTexture(own.target, 0);
        };
        held.unbind_all();
        level_range(r.level, r.level);
        let attach = || {
            gl::bindFramebuffer(FRAMEBUFFER, framebuffer);
            if own.target == TEXTURE_2D_ARRAY {
                gl::framebufferTextureLayer(FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, own.object, r.level, r.layer);
            } else {
                gl::framebufferTexture2D(FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, r.target, own.object, r.level);
            }
            gl::checkFramebufferStatus(FRAMEBUFFER) == FRAMEBUFFER_COMPLETE
        };
        let detach = || gl::framebufferTexture2D(FRAMEBUFFER, DEPTH_STENCIL_ATTACHMENT, TEXTURE_2D, 0, 0);
        let rect = [r.x, r.y, r.width, r.height];
        let result = self.depth_stencil_drawn(held, rect, Some(depth), Some(stencil), attach, detach);
        // The level range the texture object held, which `texture_param` set.
        level_range(param_of(&own.params, TEXTURE_BASE_LEVEL, 0), param_of(&own.params, TEXTURE_MAX_LEVEL, 1000));
        result
    }

    /// With `depth`, give every sample of each pixel of rectangle `rect` of
    /// the depth of `framebuffer` its depth of `depth`, and with `stencil`
    /// every sample of its stencil that index, with the draws of
    /// `depth_stencil_by_draw`: no blit writes a multisampled image (ES
    /// 3.0.6 §4.3.3).
    pub fn framebuffer_depth_stencil_by_draw(&mut self, held: &mut Held, framebuffer: u32, rect: [i32; 4],
        depth: Option<&[u8]>, stencil: Option<&[u8]>) -> Result<(), i32> {
        // A framebuffer that is not complete refuses the draws, which the
        // check of the run reports.
        let bind = || {
            gl::bindFramebuffer(FRAMEBUFFER, framebuffer);
            true
        };
        self.depth_stencil_drawn(held, rect, depth, stencil, bind, || {})
    }

    /// Draw each of `depth` and `stencil` that is given into rectangle
    /// `rect` (x, y, width, height) of the framebuffer that `bind` binds at
    /// FRAMEBUFFER. `bind` answers whether that framebuffer is complete:
    /// `ENOTSUP`, with nothing written, if not. `unbind` runs while it is
    /// still bound.
    fn depth_stencil_drawn(&mut self, held: &mut Held, rect: [i32; 4], depth: Option<&[u8]>, stencil: Option<&[u8]>,
        bind: impl FnOnce() -> bool, unbind: impl FnOnce()) -> Result<(), i32> {
        if self.depth_stencil.is_none() {
            let vertex_array = gl::createVertexArray();
            if vertex_array == 0 {
                return Err(ENOMEM);
            }
            let program = Built::begin(TRIANGLE_VERTEX, DEPTH_STENCIL_FRAGMENT)?.finish("depth-stencil upload")?;
            let uniforms = ["uDepth", "uStencil", "uOrigin", "uBit"].map(|name| gl::uniform_location(program, name));
            self.depth_stencil = Some(DepthStencilDraw { program, vertex_array, uniforms });
        }
        let Some(draw) = &self.depth_stencil else { return Err(EIO) };
        let textures = [gl::createTexture(), gl::createTexture()];
        if textures.contains(&0) {
            textures.into_iter().for_each(|texture| gl::deleteTexture(texture));
            return Err(ENOMEM);
        }
        held.unbind_all();
        held.fixed = None;
        let [_, _, width, height] = rect;
        // The depths on unit 0 and the stencil indices on unit 1, read with
        // texelFetch, which needs no filter but a complete texture: NEAREST, as
        // R32F and integer textures are complete only without filtering.
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let mut result = Ok(());
        let sources = [(0, R32F, RED, FLOAT, depth), (1, R8UI, RED_INTEGER, UNSIGNED_BYTE, stencil)];
        for (unit, internalformat, format, type_, pixels) in sources {
            let Some(pixels) = pixels else { continue };
            gl::activeTexture(TEXTURE0 + unit);
            gl::bindTexture(TEXTURE_2D, textures[unit as usize]);
            let src = Source::Bytes(pixels);
            result = result.and(gl::tex_image_2d(TEXTURE_2D, 0, internalformat, width, height, format, type_, src));
            gl::texParameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
            gl::texParameteri(TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST as i32);
        }
        if bind() {
            draw_depth_stencil(draw, rect, depth.is_some(), stencil.is_some());
        } else {
            result = result.and(Err(ENOTSUP));
        }
        unbind();
        gl::bindFramebuffer(FRAMEBUFFER, held.sentinel);
        gl::useProgram(0);
        gl::bindVertexArray(0);
        gl::activeTexture(TEXTURE0 + 1);
        gl::bindTexture(TEXTURE_2D, 0);
        gl::activeTexture(TEXTURE0);
        gl::bindTexture(TEXTURE_2D, 0);
        textures.into_iter().for_each(|texture| gl::deleteTexture(texture));
        result
    }
}

/// What `Copies::depth_stencil_read` reads: a renderbuffer object, or
/// image `level` of face `face` of a texture object.
#[derive(Clone, Copy)]
pub enum DepthSource {
    Renderbuffer(u32),
    Image { texture: u32, face: u32, level: i32 },
}

impl DepthSource {
    /// Attach it to point `attachment` of the framebuffer bound to
    /// `target`, or detach it.
    fn attach(self, target: u32, attachment: u32, on: bool) {
        match self {
            DepthSource::Renderbuffer(object) => {
                gl::framebufferRenderbuffer(target, attachment, RENDERBUFFER, if on { object } else { 0 })
            }
            DepthSource::Image { texture, face, level } if on => {
                gl::framebufferTexture2D(target, attachment, face, texture, level)
            }
            DepthSource::Image { .. } => gl::framebufferTexture2D(target, attachment, TEXTURE_2D, 0, 0),
        }
    }
}

impl Copies {
    /// Read the depth and the stencil index of each pixel of
    /// `from`, whose storage is `width` x `height` of the depth,
    /// depth-stencil or stencil format `format` with one sample: for each,
    /// `width * height` RGBA8 pixels, bottom row first, that hold the four
    /// bytes of the depth as a float, or the stencil index in red. The
    /// depth or the stencil of a format that has none stays zero.
    ///
    /// WebGL 2 reads no depth and no stencil with `readPixels`, and samples
    /// no renderbuffer. The depth goes through a blit into a texture of the
    /// same format, which a draw samples (`DEPTH_STENCIL_READ_FRAGMENT`).
    /// No WebGL 2 shader samples a stencil index, so the stencil test reads
    /// it, one bit for each draw.
    pub fn depth_stencil_read(&mut self, held: &mut Held, from: DepthSource, format: u32, texels: (u32, u32),
        width: i32, height: i32) -> Result<[alloc::vec::Vec<u8>; 2], i32> {
        if self.depth_stencil_read.is_none() {
            let vertex_array = gl::createVertexArray();
            if vertex_array == 0 {
                return Err(ENOMEM);
            }
            let program = Built::begin(TRIANGLE_VERTEX, DEPTH_STENCIL_READ_FRAGMENT)?.finish("depth-stencil read")?;
            let uniforms = ["uDepth", "uBit"].map(|name| gl::uniform_location(program, name));
            self.depth_stencil_read = Some(DepthStencilRead { program, vertex_array, uniforms });
        }
        let Some(read) = &self.depth_stencil_read else { return Err(EIO) };
        let [depth_at, bit_at] = read.uniforms;
        let source = scratch_framebuffer(&mut self.read)?;
        let copied = scratch_framebuffer(&mut self.depth_stencil_target)?;
        let target = scratch_framebuffer(&mut self.draw)?;
        let textures = [gl::createTexture(), gl::createTexture()];
        if textures.contains(&0) {
            textures.into_iter().for_each(|texture| gl::deleteTexture(texture));
            return Err(ENOMEM);
        }
        let [color, copy] = textures;
        let (depth, stencil) = (kgpu_stream::fb::has_depth(format), kgpu_stream::fb::has_stencil(format));
        let (attachment, _) = point(format);
        let mut out = [(); 2].map(|()| alloc::vec![0; (width * height * 4) as usize]);
        held.unbind_all();
        held.fixed = None;
        gl::activeTexture(TEXTURE0);
        gl::bindTexture(TEXTURE_2D, color);
        let mut result = gl::tex_image_2d(TEXTURE_2D, 0, RGBA8, width, height, RGBA, UNSIGNED_BYTE, Source::None);
        if depth {
            gl::bindTexture(TEXTURE_2D, copy);
            let (pixel_format, type_) = texels;
            let copy_made = gl::tex_image_2d(TEXTURE_2D, 0, format, width, height, pixel_format, type_, Source::None);
            result = result.and(copy_made);
            // A depth texture is complete only without filtering.
            gl::texParameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
            gl::texParameteri(TEXTURE_2D, TEXTURE_MAG_FILTER, NEAREST as i32);
            gl::bindFramebuffer(READ_FRAMEBUFFER, source);
            from.attach(READ_FRAMEBUFFER, attachment, true);
            gl::bindFramebuffer(DRAW_FRAMEBUFFER, copied);
            gl::framebufferTexture2D(DRAW_FRAMEBUFFER, attachment, TEXTURE_2D, copy, 0);
            gl::disable(SCISSOR_TEST);
            gl::blitFramebuffer(0, 0, width, height, 0, 0, width, height, DEPTH_BUFFER_BIT, NEAREST);
            from.attach(READ_FRAMEBUFFER, attachment, false);
            gl::framebufferTexture2D(DRAW_FRAMEBUFFER, attachment, TEXTURE_2D, 0, 0);
        }
        gl::bindFramebuffer(FRAMEBUFFER, target);
        gl::framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, color, 0);
        gl::viewport(0, 0, width, height);
        DRAW_CAPS.into_iter().for_each(|cap| gl::disable(cap));
        gl::colorMask(1, 1, 1, 1);
        gl::useProgram(read.program);
        gl::bindVertexArray(read.vertex_array);
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        if depth {
            int(depth_at, 0);
            int(bit_at, -1);
            gl::drawArrays(TRIANGLES, 0, 3);
            gl::read_pixels_here(0, 0, width, height, RGBA, UNSIGNED_BYTE, &mut out[0]);
        }
        gl::bindTexture(TEXTURE_2D, 0);
        if stencil {
            // No draw here writes depth or stencil: the depth test is off,
            // and the stencil writemask is 0.
            from.attach(FRAMEBUFFER, attachment, true);
            gl::clearBufferfv(COLOR, 0, [0u32; 4].as_ptr());
            gl::enable(BLEND);
            gl::blendEquationSeparate(FUNC_ADD, FUNC_ADD);
            gl::blendFuncSeparate(ONE, ONE, ONE, ONE);
            gl::enable(STENCIL_TEST);
            gl::stencilMask(0);
            gl::stencilOpSeparate(FRONT_AND_BACK, KEEP, KEEP, KEEP);
            for bit in 0..8 {
                gl::stencilFuncSeparate(FRONT_AND_BACK, EQUAL, 1 << bit, 1 << bit);
                int(bit_at, bit);
                gl::drawArrays(TRIANGLES, 0, 3);
            }
            gl::read_pixels_here(0, 0, width, height, RGBA, UNSIGNED_BYTE, &mut out[1]);
            from.attach(FRAMEBUFFER, attachment, false);
        }
        gl::framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        gl::bindFramebuffer(FRAMEBUFFER, held.sentinel);
        gl::useProgram(0);
        gl::bindVertexArray(0);
        textures.into_iter().for_each(|texture| gl::deleteTexture(texture));
        result.map(|()| out)
    }
}

/// The attachment point that an image of `format` takes, and its bit of a
/// blit mask.
fn point(format: u32) -> (u32, u32) {
    match (kgpu_stream::fb::has_depth(format), kgpu_stream::fb::has_stencil(format)) {
        (true, true) => (DEPTH_STENCIL_ATTACHMENT, DEPTH_BUFFER_BIT | STENCIL_BUFFER_BIT),
        (true, false) => (DEPTH_ATTACHMENT, DEPTH_BUFFER_BIT),
        (false, true) => (STENCIL_ATTACHMENT, STENCIL_BUFFER_BIT),
        (false, false) => (COLOR_ATTACHMENT0, COLOR_BUFFER_BIT),
    }
}

/// The draws of a depth-stencil upload into rectangle `rect` (x, y, width,
/// height) of the bound framebuffer: with `depth` the depth, and with
/// `stencil` the stencil indices.
fn draw_depth_stencil(draw: &DepthStencilDraw, rect: [i32; 4], depth: bool, stencil: bool) {
    let [x, y, width, height] = rect;
    let [depth_at, stencil_at, origin, bit_at] = draw.uniforms;
    gl::viewport(x, y, width, height);
    DRAW_CAPS.into_iter().for_each(|cap| switch(cap, cap == SCISSOR_TEST));
    gl::scissor(x, y, width, height);
    gl::colorMask(0, 0, 0, 0);
    gl::useProgram(draw.program);
    gl::bindVertexArray(draw.vertex_array);
    int(depth_at, 0);
    int(stencil_at, 1);
    gl::uniform(origin, INT_VEC2, &[x as u32, y as u32]);
    // Depth: written only with the depth test on.
    if depth {
        gl::enable(DEPTH_TEST);
        gl::depthFunc(ALWAYS);
        gl::depthMask(1);
        int(bit_at, -1);
        gl::drawArrays(TRIANGLES, 0, 3);
        gl::disable(DEPTH_TEST);
    }
    gl::depthMask(0);
    if !stencil {
        return;
    }
    // Stencil: cleared, then each bit plane through its writemask.
    gl::stencilMask(0xff);
    gl::clearBufferiv(STENCIL, 0, [0u32; 4].as_ptr());
    gl::enable(STENCIL_TEST);
    gl::stencilFuncSeparate(FRONT_AND_BACK, ALWAYS, 0xff, 0xff);
    gl::stencilOpSeparate(FRONT_AND_BACK, KEEP, KEEP, REPLACE);
    for bit in 0..8 {
        gl::stencilMask(1 << bit);
        int(bit_at, bit);
        gl::drawArrays(TRIANGLES, 0, 3);
    }
}

/// Attach `image` to the color point of `framebuffer`, bound at `target`;
/// false after a refused bind.
fn attach_image(held: &mut Held, target: u32, framebuffer: u32, image: ImageRef) -> bool {
    if !held.bind_framebuffer(target, framebuffer) {
        return false;
    }
    match image.kind {
        ShareKind::Texture => {
            gl::framebufferTexture2D(target, COLOR_ATTACHMENT0, image.face, image.object, image.level)
        }
        ShareKind::Renderbuffer => gl::framebufferRenderbuffer(target, COLOR_ATTACHMENT0, RENDERBUFFER, image.object),
    }
    true
}
