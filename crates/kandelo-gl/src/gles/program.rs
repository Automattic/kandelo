//! Shader and program objects (OpenGL ES 2.0.25 §2.10, §6.1.8): the
//! per-object model, and the GL calls that create, compile, link,
//! validate, use, delete and query them.
//!
//! Ownership: the model is authoritative. `kandelo-glsl` decides each
//! compile and link (status, info log and reflection), and every query is
//! answered from what it decided, with no kgpu call: nothing here reaches
//! the device. The executor learns about programs in slice 4b.
//!
//! - **One name space** (§2.10.1). Shaders and programs share the
//!   unsigned integers, zero reserved. A name that is neither is
//!   `GL_INVALID_VALUE`, one of the other kind `GL_INVALID_OPERATION`. The
//!   objects are per context: EGL refuses share contexts (plan scope S5).
//! - **Source is copied at `glShaderSource`**, so the caller may free its
//!   strings at once. The strings are kept as given, bytes and all, so
//!   `glGetShaderSource` returns their concatenation; each stays its own
//!   source string for the compiler's `<string>:<line>` numbering.
//! - **Compiling and linking run outside the driver lock.** The lock spins
//!   (`egl::thread::DriverLock`), and a hostile shader can take a while to
//!   refuse. Under the lock a call takes shared references to what it
//!   needs (the source, or the attached shaders' last good compiles); it
//!   compiles or links without the lock, and takes the lock again to store
//!   the result. Another thread cannot touch the objects meanwhile: they
//!   belong to this thread's current context.
//! - **The executable in use is separate from the program's last link**
//!   (§2.10.3). `glUseProgram` installs the program's last successful
//!   link; relinking the program in use replaces it only when the link
//!   succeeds. A failed link loses the program's own information (its
//!   queries answer as unlinked) but not the executable in use.
//! - **Deferred deletion** (§2.10.1, §2.10.3). A shader attached to a
//!   program, or the program in use, is flagged (`GL_DELETE_STATUS`) and
//!   deleted when it is detached from the last program, or no longer in
//!   use. Deleting a program detaches its shaders.
//! - **Validation** (§2.10.5) fails a program that is not linked, or
//!   whose active samplers of different types share a texture unit. A
//!   sampler's unit is program uniform state, zero after each link
//!   (§2.10.4); `glUniform1i` (slice 4b) sets it.
//!
//! Kandelo choices where GLES is silent, as elsewhere in the driver: a
//! NULL array the call would read or write, with a count or size that
//! needs it, is `GL_INVALID_VALUE`; a NULL scalar result (a length, size,
//! type or count) is not written. A source whose concatenation would not
//! fit `GL_SHADER_SOURCE_LENGTH`'s `GLint`, or that cannot be allocated, is
//! `GL_OUT_OF_MEMORY`. Shader names and GLSL text are UTF-8; bytes that
//! are not are given to the compiler as U+FFFD. No GLSL token accepts
//! U+FFFD, so the shader fails to compile where such a byte reaches the
//! parser; comments, skipped `#if` groups and pragmas accept it.

use super::*;
use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ffi::c_void;
use kandelo_glsl::{CompiledShader, Diagnostics, LinkInput, LinkedProgram, SourceLoc, Stage};

/// `GL_MAX_VERTEX_ATTRIBS`, as `glBindAttribLocation` checks it.
const MAX_VERTEX_ATTRIBS: GLuint = state::MAX_VERTEX_ATTRIBS as GLuint;

/// A shader's source strings, as `glShaderSource` copied them.
#[derive(Debug, Default)]
pub struct Source {
    /// The strings, concatenated.
    bytes: Vec<u8>,
    /// Where each string ends in `bytes`.
    ends: Vec<usize>,
}

impl Source {
    /// The strings as the compiler takes them (§3.2: each is a source
    /// string of its own).
    fn strings(&self) -> Vec<Cow<'_, str>> {
        let mut start = 0;
        self.ends
            .iter()
            .map(|&end| {
                let s = String::from_utf8_lossy(&self.bytes[start..end]);
                start = end;
                s
            })
            .collect()
    }
}

/// A shader object (§2.10.6).
#[derive(Debug)]
pub struct Shader {
    pub stage: Stage,
    /// The source, `None` until `glShaderSource` defines one.
    source: Option<Arc<Source>>,
    /// The last compile, when it succeeded; `GL_COMPILE_STATUS` is whether
    /// there is one.
    compiled: Option<Arc<CompiledShader>>,
    log: String,
    delete_pending: bool,
    /// The programs it is attached to.
    attachments: u32,
}

