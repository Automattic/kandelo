//! Uniform values (OpenGL ES 2.0.25 §2.10.4, §2.10.5, §6.1.8; slice 4b
//! Task 3): `glUniform*`, `glUniformMatrix*` and `glGetUniform*`, the
//! values each executable keeps, and the uploads a draw sends.
//!
//! Ownership: the model is authoritative. Each executable (a successful
//! link, `Arc<LinkedProgram>`) owns its `Uniforms`, kept beside it in the
//! context's table of executables the executor holds (`program::Objects`),
//! so a failed relink of the program in use leaves the old executable and
//! its values in use (§2.10.3), and a successful link starts at zero
//! (§2.10.4), sampler units included. `glUniform*` sets the executable in
//! use; `glGetUniform*` reads a program's last successful link. Neither
//! makes a kgpu call. Each value is one 32-bit word: a float's bits for
//! float and matrix types (matrices column-major), else an integer (a
//! boolean 0 or 1, a sampler its texture unit), as `kgpu_stream::uni`
//! carries it.
//!
//! - **Errors** follow §2.10.4, in this order: a transpose that is not
//!   `GL_FALSE` is `GL_INVALID_VALUE`, and so is a negative count (§2.5);
//!   with no executable in use every call is `GL_INVALID_OPERATION`;
//!   location -1 is then ignored with no error; a location the executable
//!   does not have, a command of another size, a command of another type
//!   (a boolean takes the float and the int commands of its size, a
//!   sampler only `glUniform1i{v}`), and a count above 1 for a uniform
//!   that is not an array are `GL_INVALID_OPERATION`. dEQP's negative case
//!   expects the transpose error at a location of another type, hence it
//!   comes first. A refused call changes no value.
//! - **Kandelo choices.** A sampler value outside [0,
//!   `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`) is `GL_INVALID_VALUE`, with no
//!   value changed: ES 2.0 gives the range ("Samplers") but no error,
//!   ES 3.0 §2.12.6 and WebGL 2 make it this error, and the driver must
//!   not send a unit WebGL refuses. A NULL array with a count above 0 is
//!   `GL_INVALID_VALUE`, as elsewhere in the driver; so is a NULL
//!   `glGetUniform*` result. Elements past the array's end are ignored
//!   (§2.10.4).
//! - **Queries** (§6.1.8) write the values of the one element at the
//!   location, converted as §6.1.2: a float to an int rounds to the
//!   nearest, a boolean is 0 or 1. An unlinked program or a location it
//!   does not have (-1 included) is `GL_INVALID_OPERATION`.
//! - **Uploads.** Each executable keeps a dirty bit per location. A draw
//!   calls `Context::flush_uniforms` after `Context::sync_program`; it
//!   sends one `UniformData` per run of consecutive changed elements of one
//!   uniform, inline when it has at most `uni::MAX_INLINE` values and from
//!   a staging copy otherwise, and clears the bits. A location the
//!   interface table left out (a kgpu boundary, `program::stage_program`)
//!   is never sent; the model still keeps its value. A location WebGL
//!   finds inactive is sent, and the backend ignores it.
//! - **Samplers at draw time** (§2.10.5): `Objects::sampler_conflict`
//!   names a texture unit two active samplers of different types share, for
//!   which the draw is `GL_INVALID_OPERATION`.

use super::*;
use crate::kgpu::Device;
use alloc::vec::Vec;
use kandelo_glsl::LinkedProgram;
use kgpu_stream::{UniformData, uni};

/// The location of the driver's depth uniform (ruling F11,
/// `kandelo_glsl::DEPTH_UNIFORM`) in every executable's interface table:
/// the last the stream allows.
pub(crate) const DEPTH_LOCATION: u32 = kgpu_stream::prog::MAX_UNIFORM_LOCATIONS - 1;

/// The location of the driver's blend uniform (ruling F12,
/// `kandelo_glsl::BLEND_UNIFORM`), the one before `DEPTH_LOCATION`.
pub(crate) const BLEND_LOCATION: u32 = DEPTH_LOCATION - 1;

/// The location of the driver's flip uniform (slice 5 ruling G9,
/// `kandelo_glsl::FLIP_UNIFORM`), the one before `BLEND_LOCATION`. The
/// driver's locations start here, so no program's own location reaches
/// them (`program::stage_program` leaves those out).
pub(crate) const FLIP_LOCATION: u32 = BLEND_LOCATION - 1;

