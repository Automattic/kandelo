//! Transform feedback (OpenGL ES 3.0.6 §2.15): the objects, their buffer
//! bindings and sessions, the GL calls that make, bind, begin, pause,
//! resume and end them, and what a draw captures.
//!
//! Ownership: the objects are driver state (`Objects`, kept by `State`).
//! Each owns its indexed `GL_TRANSFORM_FEEDBACK_BUFFER` bindings; name 0
//! is the default object, and the generic binding stays context state
//! (`State`'s general bindings). An object exists from its first bind
//! (§2.15.1), as a vertex array object does. A deleted buffer an unbound
//! object still holds lives on as an orphan, as one a vertex array object
//! holds does (`State`'s module docs).
//!
//! The executor keeps no transform feedback state from one record to the
//! next: each draw that captures is one `FeedbackDraw`, which binds its
//! ranges, draws with capture on and unbinds them again. Its ranges start
//! where the session's writes have reached (`Session::written`), so
//! pausing, resuming, ending and binding another object encode nothing,
//! and a draw while paused is a plain draw. Mirroring GL's begin and end
//! in the executor instead would leave WebGL 2 bindings live between
//! records, where WebGL 2 refuses a buffer bound for capture at any other
//! point and refuses a program change.
//!
//! The model decides every error (§2.15.1, §2.15.2): the vertices a draw
//! captures follow from its mode, count and instances
//! (`captured_vertices`), so a draw that would write past a binding's
//! range or buffer is `GL_INVALID_OPERATION` before anything is encoded.
//! The session counts the primitives it has written, and so does an
//! active `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN` query (`query`). A buffer a
//! capture writes changes where the driver cannot see it
//! (`Buffer::gpu_wrote`): maps, copies and draws that read it on the CPU
//! read it back first, as after `glReadPixels` into a pack buffer.
//!
//! What ES 3.0 leaves undefined and WebGL 2 refuses, a capturing draw
//! skips with no GL error, writing a diagnostic once per context: a draw
//! whose program reads a buffer it captures into, through a vertex array
//! or a uniform block, and
//! a draw by another program than the session's (a paused session's
//! `glUseProgram`, then `glResumeTransformFeedback`). A vertex array the
//! draw does not read is pointed at no buffer instead (`AttribDetach`),
//! since WebGL 2 counts every binding of the bound vertex array. One
//! buffer bound at two binding points a draw uses, which ES 3.0 allows
//! for ranges that do not overlap and WebGL 2 refuses, ends the process
//! (`State::refuse_unimplemented`).

use super::state::{FEEDBACK_BUFFER_BINDINGS as POINTS, IndexedBinding, State};
use super::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec::Vec;
use kandelo_glsl::LinkedProgram;
use kgpu_stream::{FeedbackDraw, FeedbackRange, uni};

/// The primitive modes a session captures (§2.15.2), as GL numbers them.
const GL_POINTS: GLenum = 0;
const GL_LINES: GLenum = 1;
const GL_TRIANGLES: GLenum = 4;

/// Report bits for `State::first_report`: a capturing draw skipped, for a
/// capture buffer the draw reads or for another program.
const REPORT_SOURCE: u32 = 1 << 24;
const REPORT_PROGRAM: u32 = 1 << 23;

/// An active object's capture (§2.15.2), from `glBeginTransformFeedback`
/// to `glEndTransformFeedback`.
#[derive(Debug)]
pub struct Session {
    mode: GLenum,
    paused: bool,
    /// The program in use at the begin, and its executable: a relink is
    /// refused while it lasts, and a draw by another is skipped.
    program: GLuint,
    executable: Arc<LinkedProgram>,
    /// The bytes each vertex writes at each binding point; 0 at a point
    /// the program does not use.
    strides: [u64; POINTS],
    /// The bytes written at each point since the begin.
    written: [u64; POINTS],
    /// The primitives written since the begin.
    primitives: u64,
}

impl Session {
    /// The binding points the session writes: the first, or one per
    /// varying for separate buffers.
    fn used(&self) -> usize {
        self.strides.iter().take_while(|&&s| s != 0).count()
    }
}

/// One transform feedback object: its buffer bindings and its session.
#[derive(Debug, Default)]
struct Object {
    points: [IndexedBinding; POINTS],
    session: Option<Session>,
}