/// A program object (§2.10.6).
#[derive(Debug, Default)]
pub struct Program {
    /// The attached shaders, in the order they were attached.
    shaders: Vec<GLuint>,
    /// `glBindAttribLocation`'s bindings for the next link.
    bindings: BTreeMap<String, u32>,
    /// The last link, when it succeeded; `GL_LINK_STATUS` is whether there
    /// is one.
    linked: Option<Arc<LinkedProgram>>,
    /// The texture unit of each active sampler, each array element its
    /// own, with its GL type: zero after a link (§2.10.4).
    sampler_units: Vec<(GLenum, GLuint)>,
    validated: bool,
    log: String,
    delete_pending: bool,
}

impl Program {
    /// The reflection of the last link, if it succeeded.
    pub fn linked(&self) -> Option<&LinkedProgram> {
        self.linked.as_deref()
    }
}

#[derive(Debug)]
enum Object {
    Shader(Shader),
    Program(Program),
}

/// A context's shader and program objects, its current program and the
/// executable in use.
#[derive(Debug)]
pub struct Objects {
    objects: BTreeMap<GLuint, Object>,
    /// Where name allocation looks next.
    next_name: GLuint,
    /// `GL_CURRENT_PROGRAM`, 0 for none.
    current: GLuint,
    /// The executable `glUseProgram` installed.
    executable: Option<Arc<LinkedProgram>>,
}

impl Default for Objects {
    fn default() -> Self {
        Self::new()
    }
}

impl Objects {
    pub fn new() -> Self {
        Self { objects: BTreeMap::new(), next_name: 1, current: 0, executable: None }
    }

    /// `GL_CURRENT_PROGRAM`.
    pub fn current(&self) -> GLuint {
        self.current
    }

    /// The executable in use, if any.
    pub fn executable(&self) -> Option<&LinkedProgram> {
        self.executable.as_deref()
    }

    /// A name no object uses (§2.10.1): neither 0 nor one in use.
    fn new_name(&mut self) -> GLuint {
        let mut name = self.next_name;
        while name == 0 || self.objects.contains_key(&name) {
            name = name.wrapping_add(1);
        }
        self.next_name = name.wrapping_add(1);
        name
    }

    pub fn shader(&self, name: GLuint) -> Result<&Shader, GLenum> {
        match self.objects.get(&name) {
            Some(Object::Shader(s)) => Ok(s),
            Some(Object::Program(_)) => Err(GL_INVALID_OPERATION),
            None => Err(GL_INVALID_VALUE),
        }
    }

    fn shader_mut(&mut self, name: GLuint) -> Result<&mut Shader, GLenum> {
        match self.objects.get_mut(&name) {
            Some(Object::Shader(s)) => Ok(s),
            Some(Object::Program(_)) => Err(GL_INVALID_OPERATION),
            None => Err(GL_INVALID_VALUE),
        }
    }

    pub fn program(&self, name: GLuint) -> Result<&Program, GLenum> {
        match self.objects.get(&name) {
            Some(Object::Program(p)) => Ok(p),
            Some(Object::Shader(_)) => Err(GL_INVALID_OPERATION),
            None => Err(GL_INVALID_VALUE),
        }
    }

    fn program_mut(&mut self, name: GLuint) -> Result<&mut Program, GLenum> {
        match self.objects.get_mut(&name) {
            Some(Object::Program(p)) => Ok(p),
            Some(Object::Shader(_)) => Err(GL_INVALID_OPERATION),
            None => Err(GL_INVALID_VALUE),
        }
    }

    pub fn is_shader(&self, name: GLuint) -> bool {
        matches!(self.objects.get(&name), Some(Object::Shader(_)))
    }

    pub fn is_program(&self, name: GLuint) -> bool {
        matches!(self.objects.get(&name), Some(Object::Program(_)))
    }

    /// `glCreateShader`.
    pub fn create_shader(&mut self, type_: GLenum) -> Result<GLuint, GLenum> {
        let stage = stage_of(type_).ok_or(GL_INVALID_ENUM)?;
        let name = self.new_name();
        let shader = Shader { stage, source: None, compiled: None, log: String::new(), delete_pending: false, attachments: 0 };
        self.objects.insert(name, Object::Shader(shader));
        Ok(name)
    }

    /// `glCreateProgram`.
    pub fn create_program(&mut self) -> GLuint {
        let name = self.new_name();
        self.objects.insert(name, Object::Program(Program::default()));
        name
    }

    /// `glDeleteShader` (§2.10.1).
    pub fn delete_shader(&mut self, name: GLuint) -> Result<(), GLenum> {
        if name == 0 {
            return Ok(());
        }
        let shader = self.shader_mut(name)?;
        if shader.attachments == 0 {
            self.objects.remove(&name);
        } else {
            shader.delete_pending = true;
        }
        Ok(())
    }

