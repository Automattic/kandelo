//! The presenter: one frame is the primary plane, the cursor and the gamma
//! table composed by one fragment shader into the default framebuffer, the
//! display, every pixel of it, then taken from the canvas in the same call.
//! So nothing a frame drew survives into the next (a new drawing buffer
//! replaces the taken one) and nothing else ever draws there
//! (`Held::sentinel`). `crate::presenter` decided every argument: what is
//! shown, the unpack variant, the viewport. The shader holds the conversions
//! to `host/src/dri/scanout-format.ts`, `kms-gamma.ts` and `cursor-plane.ts`
//! bit for bit, in integer arithmetic.

use wasm_posix_shared::kgpu::Extent;

use super::consts::*;
use super::copies::{Built, DRAW_CAPS, nearest_sampler};
use super::gl::{self, Source};
use super::held::Held;
use crate::backend::{CursorImage, Present, PresentSource};
use crate::scanout::{ScanoutDecode, shader};

const VERTEX: &str = "#version 300 es
void main() {
  vec2 corner = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
  gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
}";
const FRAGMENT: &str = "#version 300 es
precision highp float;
precision highp int;
precision highp usampler2D;
precision highp sampler2D;
uniform usampler2D uPlaneU;
uniform sampler2D uPlaneF;
uniform usampler2D uCursorU;
uniform sampler2D uCursorF;
uniform usampler2D uLut;
// 0 black, else crate::scanout::shader (1 BGRX8 ... 8 a kgpu BO).
uniform int uSource;
uniform ivec4 uSrc;
uniform ivec2 uMode;
uniform ivec4 uViewport;
uniform int uDisplayHeight;
uniform int uCursor;
uniform ivec4 uCursorRect;
uniform int uGamma;
out vec4 fragColor;
uint reduce10(uint v) { return (v * 510u + 1023u) / 2046u; }
// A half float's bits to 8 bits, in integers (crates/gpu-executor
// scanout.rs reduce_half_bits, Task 8b review M5): no NaN or Inf has to
// survive a float texture or isnan, which GLSL ES 3.00 lets be false.
uint reduceHalf(uint h) {
  uint e = (h >> 10u) & 31u, m = h & 1023u;
  if ((h & 0x8000u) != 0u || (e == 31u && m != 0u)) return 0u;
  if (e >= 15u) return 255u;
  uint k = e == 0u ? 24u : 25u - e;
  return ((e == 0u ? m : (m | 1024u)) * 510u + (1u << k)) >> (k + 1u);
}
uint unorm8(float x) { return uint(floor(x * 255.0 + 0.5)); }
uvec3 plane(ivec2 t) {
  if (uSource == 1) { uvec4 b = texelFetch(uPlaneU, t, 0); return uvec3(b.b, b.g, b.r); }
  if (uSource == 2) { return texelFetch(uPlaneU, t, 0).rgb; }
  if (uSource == 3) {
    uint w = texelFetch(uPlaneU, t, 0).r;
    uint r = w >> 11u, g = (w >> 5u) & 63u, b = w & 31u;
    return uvec3((r << 3u) | (r >> 2u), (g << 2u) | (g >> 4u), (b << 3u) | (b >> 2u));
  }
  if (uSource == 4) { vec4 f = texelFetch(uPlaneF, t, 0); return uvec3(unorm8(f.r), unorm8(f.g), 0u); }
  if (uSource == 5 || uSource == 6) {
    uint w = texelFetch(uPlaneU, t, 0).r;
    uint low = reduce10(w & 1023u), mid = reduce10((w >> 10u) & 1023u), high = reduce10((w >> 20u) & 1023u);
    return uSource == 5 ? uvec3(high, mid, low) : uvec3(low, mid, high);
  }
  if (uSource == 7) { uvec4 h = texelFetch(uPlaneU, t, 0); return uvec3(reduceHalf(h.r), reduceHalf(h.g), reduceHalf(h.b)); }
  vec4 f = texelFetch(uPlaneF, t, 0);
  return uvec3(unorm8(f.r), unorm8(f.g), unorm8(f.b));
}
uint lut(uint v, int channel) { return min(255u, (texelFetch(uLut, ivec2(int(v), channel), 0).r + 128u) >> 8u); }
void main() {
  int x = int(gl_FragCoord.x), y = uDisplayHeight - 1 - int(gl_FragCoord.y);
  if (x < uViewport.x || y < uViewport.y || x >= uViewport.x + uViewport.z || y >= uViewport.y + uViewport.w) {
    fragColor = vec4(0.0, 0.0, 0.0, 1.0);
    return;
  }
  // Display pixel -> mode pixel -> plane texel, each nearest.
  int mx = ((x - uViewport.x) * uMode.x * 2 + uMode.x) / (uViewport.z * 2);
  int my = ((y - uViewport.y) * uMode.y * 2 + uMode.y) / (uViewport.w * 2);
  uvec3 c = uvec3(0u);
  if (uSource != 0) {
    c = plane(ivec2(uSrc.x + (mx * uSrc.z * 2 + uSrc.z) / (uMode.x * 2), uSrc.y + (my * uSrc.w * 2 + uSrc.w) / (uMode.y * 2)));
  }
  if (uCursor != 0) {
    ivec2 p = ivec2(mx, my) - uCursorRect.xy;
    if (p.x >= 0 && p.y >= 0 && p.x < uCursorRect.z && p.y < uCursorRect.w) {
      uvec4 s;
      if (uCursor == 1) { uvec4 b = texelFetch(uCursorU, p, 0); s = uvec4(b.b, b.g, b.r, b.a); }
      else { vec4 f = texelFetch(uCursorF, p, 0); s = uvec4(unorm8(f.r), unorm8(f.g), unorm8(f.b), unorm8(f.a)); }
      // round(src + dst * (255 - a) / 255), premultiplied source-over.
      c = min(uvec3(255u), (2u * (s.rgb * 255u + c * (255u - s.a)) + 255u) / 510u);
    }
  }
  if (uGamma != 0) c = uvec3(lut(c.r, 0), lut(c.g, 1), lut(c.b, 2));
  fragColor = vec4(vec3(c) / 255.0, 1.0);
}";