/// The texture units a sampler may select: `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`.
const UNITS: u32 = state::TEXTURE_UNITS as u32;

/// What a command loads (§2.10.4): `n` floats, `n` integers, or an `n`x`n`
/// matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Float,
    Int,
    Matrix,
}

/// The class of a uniform's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Float,
    Int,
    Bool,
    Matrix,
    Sampler,
}

fn class(ty: GLenum) -> Class {
    match ty {
        GL_INT | GL_INT_VEC2 | GL_INT_VEC3 | GL_INT_VEC4 => Class::Int,
        GL_BOOL | GL_BOOL_VEC2 | GL_BOOL_VEC3 | GL_BOOL_VEC4 => Class::Bool,
        GL_FLOAT_MAT2 | GL_FLOAT_MAT3 | GL_FLOAT_MAT4 => Class::Matrix,
        GL_SAMPLER_2D | GL_SAMPLER_CUBE | GL_SAMPLER_EXTERNAL_OES => Class::Sampler,
        _ => Class::Float,
    }
}

/// Whether a command loading `n` of `kind` per element matches a uniform
/// of `ty` (§2.10.4).
fn accepts(ty: GLenum, kind: Kind, n: u32) -> bool {
    let components = uni::components(ty).unwrap_or(0);
    match (class(ty), kind) {
        (Class::Float, Kind::Float) | (Class::Int, Kind::Int) => n == components,
        (Class::Bool, Kind::Float | Kind::Int) => n == components,
        (Class::Matrix, Kind::Matrix) => n * n == components,
        (Class::Sampler, Kind::Int) => n == 1,
        _ => false,
    }
}

/// One active uniform with locations.
#[derive(Clone, Copy, Debug)]
struct Slot {
    ty: GLenum,
    /// Its elements (1 for a uniform that is not an array).
    size: u32,
    is_array: bool,
    /// The location of element 0.
    location: u32,
    /// The word of element 0 in `Uniforms::values`.
    offset: u32,
    /// Words per element.
    components: u32,
}

/// One executable's uniform values (module docs), zero at its link.
#[derive(Debug, Default)]
pub struct Uniforms {
    /// The active uniforms that have locations, in reflection order.
    slots: Vec<Slot>,
    /// Each location's slot.
    at: Vec<u32>,
    values: Vec<u32>,
    /// Bit `l`: location `l` changed since the last upload.
    dirty: Vec<u64>,
    any_dirty: bool,
    /// Bit `l`: location `l` is in the executor's interface table.
    named: Vec<u64>,
    /// The driver's depth uniform as last uploaded to this executable
    /// (`Context::flush_driver_uniforms`); `None` before its first draw,
    /// when WebGL holds zero.
    depth: Option<[u32; 4]>,
    /// The driver's blend uniform, the same way.
    blend: Option<[u32; 4]>,
    /// The driver's flip uniform, the same way.
    flip: Option<[u32; 4]>,
}

fn bit(bits: &[u64], i: u32) -> bool {
    bits[(i / 64) as usize] & (1 << (i % 64)) != 0
}

fn set_bit(bits: &mut [u64], i: u32) {
    bits[(i / 64) as usize] |= 1 << (i % 64);
}