    /// `glDeleteProgram` (§2.10.3).
    pub fn delete_program(&mut self, name: GLuint) -> Result<(), GLenum> {
        if name == 0 {
            return Ok(());
        }
        let current = self.current;
        let program = self.program_mut(name)?;
        if name == current {
            program.delete_pending = true;
        } else {
            self.remove_program(name);
        }
        Ok(())
    }

    /// Deletes a program: its shaders are detached, and those flagged for
    /// deletion and attached nowhere else are deleted.
    fn remove_program(&mut self, name: GLuint) {
        let Some(Object::Program(program)) = self.objects.remove(&name) else { return };
        for shader in program.shaders {
            self.release_attachment(shader);
        }
    }

    /// One attachment of `shader` ends.
    fn release_attachment(&mut self, name: GLuint) {
        let Ok(shader) = self.shader_mut(name) else { return };
        shader.attachments -= 1;
        if shader.attachments == 0 && shader.delete_pending {
            self.objects.remove(&name);
        }
    }

    /// `glAttachShader` (§2.10.3).
    pub fn attach_shader(&mut self, program: GLuint, shader: GLuint) -> Result<(), GLenum> {
        self.program(program)?;
        let stage = self.shader(shader)?.stage;
        let p = self.program(program)?;
        if p.shaders.iter().any(|&s| s == shader || self.shader(s).is_ok_and(|s| s.stage == stage)) {
            return Err(GL_INVALID_OPERATION);
        }
        self.program_mut(program)?.shaders.push(shader);
        self.shader_mut(shader)?.attachments += 1;
        Ok(())
    }

    /// `glDetachShader` (§2.10.3).
    pub fn detach_shader(&mut self, program: GLuint, shader: GLuint) -> Result<(), GLenum> {
        self.program(program)?;
        self.shader(shader)?;
        let p = self.program_mut(program)?;
        let i = p.shaders.iter().position(|&s| s == shader).ok_or(GL_INVALID_OPERATION)?;
        p.shaders.remove(i);
        self.release_attachment(shader);
        Ok(())
    }

    /// `glUseProgram` (§2.10.3): a linked program, or 0 for none. The
    /// program it replaces is deleted if it was flagged.
    pub fn use_program(&mut self, name: GLuint) -> Result<(), GLenum> {
        let executable = if name == 0 {
            None
        } else {
            Some(self.program(name)?.linked.clone().ok_or(GL_INVALID_OPERATION)?)
        };
        let previous = core::mem::replace(&mut self.current, name);
        self.executable = executable;
        if previous != name && previous != 0 && self.program(previous).is_ok_and(|p| p.delete_pending) {
            self.remove_program(previous);
        }
        Ok(())
    }

    /// `glBindAttribLocation` (§2.10.4): applies at the next link.
    pub fn bind_attrib_location(&mut self, program: GLuint, index: GLuint, name: String) -> Result<(), GLenum> {
        self.program(program)?;
        if index >= MAX_VERTEX_ATTRIBS {
            return Err(GL_INVALID_VALUE);
        }
        if name.starts_with("gl_") {
            return Err(GL_INVALID_OPERATION);
        }
        self.program_mut(program)?.bindings.insert(name, index);
        Ok(())
    }

    /// What `glLinkProgram` links: the attached shaders' last successful
    /// compiles and the bindings, or the log of a program that cannot
    /// link before the GLSL rules are reached (§2.10.3: a missing stage, a
    /// shader that did not compile).
    fn link_job(&self, name: GLuint) -> Result<Result<LinkJob, String>, GLenum> {
        let p = self.program(name)?;
        let mut diags = Diagnostics::new();
        let mut stages: [Option<Arc<CompiledShader>>; 2] = [None, None];
        for (i, stage) in [Stage::Vertex, Stage::Fragment].into_iter().enumerate() {
            let what = stage_name(stage);
            match p.shaders.iter().filter_map(|&s| self.shader(s).ok()).find(|s| s.stage == stage) {
                None => diags.error(SourceLoc::default(), alloc::format!("the program has no {what} shader attached (§2.10.3)")),
                Some(Shader { compiled: Some(c), .. }) => stages[i] = Some(c.clone()),
                Some(_) => diags.error(SourceLoc::default(), alloc::format!("the {what} shader did not compile (§2.10.3)")),
            }
        }
        let [Some(vertex), Some(fragment)] = stages else { return Ok(Err(diags.log())) };
        let bindings = p.bindings.iter().map(|(n, &i)| (n.clone(), i)).collect();
        Ok(Ok(LinkJob { vertex, fragment, bindings }))
    }

