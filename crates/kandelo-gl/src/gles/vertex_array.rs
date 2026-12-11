//! Vertex array objects (OpenGL ES 3.0.6 §2.10): the GL calls that create,
//! bind, delete and query them, the calls that change the buffers an
//! object holds, `glVertexAttribPointer`, `glVertexAttribIPointer` and
//! `glBindBuffer`, and ES 3.0's other generic attribute calls: integer
//! current values (`glVertexAttribI4*`), divisors and the integer queries.
//!
//! Ownership: a vertex array object is driver state only, kept by `State`
//! (its module docs say how), since the executor has one vertex array
//! state that `draw` brings to the bound object's at each draw. The four
//! vertex array object calls are ES 3.0's: an ES 2.0 context refuses each
//! with `GL_INVALID_OPERATION` (`require_es3`) and keeps its one default
//! object.
//!
//! A call that can let go of a deleted buffer's last holder (deleting a
//! vertex array object, or replacing an array's or the element array's
//! buffer) queues the destroy records `State` made for it (`push_released`)
//! before it returns, as `glDeleteBuffers` encodes its own.

use super::*;

/// Runs `f` on the calling thread's current context, then queues the
/// destroy records of the orphans it let go of.
fn release_call<G: Gpu, R>(g: &mut G, call: &'static str, f: impl FnOnce(&mut Context) -> R) -> Option<R> {
    with_context(g, |c, dev| {
        let out = f(c);
        c.push_released(dev, call);
        out
    })
}

/// `glGenVertexArrays` (ES 3.0.6 §2.10): `n` names in use by no vertex
/// array object and returned by no earlier call. The objects are created
/// at their first bind.
///
/// # Safety
/// `arrays` is NULL or writable for `n` names.
pub unsafe fn gen_vertex_arrays(g: &mut impl Gpu, n: GLsizei, arrays: *mut GLuint) {
    with_context(g, |c, _| {
        if !require_es3(c) {
            return;
        }
        // GLES leaves a NULL array undefined; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if n < 0 || (arrays.is_null() && n > 0) {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = c.gl.reserve_vertex_array_name();
            // SAFETY: the caller's array holds n names.
            unsafe { arrays.add(i).write(name) };
        }
    });
}

/// `glBindVertexArray` (ES 3.0.6 §2.10).
pub fn bind_vertex_array(g: &mut impl Gpu, array: GLuint) {
    with_context(g, |c, _| {
        if require_es3(c) {
            c.gl.bind_vertex_array(array);
        }
    });
}

/// `glDeleteVertexArrays` (ES 3.0.6 §2.10): 0 and unused names are
/// ignored; deleting the bound object binds the default one.
///
/// # Safety
/// `arrays` is NULL or readable for `n` names.
pub unsafe fn delete_vertex_arrays(g: &mut impl Gpu, n: GLsizei, arrays: *const GLuint) {
    release_call(g, "glDeleteVertexArrays", |c| {
        if !require_es3(c) {
            return;
        }
        if n < 0 || (arrays.is_null() && n > 0) {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { arrays.add(i).read_unaligned() };
            c.gl.delete_vertex_array(name);
        }
    });
}

/// `glIsVertexArray` (ES 3.0.6 §6.1.10): a name bound at least once and
/// not deleted.
pub fn is_vertex_array(g: &mut impl Gpu, array: GLuint) -> GLboolean {
    let exists = with_context(g, |c, _| require_es3(c) && c.gl.vertex_array_exists(array));
    if exists == Some(true) { GL_TRUE } else { GL_FALSE }
}

/// `glVertexAttribPointer` (§2.8, ES 3.0.6 §2.9.6).
pub fn vertex_attrib_pointer(
    g: &mut impl Gpu,
    index: GLuint,
    size: GLint,
    type_: GLenum,
    normalized: bool,
    stride: GLsizei,
    pointer: usize,
) {
    release_call(g, "glVertexAttribPointer", |c| {
        c.gl.vertex_attrib_pointer(index, size, type_, normalized, stride, pointer)
    });
}

/// `glBindBuffer` (§2.9): with a vertex array object bound, replacing its
/// element array buffer may let go of an orphan.
pub fn bind_buffer(g: &mut impl Gpu, target: GLenum, buffer: GLuint) {
    release_call(g, "glBindBuffer", |c| c.gl.bind_buffer(target, buffer));
}

/// `glVertexAttribIPointer` (ES 3.0.6 §2.9): an integer array, with the
/// rules of `glVertexAttribPointer` (§2.9.6 included) and the integer
/// types.
pub fn vertex_attrib_i_pointer(
    g: &mut impl Gpu,
    index: GLuint,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: usize,
) {
    release_call(g, "glVertexAttribIPointer", |c| {
        if require_es3(c) {
            c.gl.vertex_attrib_i_pointer(index, size, type_, stride, pointer)
        }
    });
}

/// `glVertexAttribI4i` and `glVertexAttribI4ui` (ES 3.0.6 §2.8): four
/// integers of `kind` (`ValueKind::Int` or `ValueKind::Uint`), as bits.
pub fn vertex_attrib_i(g: &mut impl Gpu, index: GLuint, kind: state::ValueKind, bits: [u32; 4]) {
    with_context(g, |c, _| {
        if require_es3(c) {
            c.gl.vertex_attrib_i(index, kind, bits)
        }
    });
}

/// `glVertexAttribI4iv` and `glVertexAttribI4uiv`: as `vertex_attrib_i`,
/// from four integers at `v`.
///
/// # Safety
/// `v` is NULL or readable for 4 integers.
pub unsafe fn vertex_attrib_i_v(g: &mut impl Gpu, index: GLuint, kind: state::ValueKind, v: *const u32) {
    with_context(g, |c, _| {
        if !require_es3(c) {
            return;
        }
        // GLES leaves a NULL array undefined; the driver never reads
        // through one (a Kandelo choice, as glVertexAttrib4fv's).
        if v.is_null() {
            return c.gl.set_error(GL_INVALID_VALUE);
        }
        // SAFETY: the caller's array holds 4 integers.
        let bits = core::array::from_fn(|i| unsafe { v.add(i).read_unaligned() });
        c.gl.vertex_attrib_i(index, kind, bits)
    });
}

/// `glVertexAttribDivisor` (ES 3.0.6 §2.9.3).
pub fn vertex_attrib_divisor(g: &mut impl Gpu, index: GLuint, divisor: GLuint) {
    with_context(g, |c, _| {
        if require_es3(c) {
            c.gl.vertex_attrib_divisor(index, divisor)
        }
    });
}

/// `glGetVertexAttribIiv` and `glGetVertexAttribIuiv` (ES 3.0.6 §6.1.12)
/// before conversion to the caller's type: the values' bits and count,
/// `None` after an error.
pub fn get_vertex_attrib_i(g: &mut impl Gpu, index: GLuint, pname: GLenum) -> Option<([u32; 4], usize)> {
    with_context(g, |c, _| if require_es3(c) { c.gl.vertex_attrib_query_i(index, pname) } else { None }).flatten()
}
