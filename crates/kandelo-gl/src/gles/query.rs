//! Asynchronous queries (OpenGL ES 3.0.6 §2.14, §6.1.7): the query
//! objects, the GL calls that make, begin, end and delete them, and their
//! results.
//!
//! Ownership: the objects are driver state (`Queries`, kept by `State`),
//! one set per context, since ES 3.0 shares no query objects between
//! contexts. `glGenQueries` reserves names; a name's object exists from
//! its first `glBeginQuery`, which fixes its target (§2.14).
//!
//! `GL_ANY_SAMPLES_PASSED` and `GL_ANY_SAMPLES_PASSED_CONSERVATIVE` are one
//! target for being active (§2.14: a begin of either while a query of
//! either is active is `GL_INVALID_OPERATION`), so a context has at most
//! one active occlusion query and one active
//! `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN` query.
//!
//! `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN` is counted here, not asked
//! of the GPU. ES 3.0 has no geometry shaders, a capturing draw must
//! match the session's mode, and a draw that would write past a binding's
//! range is `GL_INVALID_OPERATION` (§2.15.2), so every primitive a
//! capturing draw emits is written, and the driver knows how many when it
//! encodes the draw (`feedback::captured`). Its result is available at
//! the end.
//!
//! An occlusion query's answer depends on the depth and stencil tests,
//! discarded fragments and clipping, which only rendering decides, so it
//! is the GPU's: the begin and end are `QueryBegin` and `QueryEnd` records,
//! and the end names a word the executor writes the result into before
//! the submission retires (`CommandBuffer::record_result`, which holds the
//! word until then, whatever happens to the query or the context).
//! `GL_QUERY_RESULT` submits the end's stream if it is still queued and
//! waits for that submission; `GL_QUERY_RESULT_AVAILABLE` submits it too,
//! so the query completes in finite time as §2.14 requires, and polls it
//! with a zero timeout. Deleting an active occlusion query ends it with no
//! result (`kgpu_stream::query::NO_RESULT`).

use super::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};
use kgpu_stream::query::NO_RESULT;

/// A zero-timeout wait on a submission that has not retired.
const ETIME: i32 = -62;

/// The three targets §2.14 defines.
const TARGETS: [GLenum; 3] = [
    es3::GL_ANY_SAMPLES_PASSED,
    es3::GL_ANY_SAMPLES_PASSED_CONSERVATIVE,
    es3::GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN,
];

fn is_occlusion(target: GLenum) -> bool {
    matches!(target, es3::GL_ANY_SAMPLES_PASSED | es3::GL_ANY_SAMPLES_PASSED_CONSERVATIVE)
}

/// What a query object knows of its result.
#[derive(Debug)]
enum Answer {
    /// Never ended since its begin: active.
    Active,
    /// An active transform feedback query's primitives so far.
    Counting(u64),
    /// The result, available.
    Known(u32),
    /// An ended occlusion query's result: written into `word` before the
    /// context's submission `ordinal` retires.
    Gpu { word: Arc<AtomicU32>, ordinal: u64 },
}

#[derive(Debug)]
struct Query {
    target: GLenum,
    answer: Answer,
}

/// A context's query objects, the names `glGenQueries` reserved, and the
/// active query of each target.
#[derive(Debug)]
pub struct Queries {
    objects: BTreeMap<GLuint, Query>,
    reserved: BTreeSet<GLuint>,
    next: GLuint,
    /// The active occlusion query, of either target.
    occlusion: Option<GLuint>,
    /// The active `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN` query.
    feedback: Option<GLuint>,
}

impl Default for Queries {
    fn default() -> Self {
        Self::new()
    }
}

impl Queries {
    pub fn new() -> Self {
        Self { objects: BTreeMap::new(), reserved: BTreeSet::new(), next: 1, occlusion: None, feedback: None }
    }

    /// The active query slot of `target`, one of `TARGETS`.
    fn slot(&mut self, target: GLenum) -> &mut Option<GLuint> {
        if is_occlusion(target) { &mut self.occlusion } else { &mut self.feedback }
    }

    /// `GL_CURRENT_QUERY` of `target`, one of `TARGETS`: the active
    /// query's name if it was begun for exactly `target`, else 0.
    pub fn current(&self, target: GLenum) -> GLuint {
        let active = if is_occlusion(target) { self.occlusion } else { self.feedback };
        active.filter(|name| self.objects[name].target == target).unwrap_or(0)
    }

    /// `glIsQuery` (§6.1.7): a name whose object a begin created.
    pub fn exists(&self, name: GLuint) -> bool {
        self.objects.contains_key(&name)
    }

    fn is_active(&self, name: GLuint) -> bool {
        self.occlusion == Some(name) || self.feedback == Some(name)
    }

    /// A name no object uses and no earlier `glGenQueries` returned.
    fn reserve(&mut self) -> GLuint {
        let mut name = self.next;
        while name == 0 || self.objects.contains_key(&name) || self.reserved.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next = name.wrapping_add(1);
        self.reserved.insert(name);
        name
    }