impl Object {
    fn holds(&self, key: GLuint) -> bool {
        self.points.iter().any(|p| p.buffer == key)
    }
}

/// A context's transform feedback objects, the default one (0) included,
/// the bound one's name and the names `glGenTransformFeedbacks` reserved.
#[derive(Debug)]
pub struct Objects {
    bound: GLuint,
    objects: BTreeMap<GLuint, Object>,
    reserved: BTreeSet<GLuint>,
    next: GLuint,
}

impl Default for Objects {
    fn default() -> Self {
        Self::new()
    }
}

impl Objects {
    pub fn new() -> Self {
        Self { bound: 0, objects: BTreeMap::from([(0, Object::default())]), reserved: BTreeSet::new(), next: 1 }
    }

    fn bound(&self) -> &Object {
        &self.objects[&self.bound]
    }

    fn bound_mut(&mut self) -> &mut Object {
        self.objects.get_mut(&self.bound).expect("the bound object exists")
    }

    /// `GL_TRANSFORM_FEEDBACK_BINDING`.
    pub fn bound_name(&self) -> GLuint {
        self.bound
    }

    /// The bound object's buffer bindings (§6.1.9's indexed queries).
    pub fn points(&self) -> &[IndexedBinding; POINTS] {
        &self.bound().points
    }

    /// `glBindBufferBase` and `glBindBufferRange` of point `index` of the
    /// bound object: `GL_INVALID_OPERATION` while it is active (§2.15.2),
    /// paused or not.
    pub fn set_point(&mut self, index: usize, binding: IndexedBinding) -> Result<(), GLenum> {
        if self.active() {
            return Err(GL_INVALID_OPERATION);
        }
        self.bound_mut().points[index] = binding;
        Ok(())
    }

    /// `GL_TRANSFORM_FEEDBACK_ACTIVE`: the bound object has a session.
    pub fn active(&self) -> bool {
        self.bound().session.is_some()
    }

    /// `GL_TRANSFORM_FEEDBACK_PAUSED`.
    pub fn paused(&self) -> bool {
        self.bound().session.as_ref().is_some_and(|s| s.paused)
    }

    /// The bound object's session while it captures: active, not paused.
    pub fn capturing(&self) -> Option<&Session> {
        self.bound().session.as_ref().filter(|s| !s.paused)
    }

    /// The primitives the bound object's session has written, `None`
    /// with no session (for `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN`).
    pub fn primitives_written(&self) -> Option<u64> {
        self.bound().session.as_ref().map(|s| s.primitives)
    }

    /// Whether any object's session, bound or not, paused or not, uses
    /// `program`, which `glLinkProgram` then refuses.
    pub fn uses_program(&self, program: GLuint) -> bool {
        self.objects.values().filter_map(|o| o.session.as_ref()).any(|s| s.program == program)
    }

    /// `glIsTransformFeedback` (§6.1.11): created by a bind and not
    /// deleted; 0 never is.
    pub fn exists(&self, name: GLuint) -> bool {
        name != 0 && self.objects.contains_key(&name)
    }

    /// A name no object uses and no earlier `glGenTransformFeedbacks`
    /// returned, reserved for it (§2.15.1).
    fn reserve(&mut self) -> GLuint {
        let mut name = self.next;
        while name == 0 || self.objects.contains_key(&name) || self.reserved.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next = name.wrapping_add(1);
        self.reserved.insert(name);
        name
    }

    /// `glBindTransformFeedback` of `name` (§2.15.1): refused while the
    /// bound object captures, and for a name no `glGenTransformFeedbacks`
    /// returned; a reserved name's object is created.
    fn bind(&mut self, name: GLuint) -> Result<(), GLenum> {
        if self.capturing().is_some() {
            return Err(GL_INVALID_OPERATION);
        }
        if !self.objects.contains_key(&name) {
            if !self.reserved.remove(&name) {
                return Err(GL_INVALID_OPERATION);
            }
            self.objects.insert(name, Object::default());
        }
        self.bound = name;
        Ok(())
    }

    /// `glDeleteTransformFeedbacks` of `names` (§2.15.1): none is deleted
    /// if one is active. 0 and unused names are ignored, reserved ones
    /// freed; deleting the bound object binds the default one.
    fn delete(&mut self, names: &[GLuint]) -> Result<(), GLenum> {
        let active = |n: &GLuint| *n != 0 && self.objects.get(n).is_some_and(|o| o.session.is_some());
        if names.iter().any(active) {
            return Err(GL_INVALID_OPERATION);
        }
        for &name in names.iter().filter(|&&n| n != 0) {
            self.reserved.remove(&name);
            if self.objects.remove(&name).is_some() && self.bound == name {
                self.bound = 0;
            }
        }
        Ok(())
    }