impl Uniforms {
    /// The zeroed values of `linked`'s uniforms, `named` being the
    /// locations the interface table sends (sorted). `Err(None)` without
    /// memory; `Err(Some(why))` if the linked program breaks an invariant
    /// this model relies on, a driver defect the caller reports as such.
    pub(crate) fn new(linked: &LinkedProgram, named: impl Iterator<Item = u32>) -> Result<Uniforms, Option<&'static str>> {
        let locations = linked.uniform_locations;
        let mut u = Uniforms::default();
        let words = (locations as usize).div_ceil(64);
        u.at.try_reserve_exact(locations as usize).map_err(|_| None)?;
        u.dirty.try_reserve_exact(words).map_err(|_| None)?;
        u.named.try_reserve_exact(words).map_err(|_| None)?;
        u.dirty.resize(words, 0);
        u.named.resize(words, 0);
        let mut offset: u32 = 0;
        for a in linked.uniforms.iter().filter(|a| a.location_base >= 0) {
            let components = uni::components(exec_type(a.ty)).ok_or(Some("an active uniform has no kgpu uniform type"))?;
            let size = a.size.max(1) as u32;
            u.slots.try_reserve(1).map_err(|_| None)?;
            let slot = u.slots.len() as u32;
            // Locations are dense and in reflection order (`kandelo_glsl`
            // assigns them so); `at` is indexed by location, so anything
            // else would make every later lookup wrong.
            if u.at.len() as u32 != a.location_base as u32 {
                return Err(Some("uniform locations are not dense in reflection order"));
            }
            u.slots.push(Slot { ty: a.ty, size, is_array: a.is_array, location: a.location_base as u32, offset, components });
            u.at.extend(core::iter::repeat_n(slot, size as usize));
            offset = size
                .checked_mul(components)
                .and_then(|n| offset.checked_add(n))
                .ok_or(Some("uniform storage overflows"))?;
        }
        if u.at.len() as u32 != locations {
            return Err(Some("the linked program's location count disagrees with its uniforms"));
        }
        u.values.try_reserve_exact(offset as usize).map_err(|_| None)?;
        u.values.resize(offset as usize, 0);
        for l in named.filter(|&l| l < locations) {
            set_bit(&mut u.named, l);
        }
        Ok(u)
    }

    /// The GL type of the element at `location`, if the executable has it.
    pub(crate) fn type_at(&self, location: u32) -> Option<GLenum> {
        let slot = *self.at.get(location as usize)?;
        Some(self.slots[slot as usize].ty)
    }

    /// The slot and element of `location`, if the executable has it.
    fn element(&self, location: GLint) -> Option<(&Slot, u32)> {
        let l = u32::try_from(location).ok()?;
        let slot = &self.slots[*self.at.get(l as usize)? as usize];
        Some((slot, l - slot.location))
    }

    /// Each active sampler element's (type, unit), in location order.
    pub(crate) fn sampler_units(&self) -> impl Iterator<Item = (GLenum, u32)> + '_ {
        self.slots
            .iter()
            .filter(|s| class(s.ty) == Class::Sampler)
            .flat_map(|s| self.values[s.offset as usize..(s.offset + s.size) as usize].iter().map(move |&unit| (s.ty, unit)))
    }

    /// §2.10.4's checks and the write of `count` elements from `location`,
    /// `word(i, class)` giving value `i` of the call as the uniform's word.
    /// Location -1 is the caller's to ignore.
    fn set(
        &mut self,
        location: GLint,
        kind: Kind,
        n: u32,
        count: u32,
        null: bool,
        word: impl Fn(usize, Class) -> u32,
    ) -> Result<(), GLenum> {
        let (slot, element) = self.element(location).ok_or(GL_INVALID_OPERATION)?;
        let slot = *slot;
        if !accepts(slot.ty, kind, n) || (count > 1 && !slot.is_array) {
            return Err(GL_INVALID_OPERATION);
        }
        if count == 0 {
            return Ok(());
        }
        if null {
            return Err(GL_INVALID_VALUE);
        }
        // Elements past the array's end are ignored.
        let written = count.min(slot.size - element);
        let class = class(slot.ty);
        let values = (written * slot.components) as usize;
        if class == Class::Sampler && (0..values).any(|i| word(i, class) >= UNITS) {
            return Err(GL_INVALID_VALUE);
        }
        let start = (slot.offset + element * slot.components) as usize;
        for (i, out) in self.values[start..start + values].iter_mut().enumerate() {
            *out = word(i, class);
        }
        for e in element..element + written {
            set_bit(&mut self.dirty, slot.location + e);
        }
        self.any_dirty = true;
        Ok(())
    }

    /// The type and words of the element at `location`, if the executable
    /// has it.
    fn get(&self, location: GLint) -> Option<(GLenum, &[u32])> {
        let (slot, element) = self.element(location)?;
        let start = (slot.offset + element * slot.components) as usize;
        Some((slot.ty, &self.values[start..start + slot.components as usize]))
    }

    /// The uploads of the changed locations (module docs), in location
    /// order: each run's location, count, type and words; `None` without
    /// memory. The bits are cleared by `uploaded`.
    fn runs(&self) -> Option<Vec<(u32, u32, GLenum, &[u32])>> {
        let mut runs = Vec::new();
        for s in &self.slots {
            let mut e = 0;
            while e < s.size {
                let sendable = |e: u32| bit(&self.dirty, s.location + e) && bit(&self.named, s.location + e);
                if !sendable(e) {
                    e += 1;
                    continue;
                }
                let first = e;
                while e < s.size && sendable(e) {
                    e += 1;
                }
                let start = (s.offset + first * s.components) as usize;
                let end = (s.offset + e * s.components) as usize;
                runs.try_reserve(1).ok()?;
                runs.push((s.location + first, e - first, exec_type(s.ty), &self.values[start..end]));
            }
        }
        Some(runs)
    }

    /// Every location is uploaded or left out: nothing is dirty.
    fn uploaded(&mut self) {
        self.dirty.iter_mut().for_each(|w| *w = 0);
        self.any_dirty = false;
    }
}