    /// Stores a link's result (§2.10.3): the program's status, log and
    /// reflection, and the executable in use if this program is in use and
    /// the link succeeded.
    fn finish_link(&mut self, name: GLuint, result: Result<LinkedProgram, String>) {
        let current = self.current == name;
        let Ok(p) = self.program_mut(name) else { return };
        match result {
            Ok(linked) if linked.ok() => {
                p.log = linked.log();
                p.sampler_units = linked
                    .uniforms
                    .iter()
                    .filter(|u| u.ty == GL_SAMPLER_2D || u.ty == GL_SAMPLER_CUBE)
                    .flat_map(|u| core::iter::repeat_n((u.ty, 0), u.size.max(0) as usize))
                    .collect();
                let linked = Arc::new(linked);
                p.linked = Some(linked.clone());
                if current {
                    self.executable = Some(linked);
                }
            }
            Ok(failed) => {
                p.log = failed.log();
                p.linked = None;
                p.sampler_units.clear();
            }
            Err(log) => {
                p.log = log;
                p.linked = None;
                p.sampler_units.clear();
            }
        }
    }

    /// `glValidateProgram` (§2.10.5): against the context's state, which
    /// for a linked program is its samplers' units.
    pub fn validate_program(&mut self, name: GLuint) -> Result<(), GLenum> {
        let p = self.program_mut(name)?;
        let mut diags = Diagnostics::new();
        if p.linked.is_none() {
            diags.error(SourceLoc::default(), "the program is not linked successfully (§2.10.5)");
        } else {
            // A unit used by samplers of both types.
            let mut units: BTreeMap<GLuint, [bool; 2]> = BTreeMap::new();
            for &(ty, unit) in &p.sampler_units {
                units.entry(unit).or_default()[usize::from(ty == GL_SAMPLER_CUBE)] = true;
            }
            for (unit, _) in units.iter().filter(|(_, types)| types[0] && types[1]) {
                diags.error(
                    SourceLoc::default(),
                    alloc::format!("a sampler2D and a samplerCube both use texture unit {unit} (§2.10.5)"),
                );
            }
        }
        p.validated = !diags.has_errors();
        p.log = diags.log();
        Ok(())
    }

    /// `glGetShaderiv` (§6.1.8).
    pub fn shader_parameter(&self, name: GLuint, pname: GLenum) -> Result<GLint, GLenum> {
        let s = self.shader(name)?;
        Ok(match pname {
            GL_SHADER_TYPE => stage_enum(s.stage) as GLint,
            GL_DELETE_STATUS => GLint::from(s.delete_pending),
            GL_COMPILE_STATUS => GLint::from(s.compiled.is_some()),
            GL_INFO_LOG_LENGTH => terminated_len(s.log.as_bytes()),
            GL_SHADER_SOURCE_LENGTH => s.source.as_ref().map_or(0, |src| terminated_len(&src.bytes).max(1)),
            _ => return Err(GL_INVALID_ENUM),
        })
    }

    /// `glGetProgramiv` (§6.1.8).
    pub fn program_parameter(&self, name: GLuint, pname: GLenum) -> Result<GLint, GLenum> {
        let p = self.program(name)?;
        let longest = |names: &mut dyn Iterator<Item = &String>| names.map(|n| terminated_len(n.as_bytes())).max().unwrap_or(0);
        let count = |n: usize| n.min(GLint::MAX as usize) as GLint;
        let linked = p.linked();
        Ok(match pname {
            GL_DELETE_STATUS => GLint::from(p.delete_pending),
            GL_LINK_STATUS => GLint::from(linked.is_some()),
            GL_VALIDATE_STATUS => GLint::from(p.validated),
            GL_INFO_LOG_LENGTH => terminated_len(p.log.as_bytes()),
            GL_ATTACHED_SHADERS => count(p.shaders.len()),
            GL_ACTIVE_ATTRIBUTES => count(linked.map_or(0, |l| l.attributes.len())),
            GL_ACTIVE_ATTRIBUTE_MAX_LENGTH => linked.map_or(0, |l| longest(&mut l.attributes.iter().map(|a| &a.name))),
            GL_ACTIVE_UNIFORMS => count(linked.map_or(0, |l| l.uniforms.len())),
            GL_ACTIVE_UNIFORM_MAX_LENGTH => linked.map_or(0, |l| longest(&mut l.uniforms.iter().map(|u| &u.name))),
            _ => return Err(GL_INVALID_ENUM),
        })
    }
}

/// A link to run outside the lock.
struct LinkJob {
    vertex: Arc<CompiledShader>,
    fragment: Arc<CompiledShader>,
    bindings: Vec<(String, u32)>,
}