    /// A deleted buffer's bindings in the bound object revert to 0
    /// (§2.10.1); unbound objects keep theirs, to an orphan.
    pub(crate) fn unbind_buffer(&mut self, key: GLuint) {
        for p in self.bound_mut().points.iter_mut().filter(|p| p.buffer == key) {
            *p = IndexedBinding::default();
        }
    }

    /// Whether an object's binding holds buffer key `key`.
    pub(crate) fn holds(&self, key: GLuint) -> bool {
        self.objects.values().any(|o| o.holds(key))
    }

    /// Rewrites each binding to buffer key `from` to key `to`.
    pub(crate) fn rekey(&mut self, from: GLuint, to: GLuint) {
        for p in self.objects.values_mut().flat_map(|o| o.points.iter_mut()).filter(|p| p.buffer == from) {
            p.buffer = to;
        }
    }
}

/// The bytes each vertex writes at each binding point for `program`: in
/// interleaved mode every varying at point 0, in separate mode one per
/// point (§2.15.2), each component 4 bytes.
fn strides(program: &LinkedProgram) -> [u64; POINTS] {
    let mut out = [0; POINTS];
    for (i, v) in program.feedback.iter().enumerate() {
        let components = u64::from(uni::components(v.ty).unwrap_or(0)) * v.size.max(0) as u64;
        out[if program.feedback_separate { i } else { 0 }] += components * 4;
    }
    out
}

/// The vertices a draw of `count` vertices in `mode` captures per
/// instance (§2.15.2): only whole primitives, as the session's modes are
/// lists.
pub(crate) fn captured_vertices(mode: GLenum, count: u32) -> u32 {
    match mode {
        GL_LINES => count - count % 2,
        GL_TRIANGLES => count - count % 3,
        _ => count,
    }
}

/// The bytes binding `b` lets a session write, a buffer of `size` bytes
/// bound (§2.15.2): a base binding the whole store, a range what of it
/// lies inside the store.
fn capacity(b: &IndexedBinding, size: u32) -> u64 {
    let size = i64::from(size);
    if b.size == 0 { size as u64 } else { ((b.start + b.size).min(size) - b.start).max(0) as u64 }
}

/// What the draw checks find for the bound session (`draw::check_draw`):
/// the error of a draw while it captures, `Err(None)` after a refusal
/// (`State::refuse_unimplemented`), or `Ok`. While active and not paused
/// only `glDrawArrays` and `glDrawArraysInstanced` in the session's mode
/// may draw, a buffer the session writes may not be mapped (§2.10.3), and
/// every binding point must hold the vertices the draw writes (§2.15.2).
pub(crate) fn check_draw(
    s: &mut State,
    call: &str,
    mode: GLenum,
    count: u32,
    instances: u32,
    indexed: bool,
) -> Result<(), Option<GLenum>> {
    let Some(session) = s.feedback().capturing() else { return Ok(()) };
    if indexed || mode != session.mode {
        return Err(Some(GL_INVALID_OPERATION));
    }
    let vertices = u64::from(captured_vertices(mode, count)) * u64::from(instances);
    let (used, strides, written) = (session.used(), session.strides, session.written);
    let points = *s.feedback().points();
    for i in 0..used {
        let key = points[i].buffer;
        let size = if key == 0 { 0 } else { s.buffer(key).size };
        if key != 0 && s.buffer(key).mapped() {
            return Err(Some(GL_INVALID_OPERATION));
        }
        if written[i] + vertices * strides[i] > capacity(&points[i], size) {
            return Err(Some(GL_INVALID_OPERATION));
        }
    }
    if (1..used).any(|i| points[..i].iter().any(|p| p.buffer == points[i].buffer)) {
        s.refuse_unimplemented(alloc::format!(
            "{call}: one buffer bound at two transform feedback binding points a draw writes, which WebGL 2 \
             refuses: capture into it"
        ));
        return Err(None);
    }
    Ok(())
}