/// The names of `Presenter::uniforms`.
const UNIFORMS: [&str; 13] = [
    "uPlaneU", "uPlaneF", "uCursorU", "uCursorF", "uLut", "uSource", "uSrc", "uMode", "uViewport", "uDisplayHeight",
    "uCursor", "uCursorRect", "uGamma",
];

/// `Source::Plane`'s staging bytes.
const PRIMARY: u32 = 0;
const CURSOR: u32 = 1;

struct Presenter {
    program: u32,
    vertex_array: u32,
    sampler: u32,
    uniforms: [u32; 13],
    /// Units 0-4 hold the plane (integer), plane (float), cursor (integer),
    /// cursor (float) and gamma table. Each holds a 1x1 texture of its kind
    /// where the frame has none, so every sampler the shader declares is
    /// complete.
    plane: u32,
    plane_integer: bool,
    /// The plane texture's internal format and size, so a plane of the same
    /// shape is written in place each vblank.
    plane_shape: (u32, u32, u32),
    cursor: u32,
    cursor_shape: (u32, u32),
    lut: u32,
    dummy_integer: u32,
    dummy_float: u32,
}

impl Presenter {
    /// Replace one of the presenter's own textures (never a context's).
    fn replace(&self, old: u32, new: u32) -> u32 {
        if old != self.dummy_integer && old != self.dummy_float && old != new {
            gl::deleteTexture(old);
        }
        new
    }
}

/// The display's half of the renderer.
pub struct Display {
    /// The program's compile and link, issued without asking for their status,
    /// so the driver can finish them in the background before the first frame
    /// asks (WHY: a first frame that compiles stalled the GPU worker's vblanks
    /// by about 400 ms in Chromium).
    compiling: Option<Built>,
    presenter: Option<Presenter>,
}

fn own_texture(internalformat: u32, format: u32, type_: u32, width: u32, height: u32, src: Source<'_>)
    -> Result<u32, i32> {
    let texture = gl::createTexture();
    if texture == 0 {
        return Err(ENOMEM);
    }
    gl::bindTexture(TEXTURE_2D, texture);
    let done = gl::tex_image_2d(TEXTURE_2D, 0, internalformat, width as i32, height as i32, format, type_, src);
    gl::bindTexture(TEXTURE_2D, 0);
    done.map(|()| texture)
}

fn rewrite(texture: u32, width: u32, height: u32, format: u32, type_: u32, src: Source<'_>) -> Result<(), i32> {
    gl::bindTexture(TEXTURE_2D, texture);
    let done = gl::tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, width as i32, height as i32, format, type_, src);
    gl::bindTexture(TEXTURE_2D, 0);
    done
}