    /// A capturing draw wrote `primitives` primitives: the active
    /// transform feedback query counts them.
    pub(crate) fn primitives_written(&mut self, primitives: u64) {
        let Some(name) = self.feedback else { return };
        if let Some(Query { answer: Answer::Counting(n), .. }) = self.objects.get_mut(&name) {
            *n = n.saturating_add(primitives);
        }
    }

    /// Ends the active query of `target`'s slot, if it was begun for
    /// `target` (§2.14), and answers its name.
    fn end(&mut self, target: GLenum) -> Result<GLuint, GLenum> {
        let name = self.slot(target).ok_or(GL_INVALID_OPERATION)?;
        if self.objects[&name].target != target {
            return Err(GL_INVALID_OPERATION);
        }
        *self.slot(target) = None;
        Ok(name)
    }
}

/// Runs `f` on the current context's state if it runs ES 3.0; an ES 2.0
/// context records `GL_INVALID_OPERATION` instead.
fn es3<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut state::State) -> R) -> Option<R> {
    with_context(g, |c, _| if require_es3(c) { Some(f(&mut c.gl)) } else { None }).flatten()
}

/// `glGenQueries` (ES 3.0.6 §2.14): `n` names in use by no object and
/// returned by no earlier call. A negative `n` is `GL_INVALID_VALUE`.
///
/// # Safety
/// `ids` is NULL or writable for `n` names.
pub unsafe fn gen_queries(g: &mut impl Gpu, n: GLsizei, ids: *mut GLuint) {
    es3(g, |s| {
        // GLES leaves a NULL array undefined; the driver never writes
        // through one, as glGenTransformFeedbacks' does not.
        if n < 0 || (ids.is_null() && n > 0) {
            return s.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = s.queries_mut().reserve();
            // SAFETY: the caller's array holds n names.
            unsafe { ids.add(i).write(name) };
        }
    });
}

/// `glDeleteQueries` (ES 3.0.6 §2.14): a negative `n` is
/// `GL_INVALID_VALUE`; 0 and names of no query are ignored. An active
/// query among them ends first, an occlusion query with no result.
///
/// # Safety
/// `ids` is NULL or readable for `n` names.
pub unsafe fn delete_queries(g: &mut impl Gpu, n: GLsizei, ids: *const GLuint) {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        if n < 0 || (ids.is_null() && n > 0) {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { ids.add(i).read_unaligned() };
            let queries = c.gl.queries_mut();
            queries.reserved.remove(&name);
            if queries.feedback == Some(name) {
                queries.feedback = None;
            }
            if queries.occlusion == Some(name) {
                queries.occlusion = None;
                let target = queries.objects[&name].target;
                c.push(dev, "glDeleteQueries", Command::QueryEnd { target, dst: NO_RESULT });
            }
            c.gl.queries_mut().objects.remove(&name);
        }
    });
}

/// `glIsQuery` (ES 3.0.6 §6.1.7): a name `glGenQueries` returned is a
/// query only once a begin has created its object.
pub fn is_query(g: &mut impl Gpu, id: GLuint) -> GLboolean {
    if es3(g, |s| s.queries().exists(id)) == Some(true) { GL_TRUE } else { GL_FALSE }
}

/// `glBeginQuery` (ES 3.0.6 §2.14): `GL_INVALID_ENUM` for another target;
/// `GL_INVALID_OPERATION` while a query of the target is active (the two
/// occlusion targets as one), for name 0 or one `glGenQueries` did not
/// return (or since deleted), for an active query, and for a query of
/// another target.
pub fn begin_query(g: &mut impl Gpu, target: GLenum, id: GLuint) {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        if !TARGETS.contains(&target) {
            return c.gl.set_error(GL_INVALID_ENUM);
        }
        let queries = c.gl.queries_mut();
        let known = queries.objects.get(&id).map(|q| q.target);
        let refused = queries.slot(target).is_some()
            || id == 0
            || (known.is_none() && !queries.reserved.contains(&id))
            || queries.is_active(id)
            || known.is_some_and(|t| t != target);
        if refused {
            return c.gl.set_error(GL_INVALID_OPERATION);
        }
        queries.reserved.remove(&id);
        let answer = if is_occlusion(target) { Answer::Active } else { Answer::Counting(0) };
        queries.objects.insert(id, Query { target, answer });
        *queries.slot(target) = Some(id);
        if is_occlusion(target) {
            c.push(dev, "glBeginQuery", Command::QueryBegin { target });
        }
    });
}