/// The lowest texture unit two of these active samplers of different types
/// share (§2.10.5), if any.
pub(crate) fn sampler_conflict(units: impl Iterator<Item = (GLenum, u32)>) -> Option<GLuint> {
    // Bit u of each: a sampler2D, a samplerCube, a samplerExternalOES on
    // unit u (all units are below 32, `UNITS`, which `Uniforms::set`
    // keeps). GL_OES_EGL_image_external's external target is a third
    // texture target of each unit.
    let mut by_type = [0u64; 3];
    for (ty, unit) in units {
        by_type[sampler_slot(ty)] |= 1u64 << unit.min(63);
    }
    let [flat, cube, external] = by_type;
    let shared = (flat & cube) | (flat & external) | (cube & external);
    (shared != 0).then(|| shared.trailing_zeros())
}

/// The type the stream names a uniform of `ty` by (`kgpu_stream::uni`): a
/// `samplerExternalOES` is a `sampler2D` there, as the shader translator
/// emits it and the executor holds its texture (GL_OES_EGL_image_external,
/// `texture::exec_target`); every other type is itself.
pub(crate) fn exec_type(ty: GLenum) -> GLenum {
    if ty == GL_SAMPLER_EXTERNAL_OES { GL_SAMPLER_2D } else { ty }
}

/// The index of a sampler type's texture target (`state::texture_slot`):
/// 0 for `sampler2D`, 1 for `samplerCube`, 2 for `samplerExternalOES`.
pub(crate) fn sampler_slot(ty: GLenum) -> usize {
    match ty {
        GL_SAMPLER_CUBE => 1,
        GL_SAMPLER_EXTERNAL_OES => 2,
        _ => 0,
    }
}

impl program::Objects {
    /// The texture unit two active samplers of different types of the
    /// executable in use share, for which a draw is `GL_INVALID_OPERATION`
    /// (§2.10.5); `None` when they do not, or with no executable.
    pub fn sampler_conflict(&self) -> Option<GLuint> {
        sampler_conflict(self.executable_uniforms()?.sampler_units())
    }
}

/// The value words a C array of `count` elements of `n` values holds.
#[derive(Clone, Copy)]
enum Input {
    Floats(*const GLfloat),
    Ints(*const GLint),
}

impl Input {
    fn is_null(self) -> bool {
        match self {
            Input::Floats(p) => p.is_null(),
            Input::Ints(p) => p.is_null(),
        }
    }

    /// Value `i` as a uniform of `class` holds it: a boolean is 1 unless
    /// the value is 0 or 0.0 (§2.10.4), so -0.0 is false and NaN true.
    ///
    /// # Safety
    /// The array holds at least `i + 1` values.
    unsafe fn word(self, i: usize, class: Class) -> u32 {
        match self {
            // SAFETY: as the contract says.
            Input::Floats(p) => {
                let v = unsafe { p.add(i).read_unaligned() };
                if class == Class::Bool { u32::from(v != 0.0) } else { v.to_bits() }
            }
            Input::Ints(p) => {
                let v = unsafe { p.add(i).read_unaligned() };
                if class == Class::Bool { u32::from(v != 0) } else { v as u32 }
            }
        }
    }
}

