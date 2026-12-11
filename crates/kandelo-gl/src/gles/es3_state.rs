//! OpenGL ES 3.0 context state that binds objects and selects buffers:
//! the indexed buffer bindings, and the draw and read buffers (ES 3.0.6
//! §2.10.1.1, §4.2.1, §4.3.1), with the queries of each. Sampler objects
//! and their bindings are `sampler`'s, transform feedback objects
//! `feedback`'s.
//!
//! Ownership: the state lives in `State`; these are the calls, each of
//! which an ES 2.0 context refuses with `GL_INVALID_OPERATION`
//! (`require_es3`). Each use acts on it there, never here: a draw binds
//! the uniform buffer range each block of its program reads (`draw`),
//! and `glReadPixels` and the texture copies read only the image the read
//! buffer selects.

use super::state::State;
use super::*;

/// Runs `f` on the current context's state if it runs ES 3.0; an ES 2.0
/// context records `GL_INVALID_OPERATION` instead.
fn es3<G: Gpu, R>(g: &mut G, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    with_context(g, |c, _| if require_es3(c) { Some(f(&mut c.gl)) } else { None }).flatten()
}

/// `glBindBufferBase` (ES 3.0.6 §2.10.1.1).
pub fn bind_buffer_base(g: &mut impl Gpu, target: GLenum, index: GLuint, buffer: GLuint) {
    es3(g, |s| s.bind_buffer_indexed(target, index, buffer, None));
}

/// `glBindBufferRange` (ES 3.0.6 §2.10.1.1).
pub fn bind_buffer_range(
    g: &mut impl Gpu,
    target: GLenum,
    index: GLuint,
    buffer: GLuint,
    offset: GLintptr,
    size: GLsizeiptr,
) {
    es3(g, |s| s.bind_buffer_indexed(target, index, buffer, Some((offset as i64, size as i64))));
}

/// `glGetIntegeri_v` and `glGetInteger64i_v` before conversion: the value
/// of `pname` at `index`, or `None` after recording the error.
pub fn get_integer_i(g: &mut impl Gpu, pname: GLenum, index: GLuint) -> Option<i64> {
    es3(g, |s| s.indexed_query(pname, index).map_err(|error| s.set_error(error)).ok()).flatten()
}

/// `glDrawBuffers` (ES 3.0.6 §4.2.1): `n` outside [0,
/// `GL_MAX_DRAW_BUFFERS`] is `GL_INVALID_VALUE`; the values are checked
/// by `State::draw_buffers`.
///
/// # Safety
/// `bufs` is readable for `n` values when `n` is in that range.
pub unsafe fn draw_buffers(g: &mut impl Gpu, n: GLsizei, bufs: *const GLenum) {
    es3(g, |s| {
        if !(0..=state::DRAW_BUFFERS as GLsizei).contains(&n) {
            return s.set_error(GL_INVALID_VALUE);
        }
        // GLES leaves a NULL array undefined; the driver never reads
        // through one (a Kandelo choice, as glReadPixels').
        if bufs.is_null() && n > 0 {
            return s.set_error(GL_INVALID_VALUE);
        }
        let mut values = [GL_NONE; state::DRAW_BUFFERS];
        for (i, v) in values.iter_mut().enumerate().take(n as usize) {
            // SAFETY: as the contract says.
            *v = unsafe { bufs.add(i).read() };
        }
        s.draw_buffers(&values[..n as usize]);
    });
}

/// `glReadBuffer` (ES 3.0.6 §4.3.1).
pub fn read_buffer(g: &mut impl Gpu, src: GLenum) {
    es3(g, |s| s.read_buffer(src));
}

/// `glGetQueryiv` (ES 3.0.6 §6.1.7): `GL_CURRENT_QUERY` of one of the
/// three query targets, the name of the query active for it, else 0
/// (`query::Queries::current`). Another target or pname is
/// `GL_INVALID_ENUM`; both lists are complete for ES 3.0.
pub fn get_query(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<GLint> {
    es3(g, |s| {
        let targets = [
            es3::GL_ANY_SAMPLES_PASSED,
            es3::GL_ANY_SAMPLES_PASSED_CONSERVATIVE,
            es3::GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN,
        ];
        if !targets.contains(&target) || pname != es3::GL_CURRENT_QUERY {
            s.set_error(GL_INVALID_ENUM);
            return None;
        }
        Some(s.queries().current(target) as GLint)
    })
    .flatten()
}