fn stage_of(type_: GLenum) -> Option<Stage> {
    match type_ {
        GL_VERTEX_SHADER => Some(Stage::Vertex),
        GL_FRAGMENT_SHADER => Some(Stage::Fragment),
        _ => None,
    }
}

fn stage_enum(stage: Stage) -> GLenum {
    match stage {
        Stage::Vertex => GL_VERTEX_SHADER,
        Stage::Fragment => GL_FRAGMENT_SHADER,
    }
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Vertex => "vertex",
        Stage::Fragment => "fragment",
    }
}

/// A string's length with its terminator, as `GL_INFO_LOG_LENGTH` and
/// the like report it: 0 for an empty one. Every string here fits a
/// `GLint` (`shader_source` and the info log caps see to it); the
/// saturation is a backstop.
fn terminated_len(bytes: &[u8]) -> GLint {
    if bytes.is_empty() { 0 } else { bytes.len().saturating_add(1).min(GLint::MAX as usize) as GLint }
}

/// Runs `f` on the calling thread's current context's objects and records
/// the error it returns, if any; `None` without a context or after an
/// error.
fn objects<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut Objects) -> Result<R, GLenum>) -> Option<R> {
    with_context(g, |c, _| f(c.gl.programs()).map_err(|e| c.gl.set_error(e)).ok()).flatten()
}

/// A GL boolean.
fn boolean(b: bool) -> GLboolean {
    if b { GL_TRUE } else { GL_FALSE }
}

/// Writes `text` as a GL string query does (§6.1.8): at most `buf_size -
/// 1` bytes and a terminator into `out`, and the bytes written, without
/// the terminator, into `length` unless it is NULL. The caller has
/// checked that `buf_size` is not negative and that `out` is not NULL if
/// `buf_size` is positive.
///
/// # Safety
/// `out` is writable for `buf_size` bytes; `length` is NULL or writable.
unsafe fn write_string(text: &[u8], buf_size: GLsizei, length: *mut GLsizei, out: *mut GLchar) {
    let n = if buf_size > 0 { text.len().min(buf_size as usize - 1) } else { 0 };
    if buf_size > 0 {
        // SAFETY: n + 1 <= buf_size bytes of the caller's buffer.
        unsafe {
            core::ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), n);
            out.add(n).write(0);
        }
    }
    if !length.is_null() {
        // SAFETY: the caller's length, as the contract says.
        unsafe { length.write(n as GLsizei) };
    }
}

/// The checks every string query makes before it writes (§6.1.8 and the
/// Kandelo NULL choice).
fn check_buffer(buf_size: GLsizei, out: *mut GLchar) -> Result<(), GLenum> {
    if buf_size < 0 || (buf_size > 0 && out.is_null()) { Err(GL_INVALID_VALUE) } else { Ok(()) }
}

/// A NUL-terminated name from the caller, or `None` for NULL.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
unsafe fn c_name<'a>(name: *const GLchar) -> Option<&'a [u8]> {
    // SAFETY: as the contract says.
    (!name.is_null()).then(|| unsafe { core::ffi::CStr::from_ptr(name) }.to_bytes())
}

/// `glCreateShader` (§2.10.1).
pub fn create_shader(g: &mut impl Gpu, type_: GLenum) -> GLuint {
    objects(g, |o| o.create_shader(type_)).unwrap_or(0)
}

/// `glDeleteShader` (§2.10.1).
pub fn delete_shader(g: &mut impl Gpu, shader: GLuint) {
    objects(g, |o| o.delete_shader(shader));
}

/// `glIsShader` (§6.1.8).
pub fn is_shader(g: &mut impl Gpu, shader: GLuint) -> GLboolean {
    boolean(objects(g, |o| Ok(o.is_shader(shader))).unwrap_or(false))
}

