//! Sampler objects (ES 3.0.6 §3.8.2): `glGenSamplers`,
//! `glDeleteSamplers`, `glIsSampler`, `glBindSampler`,
//! `glSamplerParameter*` and `glGetSamplerParameter*`.
//!
//! Ownership: each `Sampler` holds the sampler state of Table 6.10's
//! sampler part, the same state a texture holds for itself
//! (`Texture::own_sampling`), and `State` holds the samplers by name with
//! each unit's binding. The model is authoritative: every error is
//! decided here and every query answered from it with no kgpu call. A
//! unit with a sampler bound samples its texture with the sampler's state
//! instead of the texture's own; that includes completeness (§3.8.13),
//! the kind of value the texture returns (a depth texture compares as the
//! sampler says), and so the black texture an incomplete one samples
//! (`State::sync_samplers`). A texture's swizzle and level range are not
//! sampler state and stay the texture's.
//!
//! What reaches the executor is lowered here, as for textures:
//!
//! - A sampler gets an executor sampler the first time a unit is bound
//!   to it (`SamplerCreate`, then each parameter that differs from the
//!   initial ones), and after that each change (`SamplerParam`). The
//!   executor holds at most `tex::MAX_SAMPLERS` samplers per context; a
//!   bind that would need another is `GL_OUT_OF_MEMORY`.
//! - Which sampling state each unit a draw samples uses is decided at
//!   the draw (`SamplerBind`): the unit's sampler where one is bound and
//!   the unit samples a complete texture, else 0, the texture's own. A
//!   unit sampling the executor's black texture takes 0 too: the black
//!   texture of each kind holds the state its kind needs (a shadow one
//!   compares), which a sampler object of the program's would override.
//!
//! WebGL 2 has the same sampler objects with the same parameters and
//! initial values (WebGL 2.0 §3.7.15), so the executor's sampler is the
//! model's. An EGLImage sibling keeps its own parameters on a sampler
//! object of the backend's, since its WebGL texture object is the
//! image's shared storage; a sampler of the program's bound on its unit
//! replaces that one, as ES 3.0 replaces any texture's own state. That
//! samples only the image's level, as OES_EGL_image requires: a
//! sibling has level 0 alone, so with a mipmapping filter it is complete
//! only when 1x1, where WebGL's mipmap chain of the shared texture also
//! ends at level 0, and the driver binds the black texture otherwise;
//! with any other filter WebGL samples the level_base image, which is
//! level 0 because the driver refuses a level range on an image's source
//! and its siblings. The sampler's level of detail range therefore
//! reaches no other level of the shared texture.
//!
//! Sampler names are context state here: an EGL share context is refused
//! (`EGL_BAD_MATCH`), so no other context can name them.

use super::state::{ExecNames, TEXTURE_UNITS, Value};
use super::texture::ParamValue;
use super::*;
use alloc::vec::Vec;
use kgpu_stream::tex;

/// The sampler state of ES 3.0.6 Table 6.10, which a sampler object holds
/// and a texture holds for itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerParams {
    pub min_filter: GLenum,
    pub mag_filter: GLenum,
    pub wrap_s: GLenum,
    pub wrap_t: GLenum,
    pub wrap_r: GLenum,
    pub min_lod: f32,
    pub max_lod: f32,
    pub compare_mode: GLenum,
    pub compare_func: GLenum,
}

/// Table 6.10's initial values, a new WebGL 2 sampler's too.
pub const SAMPLER_INITIAL: SamplerParams = SamplerParams {
    min_filter: GL_NEAREST_MIPMAP_LINEAR,
    mag_filter: GL_LINEAR,
    wrap_s: GL_REPEAT,
    wrap_t: GL_REPEAT,
    wrap_r: GL_REPEAT,
    min_lod: -1000.0,
    max_lod: 1000.0,
    compare_mode: GL_NONE,
    compare_func: GL_LEQUAL,
};

impl SamplerParams {
    /// The minification filter uses mipmaps (§3.8.10).
    pub fn mipmapping(&self) -> bool {
        !matches!(self.min_filter, GL_NEAREST | GL_LINEAR)
    }

    /// Each parameter with its value word as `SamplerParam` carries it: a
    /// level of detail as its float's bits (`tex::param_is_float`).
    fn words(&self) -> [(GLenum, u32); 9] {
        [
            (tex::TEXTURE_MIN_FILTER, self.min_filter),
            (tex::TEXTURE_MAG_FILTER, self.mag_filter),
            (tex::TEXTURE_WRAP_S, self.wrap_s),
            (tex::TEXTURE_WRAP_T, self.wrap_t),
            (tex::TEXTURE_WRAP_R, self.wrap_r),
            (tex::TEXTURE_MIN_LOD, self.min_lod.to_bits()),
            (tex::TEXTURE_MAX_LOD, self.max_lod.to_bits()),
            (tex::TEXTURE_COMPARE_MODE, self.compare_mode),
            (tex::TEXTURE_COMPARE_FUNC, self.compare_func),
        ]
    }

