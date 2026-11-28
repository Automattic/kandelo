//! Buffer objects (GLES 2.0.25 §2.9): the per-object model, and the GL
//! calls that create, delete, fill, update and query them.
//!
//! Ownership: each `Buffer` holds what Table 6.3 makes it hold, its store's
//! size and its usage, and a copy of the store's contents. The model is
//! authoritative: every error is decided here and every query is answered
//! from it with no kgpu call. The executor's buffer holds the contents the
//! GPU reads; the driver's copy is what draws read on the CPU (slice 4b
//! F6, F7): the indices whose range an indexed draw scans, and arrays
//! WebGL 2 cannot read in place (`GL_FIXED`, a stride past 255, an offset
//! or stride that is not a multiple of the type's size), which `draw`
//! repacks. Any buffer may be bound as indices or read so later, so every
//! buffer keeps its copy; reading the executor's back would make a draw
//! wait for the GPU.
//!
//! §2.9 defines each error but no order among them; the calls check enums
//! (target, usage, pname), then values (negative sizes and offsets, a
//! region past the store), then the binding (`GL_INVALID_OPERATION` with
//! 0 bound), except that a region can be checked only once a buffer is
//! bound. A store the executor cannot hold is `GL_OUT_OF_MEMORY` (§2.9):
//! one larger than `kgpu_stream::buf::MAX_SIZE`, one that would make the
//! context hold more than `buf::MAX_BUFFERS` executor buffers, or one
//! whose staging copy cannot be allocated.
//!
//! What reaches the executor is lowered here:
//!
//! - A buffer gets an executor name of the driver's choosing with its first
//!   store that has a size. Until then nothing is encoded: a zero-size
//!   store holds nothing the executor could read.
//! - Data is copied at the call into a staging copy in the driver's heap,
//!   so the caller may reuse its memory once the call returns. The copy is
//!   a READ entry of the submission's buffer table and is held with its
//!   stream until the submission retires (`CommandBuffer`). A store with
//!   no data is zero-filled by the executor; GLES 2.0 leaves its contents
//!   undefined.
//! - A NULL source for a sub-data region with a size is
//!   `GL_INVALID_VALUE`, a Kandelo choice like `glTexSubImage2D`'s: GLES
//!   leaves it undefined.
//!
//! GLES 2.0 lets one buffer serve as both a vertex and an index buffer;
//! WebGL 2 fixes a buffer's type at its first bind (WebGL 2.0 §5.1): an
//! `ELEMENT_ARRAY_BUFFER` bind makes it element data, and any other,
//! `COPY_READ_BUFFER` and `COPY_WRITE_BUFFER` included, other data, which
//! can never be bound as indices. The stream carries no target: the
//! executor gives each buffer a WebGL buffer of each type it is used as
//! (its twins, Ruling S15; `crates/gpu-executor`), so the driver encodes
//! one buffer whatever it is used for.

use super::state::ExecNames;
use super::*;
use alloc::vec::Vec;
use core::ffi::c_void;
use kgpu_stream::buf;