/// `glShaderSource` (§2.10.1): copies `count` strings, each NUL-terminated
/// or of its `lengths` entry when that is not negative.
///
/// # Safety
/// `strings` is NULL or readable for `count` pointers, each NULL or a
/// string as its length entry says; `lengths` is NULL or readable for
/// `count` integers.
pub unsafe fn shader_source(
    g: &mut impl Gpu,
    shader: GLuint,
    count: GLsizei,
    strings: *const *const GLchar,
    lengths: *const GLint,
) {
    objects(g, |o| {
        o.shader(shader)?;
        if count < 0 || (count > 0 && strings.is_null()) {
            return Err(GL_INVALID_VALUE);
        }
        let mut parts: Vec<&[u8]> = Vec::new();
        parts.try_reserve_exact(count as usize).map_err(|_| GL_OUT_OF_MEMORY)?;
        for i in 0..count as usize {
            // SAFETY: the caller's arrays hold `count` entries.
            let ptr = unsafe { strings.add(i).read_unaligned() };
            if ptr.is_null() {
                return Err(GL_INVALID_VALUE);
            }
            let len = if lengths.is_null() { -1 } else { unsafe { lengths.add(i).read_unaligned() } };
            // SAFETY: a string of `len` bytes, or NUL-terminated.
            parts.push(unsafe {
                if len < 0 {
                    core::ffi::CStr::from_ptr(ptr).to_bytes()
                } else {
                    core::slice::from_raw_parts(ptr.cast::<u8>(), len as usize)
                }
            });
        }
        let total = parts.iter().try_fold(0usize, |n, p| n.checked_add(p.len()));
        // GL_SHADER_SOURCE_LENGTH reports the total and a terminator.
        let total = total.filter(|&n| n < GLint::MAX as usize).ok_or(GL_OUT_OF_MEMORY)?;
        let mut source = Source::default();
        source.bytes.try_reserve_exact(total).map_err(|_| GL_OUT_OF_MEMORY)?;
        source.ends.try_reserve_exact(parts.len()).map_err(|_| GL_OUT_OF_MEMORY)?;
        for part in parts {
            source.bytes.extend_from_slice(part);
            source.ends.push(source.bytes.len());
        }
        o.shader_mut(shader)?.source = Some(Arc::new(source));
        Ok(())
    });
}

/// `glCompileShader` (§2.10.1): compiles the source outside the driver
/// lock, then stores the status, log and code. A failed compile loses the
/// earlier one.
pub fn compile_shader(g: &mut impl Gpu, shader: GLuint) {
    let Some((stage, source)) = objects(g, |o| {
        let s = o.shader(shader)?;
        Ok((s.stage, s.source.clone()))
    }) else {
        return;
    };
    let compiled = match &source {
        Some(source) => {
            let strings = source.strings();
            let refs: Vec<&str> = strings.iter().map(|s| &**s).collect();
            kandelo_glsl::compile(stage, &refs)
        }
        None => kandelo_glsl::compile(stage, &[]),
    };
    objects(g, |o| {
        let s = o.shader_mut(shader)?;
        s.log = compiled.log();
        s.compiled = compiled.ok().then(|| Arc::new(compiled));
        Ok(())
    });
}

/// `glGetShaderiv` (§6.1.8), or `None` after recording the error.
pub fn get_shader(g: &mut impl Gpu, shader: GLuint, pname: GLenum) -> Option<GLint> {
    objects(g, |o| o.shader_parameter(shader, pname))
}

/// `glGetShaderInfoLog` (§6.1.8).
///
/// # Safety
/// `log` is NULL or writable for `buf_size` bytes; `length` is NULL or
/// writable.
pub unsafe fn get_shader_info_log(g: &mut impl Gpu, shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, log: *mut GLchar) {
    objects(g, |o| {
        let s = o.shader(shader)?;
        check_buffer(buf_size, log)?;
        // SAFETY: as the contract says.
        unsafe { write_string(s.log.as_bytes(), buf_size, length, log) };
        Ok(())
    });
}

/// `glGetShaderSource` (§6.1.8): the concatenation of the source strings.
///
/// # Safety
/// `source` is NULL or writable for `buf_size` bytes; `length` is NULL or
/// writable.
pub unsafe fn get_shader_source(g: &mut impl Gpu, shader: GLuint, buf_size: GLsizei, length: *mut GLsizei, source: *mut GLchar) {
    objects(g, |o| {
        let s = o.shader(shader)?;
        check_buffer(buf_size, source)?;
        let bytes = s.source.as_ref().map_or(&[][..], |src| &src.bytes);
        // SAFETY: as the contract says.
        unsafe { write_string(bytes, buf_size, length, source) };
        Ok(())
    });
}

