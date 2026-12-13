//! OpenGL ES 3.0's uniform block queries and bindings (OpenGL ES 3.0.6
//! §2.12.6 and §6.1.12): what `kandelo-glsl` reflected at the program's
//! last successful link, and the binding point each of its blocks reads.
//!
//! The reflection is the linker's (`LinkedProgram::blocks`): every block
//! the emitted program declares is active, each element of a block array
//! a block `B[i]` of its own, in the order the emitted program names them,
//! and each block's members are active uniforms with no location, named
//! `B.m` for a block with an instance name and `m` for one without. A
//! block's data size is its `std140` size, rounded up to a multiple of 16
//! bytes, which is at least what any WebGL 2 engine needs for it (the
//! executor binds no less at a draw).
//!
//! Bindings are executable state, as uniform values are: zero after each
//! successful link, set by `glUniformBlockBinding`, and read by the next
//! draw (`draw.rs`), which binds the buffer range at each block's point.
//! Every call here is ES 3.0's: `GL_INVALID_OPERATION` on an ES 2.0
//! context. The NULL choices are the program module's: a NULL array with
//! a count that needs it is `GL_INVALID_VALUE`, a NULL name matches
//! nothing, and a NULL result is not written.

use super::*;
use super::program::{c_name, check_buffer, es3_objects, terminated_len, write_string};
use kandelo_glsl::ActiveUniform;

/// The pnames `glGetActiveUniformsiv` takes (OpenGL ES 3.0.6 Table 6.15).
const UNIFORM_PNAMES: [GLenum; 8] = [
    es3::GL_UNIFORM_TYPE,
    es3::GL_UNIFORM_SIZE,
    es3::GL_UNIFORM_NAME_LENGTH,
    es3::GL_UNIFORM_BLOCK_INDEX,
    es3::GL_UNIFORM_OFFSET,
    es3::GL_UNIFORM_ARRAY_STRIDE,
    es3::GL_UNIFORM_MATRIX_STRIDE,
    es3::GL_UNIFORM_IS_ROW_MAJOR,
];

/// The value of `pname`, one of `UNIFORM_PNAMES`, for one active uniform
/// (§6.1.12): -1 for the block index, offset and strides of a
/// default-block uniform, and 0 for whether it is row-major; a member of
/// a block that is no array or no matrix has array or matrix stride 0.
fn uniform_value(u: &ActiveUniform, pname: GLenum) -> GLint {
    let place = |f: fn(&kandelo_glsl::BlockPlace) -> u32| u.block.as_ref().map_or(-1, |b| f(b) as GLint);
    match pname {
        es3::GL_UNIFORM_TYPE => u.ty as GLint,
        es3::GL_UNIFORM_SIZE => u.size,
        es3::GL_UNIFORM_NAME_LENGTH => terminated_len(u.name.as_bytes()),
        es3::GL_UNIFORM_BLOCK_INDEX => place(|b| b.block),
        es3::GL_UNIFORM_OFFSET => place(|b| b.offset),
        es3::GL_UNIFORM_ARRAY_STRIDE => place(|b| b.array_stride),
        es3::GL_UNIFORM_MATRIX_STRIDE => place(|b| b.matrix_stride),
        _ => GLint::from(u.block.as_ref().is_some_and(|b| b.row_major)),
    }
}

/// `glGetUniformIndices` (OpenGL ES 3.0.6 §2.12.6): the active uniform
/// index of each of `count` names, as `glGetActiveUniform` names them (an
/// array also without its final `[0]`), or `GL_INVALID_INDEX` for a name
/// that is not active (every name, without a successful link).
///
/// # Safety
/// `names` is NULL or readable for `count` pointers, each NULL or a
/// NUL-terminated string; `indices` is NULL or writable for `count`
/// values.
pub unsafe fn get_uniform_indices(
    g: &mut impl Gpu,
    program: GLuint,
    count: GLsizei,
    names: *const *const GLchar,
    indices: *mut GLuint,
) {
    es3_objects(g, |o| {
        let linked = o.program_blocks(program)?.map(|(l, _)| l);
        if count < 0 || (count > 0 && (names.is_null() || indices.is_null())) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..count as usize {
            // SAFETY: the caller's arrays hold `count` entries.
            let name = unsafe { c_name(names.add(i).read_unaligned()) };
            let index = name
                .and_then(|n| core::str::from_utf8(n).ok())
                .and_then(|n| linked?.uniform_index(n))
                .unwrap_or(es3::GL_INVALID_INDEX);
            // SAFETY: as above.
            unsafe { indices.add(i).write_unaligned(index) };
        }
        Ok(())
    });
}

/// `glGetActiveUniformsiv` (OpenGL ES 3.0.6 §2.12.6): `pname` of each of
/// `count` active uniforms. An index past `GL_ACTIVE_UNIFORMS` (every
/// index, without a successful link) is `GL_INVALID_VALUE` before
/// anything is written.
///
/// # Safety
/// `indices` is NULL or readable for `count` values; `params` is NULL or
/// writable for `count` values.
pub unsafe fn get_active_uniformsiv(
    g: &mut impl Gpu,
    program: GLuint,
    count: GLsizei,
    indices: *const GLuint,
    pname: GLenum,
    params: *mut GLint,
) {
    es3_objects(g, |o| {
        let linked = o.program_blocks(program)?.map(|(l, _)| l);
        let uniforms = linked.map_or(&[][..], |l| &l.uniforms[..]);
        if count < 0 {
            return Err(GL_INVALID_VALUE);
        }
        if !UNIFORM_PNAMES.contains(&pname) {
            return Err(GL_INVALID_ENUM);
        }
        if count > 0 && (indices.is_null() || params.is_null()) {
            return Err(GL_INVALID_VALUE);
        }
        // SAFETY: the caller's array holds `count` indices.
        let index = |i: usize| unsafe { indices.add(i).read_unaligned() } as usize;
        if (0..count as usize).any(|i| index(i) >= uniforms.len()) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..count as usize {
            let value = uniform_value(&uniforms[index(i)], pname);
            // SAFETY: the caller's array holds `count` values.
            unsafe { params.add(i).write_unaligned(value) };
        }
        Ok(())
    });
}