/// `glEndQuery` (ES 3.0.6 §2.14): `GL_INVALID_ENUM` for another target,
/// `GL_INVALID_OPERATION` when no query of `target` is active. A
/// transform feedback query's count is its result; an occlusion query's
/// result is the word its `QueryEnd` names (module docs).
pub fn end_query(g: &mut impl Gpu, target: GLenum) {
    with_context(g, |c, dev| {
        if !require_es3(c) {
            return;
        }
        if !TARGETS.contains(&target) {
            return c.gl.set_error(GL_INVALID_ENUM);
        }
        let name = match c.gl.queries_mut().end(target) {
            Ok(name) => name,
            Err(error) => return c.gl.set_error(error),
        };
        let answer = if is_occlusion(target) {
            let word = Arc::new(AtomicU32::new(0));
            c.call = "glEndQuery";
            if let Err(errno) = c.cmds.record_result(dev, |dst| Command::QueryEnd { target, dst }, word.clone()) {
                // The context is lost: the query never answers, and a
                // `GL_QUERY_RESULT` of it is the loss's.
                c.fail(dev, "glEndQuery", "submit", errno);
            }
            Answer::Gpu { word, ordinal: c.cmds.submissions() }
        } else {
            let Some(Query { answer: Answer::Counting(n), .. }) = c.gl.queries().objects.get(&name) else {
                unreachable!("an active transform feedback query counts")
            };
            Answer::Known(u32::try_from(*n).unwrap_or(u32::MAX))
        };
        c.gl.queries_mut().objects.get_mut(&name).expect("the ended query").answer = answer;
    });
}

/// What `glGetQueryObjectuiv` found under the lock.
enum Found {
    Value(GLuint),
    /// An occlusion result: written into `word` once submission `seqno`
    /// of kgpu context `kgpu` retires.
    Wait { word: Arc<AtomicU32>, kgpu: u32, seqno: u64 },
}

/// `glGetQueryObjectuiv` (ES 3.0.6 §6.1.7): `GL_INVALID_ENUM` for a pname
/// other than `GL_QUERY_RESULT` and `GL_QUERY_RESULT_AVAILABLE`;
/// `GL_INVALID_OPERATION` for a name with no query object and for the
/// active query. On a lost context `GL_QUERY_RESULT_AVAILABLE` answers
/// `GL_TRUE`, so a program polling it ends (`GL_KHR_robustness`), and
/// `GL_QUERY_RESULT` writes nothing.
///
/// # Safety
/// `params` is NULL or writable for one value.
pub unsafe fn get_query_objectuiv(g: &mut impl Gpu, id: GLuint, pname: GLenum, params: *mut GLuint) {
    const CALL: &str = "glGetQueryObjectuiv";
    let write = |value: GLuint| {
        if !params.is_null() {
            // SAFETY: as the contract says.
            unsafe { params.write(value) }
        }
    };
    let available = pname == es3::GL_QUERY_RESULT_AVAILABLE;
    let found = with_context(g, |c, dev| {
        if !require_es3(c) {
            return None;
        }
        if !available && pname != es3::GL_QUERY_RESULT {
            c.gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        let queries = c.gl.queries();
        let Some(query) = queries.objects.get(&id).filter(|_| !queries.is_active(id)) else {
            c.gl.set_error(GL_INVALID_OPERATION);
            return None;
        };
        let (word, ordinal) = match &query.answer {
            Answer::Known(value) => return Some(Found::Value(if available { GLuint::from(GL_TRUE) } else { *value })),
            Answer::Gpu { word, ordinal } => (word.clone(), *ordinal),
            Answer::Active | Answer::Counting(_) => unreachable!("an ended query has an answer"),
        };
        // Still queued: submitted now, so it completes (§2.14). A failed
        // submit loses the context, and the GPU writes no result.
        if c.cmds.submissions() == ordinal && c.flush(dev, CALL).is_err() {
            return available.then_some(Found::Value(GLuint::from(GL_TRUE)));
        }
        Some(match c.cmds.seqno_of(ordinal) {
            Some(seqno) => Found::Wait { word, kgpu: c.kgpu_context(), seqno },
            // Retired: the word holds the result.
            None => Found::Value(if available { GLuint::from(GL_TRUE) } else { word.load(Ordering::Acquire) }),
        })
    });
    let found = match found {
        Some(Some(found)) => found,
        Some(None) => return,
        // No current context, or a lost one (`with_context` recorded
        // `GL_CONTEXT_LOST_KHR`).
        None => {
            if available && current_is_lost(g) {
                write(GLuint::from(GL_TRUE));
            }
            return;
        }
    };
    let (word, kgpu, seqno) = match found {
        Found::Value(value) => return write(value),
        Found::Wait { word, kgpu, seqno } => (word, kgpu, seqno),
    };
    let result = if available { g.wait_timeout(kgpu, seqno, 0) } else { g.wait(kgpu, seqno) };
    if available && result == Err(ETIME) {
        return write(GLuint::from(GL_FALSE));
    }
    if !apply_wait(g, CALL, seqno, result) {
        // The context is lost now: the GPU writes no result.
        if available {
            write(GLuint::from(GL_TRUE));
        }
        return;
    }
    write(if available { GLuint::from(GL_TRUE) } else { word.load(Ordering::Acquire) });
}

/// Whether the calling thread's current context is lost.
fn current_is_lost(g: &mut impl Gpu) -> bool {
    let Some((_, r)) = egl::current() else { return false };
    call(g, |drv, _| drv.context_mut(r).is_some_and(|c| c.is_lost()))
}