    /// The value of `pname`, a sampler object's parameter
    /// (`tex::sampler_param`), for `glGetSamplerParameter*`.
    fn value(&self, pname: GLenum) -> Value {
        let word = self.words().into_iter().find(|&(p, _)| p == pname).map_or(0, |(_, w)| w);
        if tex::param_is_float(pname) {
            Value::float(f32::from_bits(word))
        } else {
            Value::int(word as i32)
        }
    }

    /// Sets `pname`, a sampler object's parameter, to `value`:
    /// `GL_INVALID_ENUM` for a value of an enum parameter outside Table
    /// 3.16's (§3.8.2 takes its values from §3.8.7). A level of detail
    /// takes any float.
    fn set(&mut self, pname: GLenum, value: ParamValue) -> Result<(), GLenum> {
        if tex::param_is_float(pname) {
            let f = value.float();
            if pname == tex::TEXTURE_MIN_LOD { self.min_lod = f } else { self.max_lod = f }
            return Ok(());
        }
        let v = value.enumerant().filter(|&v| tex::param_valid(pname, v)).ok_or(GL_INVALID_ENUM)?;
        match pname {
            tex::TEXTURE_MIN_FILTER => self.min_filter = v,
            tex::TEXTURE_MAG_FILTER => self.mag_filter = v,
            tex::TEXTURE_WRAP_S => self.wrap_s = v,
            tex::TEXTURE_WRAP_T => self.wrap_t = v,
            tex::TEXTURE_WRAP_R => self.wrap_r = v,
            tex::TEXTURE_COMPARE_MODE => self.compare_mode = v,
            _ => self.compare_func = v,
        }
        Ok(())
    }
}

/// A sampler object, and what its executor sampler holds.
#[derive(Clone, Debug)]
pub struct Sampler {
    params: SamplerParams,
    /// The executor's name for it, once a unit was bound to it.
    exec: Option<u32>,
    /// The parameters the executor sampler has.
    sent: SamplerParams,
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new()
    }
}

impl Sampler {
    pub fn new() -> Self {
        Self { params: SAMPLER_INITIAL, exec: None, sent: SAMPLER_INITIAL }
    }

    pub fn params(&self) -> &SamplerParams {
        &self.params
    }

    /// Its executor sampler's name, if it has one.
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    /// The commands that give it its executor sampler, named by `names`,
    /// if it has none yet: `SamplerCreate`, then each parameter that
    /// differs from the initial ones. The caller has checked that `names`
    /// is not full.
    pub(crate) fn ensure_exec(&mut self, names: &mut ExecNames, out: &mut Vec<Command>) -> u32 {
        if let Some(exec) = self.exec {
            return exec;
        }
        let exec = names.take();
        self.exec = Some(exec);
        self.sent = SAMPLER_INITIAL;
        out.push(Command::SamplerCreate { sampler: exec });
        self.sync(out);
        exec
    }

    /// The `SamplerParam` records that bring the executor sampler to the
    /// model's parameters, if it has one; a level of detail is compared by
    /// its bits, so a NaN is sent once.
    fn sync(&mut self, out: &mut Vec<Command>) {
        let Some(exec) = self.exec else { return };
        for ((pname, value), (_, had)) in self.params.words().into_iter().zip(self.sent.words()) {
            if value != had {
                out.push(Command::SamplerParam { sampler: exec, pname, value });
            }
        }
        self.sent = self.params;
    }
}

/// Runs `f` on an ES 3.0 context, recording the error it returns; an ES
/// 2.0 context records `GL_INVALID_OPERATION` (`require_es3`).
fn sampler_call<G: Gpu, R>(
    g: &mut G,
    f: impl FnOnce(&mut Context, &mut G::Dev) -> Result<R, GLenum>,
) -> Option<R> {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return None;
        }
        f(c, dev).map_err(|error| c.gl.set_error(error)).ok()
    })
    .flatten()
}

fn push_all(c: &mut Context, dev: &mut impl Device, call: &'static str, commands: Vec<Command>) {
    for command in commands {
        c.push(dev, call, command);
    }
}

/// `glGenSamplers` (ES 3.0.6 §3.8.2): `n` unused names, each a new sampler
/// object with the initial state, so `glIsSampler` is true of it at once.
/// A negative `n` is `GL_INVALID_VALUE`.
///
/// # Safety
/// `samplers` is NULL or writable for `n` names.
pub unsafe fn gen_samplers(g: &mut impl Gpu, n: GLsizei, samplers: *mut GLuint) {
    sampler_call(g, |c, _| {
        if n < 0 {
            return Err(GL_INVALID_VALUE);
        }
        // GLES leaves a NULL array undefined; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if samplers.is_null() && n > 0 {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = c.gl.create_sampler();
            // SAFETY: the caller's array holds n names.
            unsafe { samplers.add(i).write(name) };
        }
        Ok(())
    });
}