/// `glGetShaderPrecisionFormat` (§6.1.8): the range and precision of each
/// format, the same in both stages, or `None` after `GL_INVALID_ENUM`.
///
/// The answers are the GLSL ES 3.00 minimums (§4.5.1 there), which every
/// WebGL 2 engine provides because WebGL 2 implements GLSL ES 3.00, and
/// which exceed GLSL ES 1.00's (§4.5.2): slice 4b's shaders run as GLSL ES
/// 3.00 with their precision qualifiers kept. The model answers without
/// asking the device what the engine actually uses, which may be more.
/// High precision is available in the fragment stage (`GL_FRAGMENT_PRECISION_HIGH`).
pub fn shader_precision_format(g: &mut impl Gpu, shadertype: GLenum, precisiontype: GLenum) -> Option<([GLint; 2], GLint)> {
    objects(g, |_| {
        stage_of(shadertype).ok_or(GL_INVALID_ENUM)?;
        Ok(match precisiontype {
            // (-2, 2), absolute precision 2^-8.
            GL_LOW_FLOAT => ([1, 1], 8),
            // (-2^14, 2^14), relative precision 2^-10.
            GL_MEDIUM_FLOAT => ([14, 14], 10),
            // IEEE single precision (§6.1.8's example).
            GL_HIGH_FLOAT => ([127, 127], 23),
            // [-2^8, 2^8 - 1], [-2^15, 2^15 - 1], [-2^31, 2^31 - 1].
            GL_LOW_INT => ([8, 7], 0),
            GL_MEDIUM_INT => ([15, 14], 0),
            GL_HIGH_INT => ([31, 30], 0),
            _ => return Err(GL_INVALID_ENUM),
        })
    })
}

/// `glReleaseShaderCompiler` (§2.10.1): a hint; nothing to release.
pub fn release_shader_compiler(g: &mut impl Gpu) {
    objects(g, |_| Ok(()));
}

/// `glShaderBinary` (§2.10.2): there are no binary formats
/// (`GL_NUM_SHADER_BINARY_FORMATS` is 0), so every format is unsupported:
/// `GL_INVALID_ENUM`. Nothing is read, so the pointers need not be valid.
pub fn shader_binary(
    g: &mut impl Gpu,
    _count: GLsizei,
    _shaders: *const GLuint,
    _format: GLenum,
    _binary: *const c_void,
    _length: GLsizei,
) {
    objects(g, |_| Err::<(), _>(GL_INVALID_ENUM));
}

/// `glCreateProgram` (§2.10.3).
pub fn create_program(g: &mut impl Gpu) -> GLuint {
    objects(g, |o| Ok(o.create_program())).unwrap_or(0)
}

/// `glDeleteProgram` (§2.10.3).
pub fn delete_program(g: &mut impl Gpu, program: GLuint) {
    objects(g, |o| o.delete_program(program));
}

/// `glIsProgram` (§6.1.8).
pub fn is_program(g: &mut impl Gpu, program: GLuint) -> GLboolean {
    boolean(objects(g, |o| Ok(o.is_program(program))).unwrap_or(false))
}

/// `glAttachShader` (§2.10.3).
pub fn attach_shader(g: &mut impl Gpu, program: GLuint, shader: GLuint) {
    objects(g, |o| o.attach_shader(program, shader));
}

/// `glDetachShader` (§2.10.3).
pub fn detach_shader(g: &mut impl Gpu, program: GLuint, shader: GLuint) {
    objects(g, |o| o.detach_shader(program, shader));
}

/// `glGetAttachedShaders` (§6.1.8).
///
/// # Safety
/// `shaders` is NULL or writable for `max_count` names; `count` is NULL
/// or writable.
pub unsafe fn get_attached_shaders(g: &mut impl Gpu, program: GLuint, max_count: GLsizei, count: *mut GLsizei, shaders: *mut GLuint) {
    objects(g, |o| {
        let p = o.program(program)?;
        if max_count < 0 || (max_count > 0 && shaders.is_null()) {
            return Err(GL_INVALID_VALUE);
        }
        let n = p.shaders.len().min(max_count as usize);
        for (i, &s) in p.shaders[..n].iter().enumerate() {
            // SAFETY: the caller's array holds max_count names.
            unsafe { shaders.add(i).write_unaligned(s) };
        }
        if !count.is_null() {
            // SAFETY: as the contract says.
            unsafe { count.write(n as GLsizei) };
        }
        Ok(())
    });
}

/// `glLinkProgram` (§2.10.3): links outside the driver lock, then stores
/// the result.
pub fn link_program(g: &mut impl Gpu, program: GLuint) {
    let Some(job) = objects(g, |o| o.link_job(program)) else { return };
    let result = job.map(|job| {
        kandelo_glsl::link(LinkInput { vertex: &job.vertex, fragment: &job.fragment, attrib_bindings: &job.bindings })
    });
    objects(g, |o| {
        o.finish_link(program, result);
        Ok(())
    });
}

/// `glValidateProgram` (§2.10.5).
pub fn validate_program(g: &mut impl Gpu, program: GLuint) {
    objects(g, |o| o.validate_program(program));
}

/// `glUseProgram` (§2.10.3).
pub fn use_program(g: &mut impl Gpu, program: GLuint) {
    objects(g, |o| o.use_program(program));
}

/// `glGetProgramiv` (§6.1.8), or `None` after recording the error.
pub fn get_program(g: &mut impl Gpu, program: GLuint, pname: GLenum) -> Option<GLint> {
    objects(g, |o| o.program_parameter(program, pname))
}