/// A buffer object's state (Table 6.3), and its executor buffer's name.
#[derive(Clone, Debug)]
pub struct Buffer {
    /// The store's size in bytes, at most `buf::MAX_SIZE`.
    pub size: u32,
    pub usage: GLenum,
    exec: Option<u32>,
    /// The store's contents: `size` bytes, zeros where no data was given
    /// (the executor zero-fills too).
    data: Vec<u8>,
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Buffer {
    /// A new buffer: a zero-size store, `GL_STATIC_DRAW` (Table 6.3).
    pub fn new() -> Self {
        Self { size: 0, usage: GL_STATIC_DRAW, exec: None, data: Vec::new() }
    }

    /// The store's contents, as the driver's copy holds them.
    pub fn contents(&self) -> &[u8] {
        &self.data
    }

    /// Its executor buffer's name, if it has one.
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    /// The executor buffer's name, encoding its `BufferCreate` into `out`
    /// if it has none yet. The caller has checked that `names` is not
    /// full.
    fn ensure_exec(&mut self, names: &mut ExecNames, out: &mut Vec<Command>) -> u32 {
        if let Some(exec) = self.exec {
            return exec;
        }
        let exec = names.take();
        self.exec = Some(exec);
        out.push(Command::BufferCreate { buffer: exec });
        exec
    }
}

/// Runs `f` on the calling thread's current context and records the
/// error it returns, if any.
fn buffer_call<G: Gpu>(g: &mut G, f: impl FnOnce(&mut Context, &mut G::Dev) -> Result<(), GLenum>) {
    with_context(g, |c, dev| {
        if let Err(error) = f(c, dev) {
            c.gl.set_error(error);
        }
    });
}

/// The buffer bound to `target`, after the enum check: `GL_INVALID_ENUM`
/// for a target other than the two §2.9 defines.
fn binding(c: &Context, target: GLenum) -> Result<GLuint, GLenum> {
    c.gl.buffer_binding(target).ok_or(GL_INVALID_ENUM)
}

/// `len` bytes of client memory at `data`, copied into a staging buffer,
/// or `None` if it cannot be allocated.
///
/// # Safety
/// `data` is readable for `len` bytes.
unsafe fn copy_client(data: *const c_void, len: usize) -> Option<Vec<u8>> {
    let mut bytes = format::staging(len)?;
    // SAFETY: the caller's `len` bytes, as the safety contract says.
    bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(data.cast::<u8>(), len) });
    Some(bytes)
}

/// `glBufferData` (§2.9): replaces the bound buffer's store with `size`
/// bytes of `data`, or uninitialized ones for NULL.
///
/// # Safety
/// `data` is NULL or readable for `size` bytes.
pub unsafe fn buffer_data(g: &mut impl Gpu, target: GLenum, size: GLsizeiptr, data: *const c_void, usage: GLenum) {
    const CALL: &str = "glBufferData";
    buffer_call(g, |c, dev| {
        let name = binding(c, target)?;
        if !buf::USAGES.contains(&usage) {
            return Err(GL_INVALID_ENUM);
        }
        if size < 0 {
            return Err(GL_INVALID_VALUE);
        }
        if name == 0 {
            return Err(GL_INVALID_OPERATION);
        }
        let size = u32::try_from(size).ok().filter(|&s| s <= buf::MAX_SIZE).ok_or(GL_OUT_OF_MEMORY)?;
        let (buffer, names) = c.gl.buffer_and_names(name);
        if buffer.exec.is_none() && size != 0 && names.full() {
            return Err(GL_OUT_OF_MEMORY);
        }
        // The driver's copy first, then the upload's staging copy of it.
        let copy = if data.is_null() {
            c.stage(dev, || {
                let mut zeros = format::staging(size as usize)?;
                zeros.resize(size as usize, 0);
                Some(zeros)
            })?
        } else {
            // SAFETY: the caller's `size` bytes, as the safety contract says.
            c.stage(dev, || unsafe { copy_client(data, size as usize) })?
        };
        let staging = if data.is_null() || size == 0 {
            None
        } else {
            // SAFETY: `copy` holds `size` bytes.
            Some(c.stage(dev, || unsafe { copy_client(copy.as_ptr().cast(), size as usize) })?)
        };
        let (buffer, names) = c.gl.buffer_and_names(name);
        buffer.size = size;
        buffer.usage = usage;
        buffer.data = copy;
        // Nothing to give the executor: it holds no buffer for this one,
        // and an empty store holds nothing it could read.
        if buffer.exec.is_none() && size == 0 {
            return Ok(());
        }
        let mut commands = Vec::new();
        let exec = buffer.ensure_exec(names, &mut commands);
        for command in commands {
            c.push(dev, CALL, command);
        }
        let store = |src| Command::BufferData { buffer: exec, size, usage, src };
        match staging {
            None => c.push(dev, CALL, store(buf::NO_SOURCE)),
            Some(bytes) => c.push_upload(dev, CALL, store, bytes),
        }
        Ok(())
    });
}