/// `glDeleteSamplers` (§3.8.2): 0 and names that are no sampler are
/// ignored; a sampler bound to units is unbound from each first, as
/// `glBindSampler` of 0 would. A negative `n` is `GL_INVALID_VALUE`.
///
/// # Safety
/// `samplers` is NULL or readable for `n` names.
pub unsafe fn delete_samplers(g: &mut impl Gpu, n: GLsizei, samplers: *const GLuint) {
    const CALL: &str = "glDeleteSamplers";
    sampler_call(g, |c, dev| {
        if n < 0 {
            return Err(GL_INVALID_VALUE);
        }
        if samplers.is_null() && n > 0 {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { samplers.add(i).read_unaligned() };
            if let Some(exec) = c.gl.delete_sampler(name) {
                c.push(dev, CALL, Command::SamplerDestroy { sampler: exec });
            }
        }
        Ok(())
    });
}

/// `glIsSampler` (§6.1.5): whether `sampler` names a sampler object.
pub fn is_sampler(g: &mut impl Gpu, sampler: GLuint) -> GLboolean {
    let exists = sampler_call(g, |c, _| Ok(c.gl.sampler(sampler).is_some()));
    if exists == Some(true) { GL_TRUE } else { GL_FALSE }
}

/// `glBindSampler` (§3.8.2): a unit past
/// `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS` is `GL_INVALID_VALUE`, and a
/// nonzero name that is no sampler object (never generated, or deleted)
/// `GL_INVALID_OPERATION`. Binding 0 leaves the unit with none.
pub fn bind_sampler(g: &mut impl Gpu, unit: GLuint, sampler: GLuint) {
    const CALL: &str = "glBindSampler";
    sampler_call(g, |c, dev| {
        if unit as usize >= TEXTURE_UNITS {
            return Err(GL_INVALID_VALUE);
        }
        if sampler != 0 {
            let (s, names) = c.gl.sampler_and_names(sampler).ok_or(GL_INVALID_OPERATION)?;
            if s.exec().is_none() && names.full() {
                return Err(GL_OUT_OF_MEMORY);
            }
            let mut commands = Vec::new();
            s.ensure_exec(names, &mut commands);
            push_all(c, dev, CALL, commands);
        }
        c.gl.bind_unit_sampler(unit as usize, sampler);
        Ok(())
    });
}

/// `glSamplerParameter{if}[v]` (§3.8.2): `GL_INVALID_OPERATION` for a
/// name that is no sampler object, then `GL_INVALID_ENUM` for a `pname`
/// a sampler object does not have (a swizzle, a level range, or any
/// texture-only or unknown one, `tex::sampler_param`) or a value outside
/// its legal ones. `value` is `None` for a NULL array, which GLES leaves
/// undefined: `GL_INVALID_VALUE` (a Kandelo choice, as for
/// `glTexParameteriv`).
pub(crate) fn sampler_parameter(g: &mut impl Gpu, sampler: GLuint, pname: GLenum, value: Option<ParamValue>) {
    const CALL: &str = "glSamplerParameter";
    sampler_call(g, |c, dev| {
        let (s, _) = c.gl.sampler_and_names(sampler).ok_or(GL_INVALID_OPERATION)?;
        if !tex::sampler_param(pname) {
            return Err(GL_INVALID_ENUM);
        }
        s.params.set(pname, value.ok_or(GL_INVALID_VALUE)?)?;
        let mut commands = Vec::new();
        s.sync(&mut commands);
        push_all(c, dev, CALL, commands);
        Ok(())
    });
}

/// `glSamplerParameteri` and `glSamplerParameteriv`.
pub fn sampler_parameter_i(g: &mut impl Gpu, sampler: GLuint, pname: GLenum, param: Option<GLint>) {
    sampler_parameter(g, sampler, pname, param.map(ParamValue::Int));
}

/// `glSamplerParameterf` and `glSamplerParameterfv`.
pub fn sampler_parameter_f(g: &mut impl Gpu, sampler: GLuint, pname: GLenum, param: Option<GLfloat>) {
    sampler_parameter(g, sampler, pname, param.map(ParamValue::Float));
}

/// `glGetSamplerParameter{if}v` (§6.1.5): the parameter's value, or `None`
/// after recording `GL_INVALID_OPERATION` for a name that is no sampler
/// object or `GL_INVALID_ENUM` for a `pname` a sampler does not have.
pub fn get_sampler_parameter(g: &mut impl Gpu, sampler: GLuint, pname: GLenum) -> Option<Value> {
    sampler_call(g, |c, _| {
        let s = c.gl.sampler(sampler).ok_or(GL_INVALID_OPERATION)?;
        if !tex::sampler_param(pname) {
            return Err(GL_INVALID_ENUM);
        }
        Ok(s.params.value(pname))
    })
}