/// `glUniform*` and `glUniformMatrix*` (module docs): `count` elements of
/// `n` values each (`n`x`n` for a matrix) from `input`.
///
/// # Safety
/// `input` is NULL or readable for `count` elements.
unsafe fn uniform(g: &mut impl Gpu, location: GLint, kind: Kind, n: u32, count: GLsizei, transpose: bool, input: Input) {
    with_context(g, |c, _| {
        let result = (|| {
            if transpose || count < 0 {
                return Err(GL_INVALID_VALUE);
            }
            let uniforms = c.gl.programs().executable_uniforms_mut().ok_or(GL_INVALID_OPERATION)?;
            if location == -1 {
                return Ok(());
            }
            // SAFETY: `set` reads only the values of the elements it
            // writes, at most `count`, and not through NULL.
            uniforms.set(location, kind, n, count as u32, input.is_null(), |i, class| unsafe { input.word(i, class) })
        })();
        if let Err(error) = result {
            c.gl.set_error(error);
        }
    });
}

/// `glUniform{1234}f` (§2.10.4): the first `n` of `v`.
pub fn uniform_f(g: &mut impl Gpu, location: GLint, n: usize, v: [GLfloat; 4]) {
    // SAFETY: `v` holds 4 >= n values.
    unsafe { uniform(g, location, Kind::Float, n as u32, 1, false, Input::Floats(v.as_ptr())) }
}

/// `glUniform{1234}i` (§2.10.4): the first `n` of `v`.
pub fn uniform_i(g: &mut impl Gpu, location: GLint, n: usize, v: [GLint; 4]) {
    // SAFETY: `v` holds 4 >= n values.
    unsafe { uniform(g, location, Kind::Int, n as u32, 1, false, Input::Ints(v.as_ptr())) }
}

/// `glUniform{1234}fv` (§2.10.4).
///
/// # Safety
/// `value` is NULL or readable for `count * n` floats.
pub unsafe fn uniform_fv(g: &mut impl Gpu, location: GLint, n: usize, count: GLsizei, value: *const GLfloat) {
    unsafe { uniform(g, location, Kind::Float, n as u32, count, false, Input::Floats(value)) }
}

/// `glUniform{1234}iv` (§2.10.4).
///
/// # Safety
/// `value` is NULL or readable for `count * n` integers.
pub unsafe fn uniform_iv(g: &mut impl Gpu, location: GLint, n: usize, count: GLsizei, value: *const GLint) {
    unsafe { uniform(g, location, Kind::Int, n as u32, count, false, Input::Ints(value)) }
}

/// `glUniformMatrix{234}fv` (§2.10.4): `transpose` must be `GL_FALSE`.
///
/// # Safety
/// `value` is NULL or readable for `count * n * n` floats.
pub unsafe fn uniform_matrix_fv(
    g: &mut impl Gpu,
    location: GLint,
    n: usize,
    count: GLsizei,
    transpose: GLboolean,
    value: *const GLfloat,
) {
    unsafe { uniform(g, location, Kind::Matrix, n as u32, count, transpose != GL_FALSE, Input::Floats(value)) }
}

/// `glGetUniform{f,i}v` (§6.1.8): the words of the element at `location`
/// of `program`'s last successful link, each written by `out(i, class,
/// word)`.
fn get_uniform_bounded(
    g: &mut impl Gpu,
    program: GLuint,
    location: GLint,
    buf_size: Option<GLsizei>,
    null: bool,
    mut out: impl FnMut(usize, Class, u32),
) {
    with_context(g, |c, _| {
        let result = (|| {
            let uniforms = c.gl.programs().program_uniforms(program)?;
            let (ty, words) = uniforms.get(location).ok_or(GL_INVALID_OPERATION)?;
            // EXT_robustness's bound: a uniform larger than `buf_size`
            // bytes (every component is 4, float or int) is
            // `GL_INVALID_OPERATION`, and nothing is written.
            if let Some(size) = buf_size {
                if size < 0 || (size as usize) < 4 * words.len() {
                    return Err(GL_INVALID_OPERATION);
                }
            }
            if null {
                return Err(GL_INVALID_VALUE);
            }
            for (i, &w) in words.iter().enumerate() {
                out(i, class(ty), w);
            }
            Ok(())
        })();
        if let Err(error) = result {
            c.gl.set_error(error);
        }
    });
}

/// `glGetUniformfv` (§6.1.8) and, with `buf_size`, `glGetnUniformfvEXT`.
///
/// # Safety
/// `params` is NULL or writable for as many floats as the uniform's type
/// has, or with `buf_size` for that many bytes.
unsafe fn get_uniform_fv_bounded(g: &mut impl Gpu, program: GLuint, location: GLint, buf_size: Option<GLsizei>, params: *mut GLfloat) {
    get_uniform_bounded(g, program, location, buf_size, params.is_null(), |i, class, w| {
        let v = match class {
            Class::Float | Class::Matrix => f32::from_bits(w),
            Class::Int | Class::Sampler => w as i32 as f32,
            Class::Bool => w as f32,
        };
        // SAFETY: as the contract says; a bound was checked above.
        unsafe { params.add(i).write_unaligned(v) }
    })
}