/// `glGetUniformBlockIndex` (OpenGL ES 3.0.6 §2.12.6): the index of the
/// active block `name`, an element of a block array as `B[i]`, or
/// `GL_INVALID_INDEX` for a name that is not one (every name, without a
/// successful link) or after an error.
///
/// # Safety
/// `name` is NULL or a NUL-terminated string.
pub unsafe fn get_uniform_block_index(g: &mut impl Gpu, program: GLuint, name: *const GLchar) -> GLuint {
    es3_objects(g, |o| {
        let linked = o.program_blocks(program)?.map(|(l, _)| l);
        // SAFETY: as the contract says.
        let name = unsafe { c_name(name) }.and_then(|n| core::str::from_utf8(n).ok());
        Ok(name.and_then(|n| linked?.block_index(n)).unwrap_or(es3::GL_INVALID_INDEX))
    })
    .unwrap_or(es3::GL_INVALID_INDEX)
}

/// `glGetActiveUniformBlockiv` (OpenGL ES 3.0.6 §2.12.6): `pname` of
/// active block `index`, one value, or for
/// `GL_UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES` one for each of its active
/// uniforms. `GL_INVALID_ENUM` for another pname, `GL_INVALID_VALUE` for
/// an index past `GL_ACTIVE_UNIFORM_BLOCKS` (every index, without a
/// successful link).
///
/// # Safety
/// `params` is NULL or writable for the values `pname` answers.
pub unsafe fn get_active_uniform_blockiv(
    g: &mut impl Gpu,
    program: GLuint,
    index: GLuint,
    pname: GLenum,
    params: *mut GLint,
) {
    es3_objects(g, |o| {
        let blocks = o.program_blocks(program)?;
        if !matches!(
            pname,
            es3::GL_UNIFORM_BLOCK_BINDING
                | es3::GL_UNIFORM_BLOCK_DATA_SIZE
                | es3::GL_UNIFORM_BLOCK_NAME_LENGTH
                | es3::GL_UNIFORM_BLOCK_ACTIVE_UNIFORMS
                | es3::GL_UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES
                | es3::GL_UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER
                | es3::GL_UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER
        ) {
            return Err(GL_INVALID_ENUM);
        }
        let (linked, bindings) = blocks.ok_or(GL_INVALID_VALUE)?;
        let block = linked.blocks.get(index as usize).ok_or(GL_INVALID_VALUE)?;
        if params.is_null() {
            return Ok(());
        }
        let value = match pname {
            es3::GL_UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => {
                for (i, &u) in block.uniforms.iter().enumerate() {
                    // SAFETY: the caller's array holds one value for each
                    // of the block's GL_UNIFORM_BLOCK_ACTIVE_UNIFORMS.
                    unsafe { params.add(i).write_unaligned(u as GLint) };
                }
                return Ok(());
            }
            es3::GL_UNIFORM_BLOCK_BINDING => bindings[index as usize] as GLint,
            es3::GL_UNIFORM_BLOCK_DATA_SIZE => block.data_size as GLint,
            es3::GL_UNIFORM_BLOCK_NAME_LENGTH => terminated_len(block.name.as_bytes()),
            es3::GL_UNIFORM_BLOCK_ACTIVE_UNIFORMS => block.uniforms.len() as GLint,
            es3::GL_UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER => GLint::from(block.vertex),
            _ => GLint::from(block.fragment),
        };
        // SAFETY: as the contract says.
        unsafe { params.write_unaligned(value) };
        Ok(())
    });
}

/// `glGetActiveUniformBlockName` (OpenGL ES 3.0.6 §2.12.6): active block
/// `index`'s name, written as `glGetActiveUniform` writes a uniform's.
/// `GL_INVALID_VALUE` for an index past `GL_ACTIVE_UNIFORM_BLOCKS` (every
/// index, without a successful link) or a negative `buf_size`.
///
/// # Safety
/// `name` is NULL or writable for `buf_size` bytes; `length` is NULL or
/// writable.
pub unsafe fn get_active_uniform_block_name(
    g: &mut impl Gpu,
    program: GLuint,
    index: GLuint,
    buf_size: GLsizei,
    length: *mut GLsizei,
    name: *mut GLchar,
) {
    es3_objects(g, |o| {
        let linked = o.program_blocks(program)?.map(|(l, _)| l);
        let block = linked.and_then(|l| l.blocks.get(index as usize)).ok_or(GL_INVALID_VALUE)?;
        check_buffer(buf_size, name)?;
        // SAFETY: as the contract says.
        unsafe { write_string(block.name.as_bytes(), buf_size, length, name) };
        Ok(())
    });
}

/// `glUniformBlockBinding` (OpenGL ES 3.0.6 §2.12.6): block `index` of the
/// program's executable reads binding point `binding` from the next draw
/// on (`Objects::uniform_block_binding`).
pub fn uniform_block_binding(g: &mut impl Gpu, program: GLuint, index: GLuint, binding: GLuint) {
    es3_objects(g, |o| o.uniform_block_binding(program, index, binding));
}