impl Display {
    pub const fn new() -> Self {
        Display { compiling: None, presenter: None }
    }

    pub fn begin_compile(&mut self) -> Result<Built, i32> {
        match self.compiling {
            Some(built) => Ok(built),
            None => Built::begin(VERTEX, FRAGMENT).inspect(|built| self.compiling = Some(*built)),
        }
    }

    fn presenter(&mut self) -> Result<&mut Presenter, i32> {
        if self.presenter.is_none() {
            let program = self.begin_compile()?.finish("present")?;
            let uniforms = UNIFORMS.map(|name| gl::uniform_location(program, name));
            let sampler = nearest_sampler()?;
            let vertex_array = gl::createVertexArray();
            if vertex_array == 0 {
                return Err(ENOMEM);
            }
            let black = Source::Bytes(&[0; 4]);
            let dummy_integer = own_texture(RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE, 1, 1, black)?;
            let dummy_float = own_texture(RGBA8, RGBA, UNSIGNED_BYTE, 1, 1, black)?;
            self.presenter = Some(Presenter {
                program,
                vertex_array,
                sampler,
                uniforms,
                plane: dummy_integer,
                plane_integer: true,
                plane_shape: (0, 0, 0),
                cursor: dummy_integer,
                cursor_shape: (0, 0),
                lut: dummy_integer,
                dummy_integer,
                dummy_float,
            });
        }
        self.presenter.as_mut().ok_or(EIO)
    }

    pub fn scanout_upload(&mut self, src: &[Extent], decode: ScanoutDecode, [x, y, w, h]: [u32; 4], pitch: u32,
        offset: u32) -> Result<(), i32> {
        let bytes = decode.bytes_per_pixel();
        match gl::stagePlane(PRIMARY, src.as_ptr(), src.len(), offset, pitch, x, y, w, h, bytes) {
            0 => {}
            error => return Err(error),
        }
        let p = self.presenter()?;
        let up = decode.upload();
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let shape = (up.internal_format, w, h);
        if shape == p.plane_shape {
            return rewrite(p.plane, w, h, up.format, up.type_, Source::Plane(PRIMARY));
        }
        let texture = own_texture(up.internal_format, up.format, up.type_, w, h, Source::Plane(PRIMARY))?;
        p.plane = p.replace(p.plane, texture);
        p.plane_shape = shape;
        p.plane_integer = matches!(up.format, RED_INTEGER | RGBA_INTEGER);
        Ok(())
    }

    pub fn cursor_upload(&mut self, src: &[Extent], w: u32, h: u32) -> Result<(), i32> {
        match gl::stagePlane(CURSOR, src.as_ptr(), src.len(), 0, w * 4, 0, 0, w, h, 4) {
            0 => {}
            error => return Err(error),
        }
        let p = self.presenter()?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        if (w, h) == p.cursor_shape {
            return rewrite(p.cursor, w, h, RGBA_INTEGER, UNSIGNED_BYTE, Source::Plane(CURSOR));
        }
        let texture = own_texture(RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE, w, h, Source::Plane(CURSOR))?;
        p.cursor = p.replace(p.cursor, texture);
        p.cursor_shape = (w, h);
        Ok(())
    }

    /// The gamma table: 256 entries each of red, green and blue.
    pub fn gamma_upload(&mut self, lut: Option<&[u16]>) -> Result<(), i32> {
        let p = self.presenter()?;
        let texture = match lut {
            None => p.dummy_integer,
            Some(lut) if lut.len() == 768 => {
                gl::pixelStorei(UNPACK_ALIGNMENT, 1);
                let src = Source::Bytes(super::objects::bytes_of(lut));
                own_texture(R16UI, RED_INTEGER, UNSIGNED_SHORT, 256, 3, src)?
            }
            Some(_) => return Err(EINVAL),
        };
        p.lut = p.replace(p.lut, texture);
        Ok(())
    }