/// `glGetProgramInfoLog` (§6.1.8): the last link's or validation's log.
///
/// # Safety
/// `log` is NULL or writable for `buf_size` bytes; `length` is NULL or
/// writable.
pub unsafe fn get_program_info_log(g: &mut impl Gpu, program: GLuint, buf_size: GLsizei, length: *mut GLsizei, log: *mut GLchar) {
    objects(g, |o| {
        let p = o.program(program)?;
        check_buffer(buf_size, log)?;
        // SAFETY: as the contract says.
        unsafe { write_string(p.log.as_bytes(), buf_size, length, log) };
        Ok(())
    });
}

/// `glBindAttribLocation` (§2.10.4). A NULL name is `GL_INVALID_VALUE`.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
pub unsafe fn bind_attrib_location(g: &mut impl Gpu, program: GLuint, index: GLuint, name: *const GLchar) {
    // SAFETY: as the contract says.
    let name = unsafe { c_name(name) };
    objects(g, |o| {
        o.program(program)?;
        let name = name.ok_or(GL_INVALID_VALUE)?;
        o.bind_attrib_location(program, index, String::from_utf8_lossy(name).into_owned())
    });
}

/// `glGetActiveAttrib` and `glGetActiveUniform` (§2.10.4): entry `index`
/// of the program's last successful link.
///
/// # Safety
/// As `get_active_attrib`'s.
#[allow(clippy::too_many_arguments)]
unsafe fn get_active(
    g: &mut impl Gpu,
    uniforms: bool,
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLint,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    objects(g, |o| {
        let linked = o.program(program)?.linked();
        let entry = linked.and_then(|l| {
            if uniforms {
                l.uniforms.get(index as usize).map(|u| (u.name.as_str(), u.size, u.ty))
            } else {
                l.attributes.get(index as usize).map(|a| (a.name.as_str(), a.size, a.ty))
            }
        });
        let (text, n, ty) = entry.ok_or(GL_INVALID_VALUE)?;
        check_buffer(buf_size, name)?;
        // SAFETY: as the contract says.
        unsafe {
            write_string(text.as_bytes(), buf_size, length, name);
            if !size.is_null() {
                size.write(n);
            }
            if !type_.is_null() {
                type_.write(ty);
            }
        }
        Ok(())
    });
}

/// `glGetActiveAttrib` (§2.10.4).
///
/// # Safety
/// `name` is NULL or writable for `buf_size` bytes; `length`, `size` and
/// `type_` are each NULL or writable.
#[allow(clippy::too_many_arguments)]
pub unsafe fn get_active_attrib(
    g: &mut impl Gpu,
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLint,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    unsafe { get_active(g, false, program, index, buf_size, length, size, type_, name) }
}

/// `glGetActiveUniform` (§2.10.4). Built-in uniform state
/// (`gl_DepthRange.*`, GLSL ES 1.00 §7.5) is listed after the program's
/// own uniforms.
///
/// # Safety
/// As `get_active_attrib`'s.
#[allow(clippy::too_many_arguments)]
pub unsafe fn get_active_uniform(
    g: &mut impl Gpu,
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    size: *mut GLint,
    type_: *mut GLenum,
    name: *mut GLchar,
) {
    unsafe { get_active(g, true, program, index, buf_size, length, size, type_, name) }
}

/// `glGetAttribLocation` and `glGetUniformLocation` (§2.10.4): -1 for a
/// name that is not active, NULL included; `GL_INVALID_OPERATION` for a
/// program whose last link did not succeed.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
unsafe fn location(g: &mut impl Gpu, program: GLuint, name: *const GLchar, uniform: bool) -> GLint {
    // SAFETY: as the contract says.
    let name = unsafe { c_name(name) };
    objects(g, |o| {
        let linked = o.program(program)?.linked().ok_or(GL_INVALID_OPERATION)?;
        let Some(name) = name.and_then(|n| core::str::from_utf8(n).ok()) else { return Ok(-1) };
        Ok(if uniform { linked.uniform_location(name) } else { linked.attrib_location(name) })
    })
    .unwrap_or(-1)
}

/// `glGetAttribLocation` (§2.10.4).
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
pub unsafe fn get_attrib_location(g: &mut impl Gpu, program: GLuint, name: *const GLchar) -> GLint {
    unsafe { location(g, program, name, false) }
}

/// `glGetUniformLocation` (§2.10.4).
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
pub unsafe fn get_uniform_location(g: &mut impl Gpu, program: GLuint, name: *const GLchar) -> GLint {
    unsafe { location(g, program, name, true) }
}