/// `glGetUniformiv` (§6.1.8; a float rounds to the nearest integer,
/// §6.1.2) and, with `buf_size`, `glGetnUniformivEXT`.
///
/// # Safety
/// As `get_uniform_fv_bounded`, for integers.
unsafe fn get_uniform_iv_bounded(g: &mut impl Gpu, program: GLuint, location: GLint, buf_size: Option<GLsizei>, params: *mut GLint) {
    get_uniform_bounded(g, program, location, buf_size, params.is_null(), |i, class, w| {
        let v = match class {
            Class::Float | Class::Matrix => state::round_to_int(f32::from_bits(w)),
            Class::Int | Class::Sampler | Class::Bool => w as i32,
        };
        // SAFETY: as the contract says; a bound was checked above.
        unsafe { params.add(i).write_unaligned(v) }
    })
}

/// `glGetUniformfv` (§6.1.8).
///
/// # Safety
/// `params` is NULL or writable for as many floats as the uniform's type
/// has.
pub unsafe fn get_uniform_fv(g: &mut impl Gpu, program: GLuint, location: GLint, params: *mut GLfloat) {
    unsafe { get_uniform_fv_bounded(g, program, location, None, params) }
}

/// `glGetUniformiv` (§6.1.8): a float rounds to the nearest integer
/// (§6.1.2).
///
/// # Safety
/// `params` is NULL or writable for as many integers as the uniform's type
/// has.
pub unsafe fn get_uniform_iv(g: &mut impl Gpu, program: GLuint, location: GLint, params: *mut GLint) {
    unsafe { get_uniform_iv_bounded(g, program, location, None, params) }
}

/// `glGetnUniformfvEXT` (EXT_robustness).
///
/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
pub unsafe fn getn_uniform_fv(g: &mut impl Gpu, program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLfloat) {
    unsafe { get_uniform_fv_bounded(g, program, location, Some(buf_size), params) }
}

/// `glGetnUniformivEXT` (EXT_robustness).
///
/// # Safety
/// `params` is NULL or writable for `buf_size` bytes.
pub unsafe fn getn_uniform_iv(g: &mut impl Gpu, program: GLuint, location: GLint, buf_size: GLsizei, params: *mut GLint) {
    unsafe { get_uniform_iv_bounded(g, program, location, Some(buf_size), params) }
}

impl Context {
    /// What a draw sends for the driver's uniforms after `sync_program`,
    /// each uploaded inline to the executable in use only when its value
    /// differs from what that executable holds. A new executable's first
    /// draw uploads both, since WebGL starts them at zero.
    ///
    /// - The depth uniform (ruling F11): GLES's depth range as set (near,
    ///   far and `far - near`, GLSL ES 1.00 §7.5's `gl_DepthRange`), and
    ///   the sign the emitted vertex shader multiplies `gl_Position.z` by:
    ///   -1 when near is past far, which `State::draw_state` sends WebGL
    ///   ordered, else 1.
    /// - The blend uniform (ruling F12): the constant source RGB factor
    ///   `State::blend_fold` sends WebGL as `GL_ONE`, which the emitted
    ///   fragment shader multiplies its color, clamped to the draw
    ///   target's bounds, by, else 1s.
    pub(crate) fn flush_driver_uniforms(&mut self, dev: &mut impl Device, call: &'static str) {
        let [near, far] = self.gl.depth_range_set();
        let sign: f32 = if near > far { -1.0 } else { 1.0 };
        let depth = [near, far, far - near, sign].map(f32::to_bits);
        let blend = self.gl.blend_fold().1.map(f32::to_bits);
        // The draw-target uniform (slice 5 ruling G9): .xy are (-1, H)
        // while the draw target is a window surface of height H, else
        // (1, 0). .zw bound the fragment color: [0, 1] for a fixed-point
        // color buffer (§4.1.8), and every finite float for a
        // floating-point one, which GL does not clamp
        // (GL_EXT_color_buffer_half_float §3.8.2; Rust GPU slice 6). One
        // 16-byte upload when any of them changes.
        let (lo, hi) = if self.gl.draw_target_float() { (-f32::MAX, f32::MAX) } else { (0.0, 1.0) };
        let flip = match self.gl.flip_height() {
            Some(height) => [-1.0, height as f32, lo, hi],
            None => [1.0, 0.0, lo, hi],
        }
        .map(f32::to_bits);
        self.flush_driver_uniform(dev, call, FLIP_LOCATION, flip, |u| &mut u.flip);
        self.flush_driver_uniform(dev, call, BLEND_LOCATION, blend, |u| &mut u.blend);
        self.flush_driver_uniform(dev, call, DEPTH_LOCATION, depth, |u| &mut u.depth);
    }