    /// Draw a frame and hand it to the shell; false if there is nothing to
    /// present on. `texture` answers a BO's texture.
    pub fn present(&mut self, held: &mut Held, frame: &Present, texture: impl Fn(u32) -> Option<u32>)
        -> Result<bool, i32> {
        let [width, height] = frame.display;
        // A renderer with nothing to show on (a Node embedder's test double).
        if gl::canvasSize(width, height) == 0 {
            return Ok(false);
        }
        let p = self.presenter()?;
        let (source, plane, plane_integer) = match frame.source {
            PresentSource::Black => (0, p.plane, p.plane_integer),
            PresentSource::Kgpu(bo) => (shader::KGPU, texture(bo).ok_or(ENOENT)?, false),
            PresentSource::Cpu(decode) => (decode.shader(), p.plane, p.plane_integer),
        };
        let (cursor_kind, cursor, cursor_rect) = match frame.cursor {
            None => (0, 0, [0; 4]),
            Some(c) => {
                let rect = [c.x as u32, c.y as u32, c.w, c.h];
                match c.image {
                    CursorImage::Cpu => (1, p.cursor, rect),
                    CursorImage::Kgpu(bo) => (2, texture(bo).ok_or(ENOENT)?, rect),
                }
            }
        };
        // A clean slate: no context's binding survives into the frame, and the
        // frame's bindings are released after it.
        held.unbind_all();
        held.fixed = None;
        gl::bindFramebuffer(FRAMEBUFFER, 0);
        gl::viewport(0, 0, width as i32, height as i32);
        DRAW_CAPS.into_iter().for_each(|cap| gl::disable(cap));
        gl::colorMask(1, 1, 1, 1);
        gl::useProgram(p.program);
        gl::bindVertexArray(p.vertex_array);
        let pick = |on: bool, texture: u32, dummy: u32| if on { texture } else { dummy };
        let units = [
            pick(plane_integer, plane, p.dummy_integer),
            pick(!plane_integer, plane, p.dummy_float),
            pick(cursor_kind == 1, cursor, p.dummy_integer),
            pick(cursor_kind == 2, cursor, p.dummy_float),
            pick(frame.gamma, p.lut, p.dummy_integer),
        ];
        for (unit, texture) in (0u32..).zip(units) {
            gl::activeTexture(TEXTURE0 + unit);
            gl::bindTexture(TEXTURE_2D, texture);
            gl::bindSampler(unit, p.sampler);
            gl::uniform(p.uniforms[unit as usize], INT, &[unit]);
        }
        let [_, _, _, _, _, source_at, src, mode, viewport, display_height, cursor_at, cursor_rect_at, gamma] =
            p.uniforms;
        gl::uniform(source_at, INT, &[source]);
        gl::uniform(src, INT_VEC4, &frame.src);
        gl::uniform(mode, INT_VEC2, &frame.mode.map(|v| v.max(1)));
        gl::uniform(viewport, INT_VEC4, &frame.viewport);
        gl::uniform(display_height, INT, &[height]);
        gl::uniform(cursor_at, INT, &[cursor_kind]);
        gl::uniform(cursor_rect_at, INT_VEC4, &cursor_rect);
        gl::uniform(gamma, INT, &[u32::from(frame.gamma)]);
        gl::drawArrays(TRIANGLES, 0, 3);
        // Taken in the same call: the default framebuffer starts the next frame
        // as a fresh drawing buffer, and holds nothing in between.
        hand_over(frame, true);
        for unit in (0..5).rev() {
            gl::activeTexture(TEXTURE0 + unit);
            gl::bindTexture(TEXTURE_2D, 0);
            gl::bindSampler(unit, 0);
        }
        gl::useProgram(0);
        gl::bindVertexArray(0);
        gl::bindFramebuffer(FRAMEBUFFER, held.sentinel);
        Ok(true)
    }
}

/// Give the shell the frame, with the canvas's bitmap if it was `drawn`.
pub fn hand_over(frame: &Present, drawn: bool) {
    let ([w, h], [mw, mh], [vx, vy, vw, vh]) = (frame.display, frame.mode, frame.viewport);
    gl::frame(u32::from(drawn), w, h, mw, mh, vx, vy, vw, vh);
}