/// Whether a draw that captures may run (module docs): its program is
/// the session's, and the program reads no buffer the session writes
/// (`reads`: the buffer keys of the enabled arrays and uniform blocks it
/// reads). If not, the diagnostic (once per context) and `false`.
pub(crate) fn sources_ok(s: &mut State, call: &str, reads: &[GLuint]) -> bool {
    let Some(session) = s.feedback().capturing() else { return true };
    let (executable, used) = (session.executable.clone(), session.used());
    let ours = s.programs().executable_shared().is_some_and(|e| Arc::ptr_eq(e, &executable));
    if !ours {
        if s.first_report(REPORT_PROGRAM) {
            crate::diag(format_args!(
                "{call}: transform feedback resumed with another program than it began with; the draw is skipped \
                 (OpenGL ES 3.0 leaves it undefined)"
            ));
        }
        return false;
    }
    let points = *s.feedback().points();
    if let Some(key) = reads.iter().find(|k| points[..used].iter().any(|p| p.buffer == **k)) {
        if s.first_report(REPORT_SOURCE) {
            crate::diag(format_args!(
                "{call}: the draw reads buffer {key} while transform feedback writes it; the draw is skipped \
                 (OpenGL ES 3.0 leaves it undefined, WebGL 2 refuses it)"
            ));
        }
        return false;
    }
    true
}

/// The capture of a draw `sources_ok` let run, while the bound session
/// captures: the record, with each used point's range where the
/// session's writes reached, sized for the draw's vertices, and the
/// buffer keys it writes. `None` while not capturing.
pub(crate) fn plan(
    s: &State,
    mode: GLenum,
    first: u32,
    count: u32,
    instances: u32,
    discard: bool,
) -> Option<(FeedbackDraw, Vec<GLuint>)> {
    let session = s.feedback().capturing()?;
    let vertices = u64::from(captured_vertices(mode, count)) * u64::from(instances);
    let points = s.feedback().points();
    let mut ranges = [FeedbackRange::default(); POINTS];
    let mut keys = Vec::new();
    for (i, range) in ranges.iter_mut().enumerate().take(session.used()) {
        let key = points[i].buffer;
        // `check_draw` found room, so the store has a size and a name.
        let buffer = s.buffer(key).exec().expect("a capture buffer with room has a store");
        let offset = points[i].start as u64 + session.written[i];
        *range = FeedbackRange { buffer, offset: offset as u32, size: (vertices * session.strides[i]) as u32 };
        keys.push(key);
    }
    Some((FeedbackDraw { mode, first, count, instances, discard, ranges }, keys))
}

/// A planned capture was encoded: the session's writes and primitives
/// advance, and the buffers it wrote hold what only the GPU has seen.
pub(crate) fn captured(s: &mut State, f: &FeedbackDraw, keys: &[GLuint]) {
    let per = match f.mode {
        GL_POINTS => 1,
        GL_LINES => 2,
        _ => 3,
    };
    let vertices = u64::from(captured_vertices(f.mode, f.count)) * u64::from(f.instances);
    let session = s.feedback_mut().bound_mut().session.as_mut().expect("capturing");
    for (written, range) in session.written.iter_mut().zip(&f.ranges[..f.points()]) {
        *written += u64::from(range.size);
    }
    session.primitives += vertices / per;
    s.queries_mut().primitives_written(vertices / per);
    for &key in keys {
        s.buffer_and_names(key).0.gpu_wrote();
    }
}

fn es3<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    with_context(g, |c, _| if require_es3(c) { Some(f(&mut c.gl)) } else { None }).flatten()
}

/// `glGenTransformFeedbacks` (ES 3.0.6 §2.15.1): `n` names in use by no
/// object and returned by no earlier call; each object is created at its
/// first bind. A negative `n` is `GL_INVALID_VALUE`.
///
/// # Safety
/// `ids` is NULL or writable for `n` names.
pub unsafe fn gen_transform_feedbacks(g: &mut impl Gpu, n: GLsizei, ids: *mut GLuint) {
    es3(g, |s| {
        // GLES leaves a NULL array undefined; the driver never writes
        // through one (a Kandelo choice, as glGenVertexArrays').
        if n < 0 || (ids.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = s.feedback_mut().reserve();
            // SAFETY: the caller's array holds n names.
            unsafe { ids.add(i).write(name) };
        }
    });
}