    /// Uploads `want` to the driver's `vec4` uniform at `location` of the
    /// executable in use unless `held` (its record of the last upload)
    /// already has it.
    fn flush_driver_uniform(
        &mut self,
        dev: &mut impl Device,
        call: &'static str,
        location: u32,
        want: [u32; 4],
        held: fn(&mut Uniforms) -> &mut Option<[u32; 4]>,
    ) {
        let Some(program) = self.gl.programs().executable_sent().map(|(p, _)| p) else { return };
        let Some(uniforms) = self.gl.programs().executable_uniforms_mut() else { return };
        if *held(uniforms) == Some(want) {
            return;
        }
        *held(uniforms) = Some(want);
        let mut data = [0u32; uni::MAX_INLINE as usize];
        data[..4].copy_from_slice(&want);
        let upload = UniformData { program, location, count: 1, type_: GL_FLOAT_VEC4, src: uni::INLINE, data, src_offset: 0 };
        self.push(dev, call, Command::UniformData(upload));
    }

    /// What a draw sends for the uniforms after `sync_program` (module
    /// docs): the changed locations of the executable in use, uploaded to
    /// it. `GL_OUT_OF_MEMORY` if a staging copy cannot be made; then
    /// nothing is sent and the locations stay changed.
    pub(crate) fn flush_uniforms(&mut self, dev: &mut impl Device, call: &'static str) -> Result<(), GLenum> {
        let o = self.gl.programs();
        let Some((program, uniforms)) = o.executable_sent() else { return Ok(()) };
        if !uniforms.any_dirty {
            return Ok(());
        }
        // The runs, copied out of the model (fallibly) so that staging can
        // reclaim retired submissions; then each upload, with its staging
        // copy if its values are not inline.
        let mut owned: Vec<(u32, u32, GLenum, Vec<u32>)> = Vec::new();
        let runs = uniforms.runs().ok_or(GL_OUT_OF_MEMORY)?;
        owned.try_reserve_exact(runs.len()).map_err(|_| GL_OUT_OF_MEMORY)?;
        for (location, count, type_, words) in runs {
            let mut copy = Vec::new();
            copy.try_reserve_exact(words.len()).map_err(|_| GL_OUT_OF_MEMORY)?;
            copy.extend_from_slice(words);
            owned.push((location, count, type_, copy));
        }
        let mut uploads: Vec<(UniformData, Option<Vec<u8>>)> = Vec::new();
        uploads.try_reserve_exact(owned.len()).map_err(|_| GL_OUT_OF_MEMORY)?;
        for (location, count, type_, words) in owned {
            let mut data = [0u32; uni::MAX_INLINE as usize];
            let staged = if words.len() <= data.len() {
                data[..words.len()].copy_from_slice(&words);
                None
            } else {
                let bytes = self.stage(dev, || {
                    let mut out = format::staging(4 * words.len())?;
                    out.extend(words.iter().flat_map(|w| w.to_le_bytes()));
                    Some(out)
                })?;
                Some(bytes)
            };
            uploads.push((UniformData { program, location, count, type_, src: uni::INLINE, data, src_offset: 0 }, staged));
        }
        for (upload, staged) in uploads {
            match staged {
                None => self.push(dev, call, Command::UniformData(upload)),
                Some(bytes) => {
                    self.push_upload(dev, call, |src, src_offset| Command::UniformData(UniformData { src, src_offset, ..upload }), bytes)
                }
            }
        }
        if let Some(uniforms) = self.gl.programs().executable_uniforms_mut() {
            uniforms.uploaded();
        }
        Ok(())
    }
}