/// `glBufferSubData` (§2.9): replaces `size` bytes at `offset` of the
/// bound buffer's store.
///
/// # Safety
/// `data` is NULL or readable for `size` bytes.
pub unsafe fn buffer_sub_data(g: &mut impl Gpu, target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *const c_void) {
    const CALL: &str = "glBufferSubData";
    buffer_call(g, |c, dev| {
        let name = binding(c, target)?;
        if offset < 0 || size < 0 {
            return Err(GL_INVALID_VALUE);
        }
        if name == 0 {
            return Err(GL_INVALID_OPERATION);
        }
        let store = c.gl.buffer(name).size;
        if offset as u64 + size as u64 > u64::from(store) {
            return Err(GL_INVALID_VALUE);
        }
        if size == 0 {
            return Ok(());
        }
        if data.is_null() {
            return Err(GL_INVALID_VALUE);
        }
        // Both fit the store, which fits a u32.
        let (offset, size) = (offset as u32, size as u32);
        // SAFETY: the caller's `size` bytes, as the safety contract says.
        let bytes = c.stage(dev, || unsafe { copy_client(data, size as usize) })?;
        let (buffer, _) = c.gl.buffer_and_names(name);
        buffer.data[offset as usize..(offset + size) as usize].copy_from_slice(&bytes);
        let exec = buffer.exec.expect("a store with a size has an executor buffer");
        c.push_upload(dev, CALL, |src| Command::BufferSubData { buffer: exec, offset, size, src }, bytes);
        Ok(())
    });
}

/// `glGetBufferParameteriv` (§6.1.3): the bound buffer's size or usage,
/// or `None` after recording the error.
pub fn get_buffer_parameter(g: &mut impl Gpu, target: GLenum, pname: GLenum) -> Option<GLint> {
    with_context(g, |c, _| {
        let value = (|| {
            let name = binding(c, target)?;
            if pname != GL_BUFFER_SIZE && pname != GL_BUFFER_USAGE {
                return Err(GL_INVALID_ENUM);
            }
            if name == 0 {
                return Err(GL_INVALID_OPERATION);
            }
            let buffer = c.gl.buffer(name);
            Ok(if pname == GL_BUFFER_SIZE { buffer.size as GLint } else { buffer.usage as GLint })
        })();
        value.map_err(|error| c.gl.set_error(error)).ok()
    })
    .flatten()
}

/// `glGenBuffers` (§2.9): `n` names in use by no buffer and returned by no
/// earlier call.
///
/// # Safety
/// `buffers` is NULL or writable for `n` names.
pub unsafe fn gen_buffers(g: &mut impl Gpu, n: GLsizei, buffers: *mut GLuint) {
    buffer_call(g, |c, _| {
        // GLES leaves a NULL array undefined; the driver never writes
        // through one (a Kandelo choice, as glReadPixels').
        if n < 0 || (buffers.is_null() && n > 0) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            let name = c.gl.reserve_buffer_name();
            // SAFETY: the caller's array holds n names.
            unsafe { buffers.add(i).write(name) };
        }
        Ok(())
    });
}

/// `glDeleteBuffers` (§2.9): unused names and 0 are ignored; a deleted
/// buffer is unbound from every binding in this context.
///
/// # Safety
/// `buffers` is NULL or readable for `n` names.
pub unsafe fn delete_buffers(g: &mut impl Gpu, n: GLsizei, buffers: *const GLuint) {
    const CALL: &str = "glDeleteBuffers";
    buffer_call(g, |c, dev| {
        if n < 0 || (buffers.is_null() && n > 0) {
            return Err(GL_INVALID_VALUE);
        }
        for i in 0..n as usize {
            // SAFETY: the caller's array holds n names.
            let name = unsafe { buffers.add(i).read_unaligned() };
            if let Some(exec) = c.gl.delete_buffer(name) {
                c.push(dev, CALL, Command::BufferDestroy { buffer: exec });
            }
        }
        Ok(())
    });
}

/// `glIsBuffer` (§6.1.4): a name bound at least once and not deleted.
pub fn is_buffer(g: &mut impl Gpu, buffer: GLuint) -> GLboolean {
    with_context(g, |c, _| c.gl.buffer_exists(buffer)).map_or(GL_FALSE, |e| if e { GL_TRUE } else { GL_FALSE })
}