/// `glDeleteTransformFeedbacks` (ES 3.0.6 §2.15.1): a negative `n` is
/// `GL_INVALID_VALUE`, an active object among the names
/// `GL_INVALID_OPERATION` (`Objects::delete`). Orphans only a deleted
/// object held are destroyed.
///
/// # Safety
/// `ids` is NULL or readable for `n` names.
pub unsafe fn delete_transform_feedbacks(g: &mut impl Gpu, n: GLsizei, ids: *const GLuint) {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        if n < 0 || (ids.is_null() && n > 0) {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        // SAFETY: the caller's array holds n names.
        let names: Vec<GLuint> = (0..n as usize).map(|i| unsafe { ids.add(i).read_unaligned() }).collect();
        match c.gl.feedback_mut().delete(&names) {
            Ok(()) => c.gl.release_orphan_buffers(),
            Err(error) => c.gl.set_error(error),
        }
        c.push_released(dev, "glDeleteTransformFeedbacks");
    });
}

/// `glIsTransformFeedback` (ES 3.0.6 §6.1.11).
pub fn is_transform_feedback(g: &mut impl Gpu, id: GLuint) -> GLboolean {
    if es3(g, |s| s.feedback().exists(id)) == Some(true) { GL_TRUE } else { GL_FALSE }
}

/// `glBindTransformFeedback` (ES 3.0.6 §2.15.1): `GL_TRANSFORM_FEEDBACK`
/// is the only target (`GL_INVALID_ENUM`); see `Objects::bind`.
pub fn bind_transform_feedback(g: &mut impl Gpu, target: GLenum, id: GLuint) {
    es3(g, |s| {
        if target != es3::GL_TRANSFORM_FEEDBACK {
            return s.set_error(GL_INVALID_ENUM);
        }
        if let Err(error) = s.feedback_mut().bind(id) {
            s.set_error(error);
        }
    });
}

/// `glBeginTransformFeedback` (ES 3.0.6 §2.15.2): `GL_INVALID_ENUM` for a
/// mode other than `GL_POINTS`, `GL_LINES` and `GL_TRIANGLES`;
/// `GL_INVALID_OPERATION` while active, with no program in use or one
/// that captures nothing, and with a binding point it writes holding no
/// buffer. Nothing is encoded (module docs).
pub fn begin_transform_feedback(g: &mut impl Gpu, mode: GLenum) {
    es3(g, |s| {
        if !matches!(mode, GL_POINTS | GL_LINES | GL_TRIANGLES) {
            return s.set_error(GL_INVALID_ENUM);
        }
        if s.feedback().active() {
            return s.set_error(GL_INVALID_OPERATION);
        }
        let program = s.programs().current();
        let Some(executable) = s.programs().executable_shared().cloned() else {
            return s.set_error(GL_INVALID_OPERATION);
        };
        if executable.feedback.is_empty() {
            return s.set_error(GL_INVALID_OPERATION);
        }
        let strides = strides(&executable);
        let used = strides.iter().take_while(|&&b| b != 0).count();
        if s.feedback().points()[..used].iter().any(|p| p.buffer == 0) {
            return s.set_error(GL_INVALID_OPERATION);
        }
        let session = Session {
            mode,
            paused: false,
            program,
            executable,
            strides,
            written: [0; POINTS],
            primitives: 0,
        };
        s.feedback_mut().bound_mut().session = Some(session);
    });
}

/// `glEndTransformFeedback` (ES 3.0.6 §2.15.2): `GL_INVALID_OPERATION`
/// unless active. The session's executable, if nothing else uses it any
/// more, is destroyed.
pub fn end_transform_feedback(g: &mut impl Gpu) {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        match c.gl.feedback_mut().bound_mut().session.take() {
            Some(session) => {
                drop(session);
                c.release_programs(dev, "glEndTransformFeedback");
            }
            None => c.gl.set_error(GL_INVALID_OPERATION),
        }
    });
}

/// `glPauseTransformFeedback` (`pause`) and `glResumeTransformFeedback`
/// (ES 3.0.6 §2.15.2): `GL_INVALID_OPERATION` unless active and, to
/// pause, not paused, or to resume, paused.
pub fn pause_transform_feedback(g: &mut impl Gpu, pause: bool) {
    es3(g, |s| match s.feedback_mut().bound_mut().session.as_mut() {
        Some(session) if session.paused != pause => session.paused = pause,
        _ => s.set_error(GL_INVALID_OPERATION),
    });
}
