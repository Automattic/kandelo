//! Buffer objects (GLES 2.0.25 §2.9): the per-object model, and the GL
//! calls that create, delete, fill, update and query them.
//!
//! Ownership: each `Buffer` holds what Table 6.3 makes it hold, its store's
//! size and its usage, and, for some buffers, a copy of the store's
//! contents (its shadow). The model is authoritative: every error is
//! decided here and every query is answered from it with no kgpu call.
//! The executor's buffer holds the contents the GPU reads; a shadow is
//! what draws read on the CPU (slice 4b F6, F7, Ruling F8b): the indices
//! whose range an indexed draw scans, and arrays WebGL 2 cannot read in
//! place (`GL_FIXED`, a stride past 255, an offset or stride that is not
//! a multiple of the type's size), which `draw` repacks.
//!
//! A shadow is kept only where the driver will read it (Ruling F8b): for a
//! store specified while bound to `GL_ELEMENT_ARRAY_BUFFER`, since index
//! buffers are scanned at every indexed draw, and from then on for a
//! buffer that has one. Any other buffer a draw must read on the CPU is
//! read back once from the executor (`read_back`: a `BufferRead` and a
//! wait, outside the driver lock, since only the GPU holds the data) and
//! keeps its shadow from then on. Copying every store would double the
//! memory of every vertex buffer to save one stall on a rare path.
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
//!   so the caller may reuse its memory once the call returns. The copy
//!   goes in the submission's staging arena, a READ entry of its buffer
//!   table, and is held with its stream until the submission retires
//!   (`CommandBuffer`). A store with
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
//! can never be bound as indices. The executor gives each buffer a WebGL
//! buffer of each type it is used as (its twins, Ruling S15;
//! `crates/gpu-executor`), so the driver encodes one buffer whatever it is
//! used for. `BufferData` carries the call's target as a hint, so an index
//! buffer's first twin is the element one and needs no seed.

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
    /// The store's contents, where the driver keeps them (module docs):
    /// `size` bytes, zeros where no data was given (the executor
    /// zero-fills too).
    shadow: Option<Vec<u8>>,
    /// The store's indices widened past the restart value, for indexed
    /// draws that reach it (`draw::stage_indices`), once made.
    widened: Option<Widened>,
}

/// An element buffer's widened copy: an executor buffer of its own holding
/// the whole store's indices of one type at the next type's size, because
/// WebGL 2 always restarts a primitive at the type's largest value (WebGL
/// 2.0 §5.18) and GLES 2.0 draws it as a vertex. It is made at the first
/// draw that needs it and uploaded again only after the store changes, so
/// a static buffer is not restaged per draw. `glBufferSubData` widens only
/// the indices it changes into a fresh copy (`buffer_sub_data`), so
/// streamed index updates cost their own size, not the store's;
/// `glBufferData` destroys the copy, so a re-specified store holds no
/// executor memory for indices it may never widen again. Draws that
/// alternate the index type on one store re-widen the whole store at each
/// change of type; no known program does that with restart-valued
/// indices.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Widened {
    pub exec: u32,
    /// The index size it was widened from: 1 or 2.
    pub from: usize,
    /// False once the store changed after the upload.
    pub fresh: bool,
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Buffer {
    /// A new buffer: a zero-size store, `GL_STATIC_DRAW` (Table 6.3).
    pub fn new() -> Self {
        Self { size: 0, usage: GL_STATIC_DRAW, exec: None, shadow: None, widened: None }
    }

    /// The store's contents, if the driver holds them: its shadow, or
    /// nothing for an empty store. `None` means only the executor holds
    /// them (`read_back`).
    pub fn contents(&self) -> Option<&[u8]> {
        if self.size == 0 { Some(&[]) } else { self.shadow.as_deref() }
    }

    /// Its executor buffer's name, if it has one.
    pub fn exec(&self) -> Option<u32> {
        self.exec
    }

    /// Its widened copy, if one was made (`Widened`).
    pub(crate) fn widened(&self) -> Option<Widened> {
        self.widened
    }

    pub(crate) fn set_widened(&mut self, widened: Widened) {
        self.widened = Some(widened);
    }

    /// The widened copy, removed: its executor buffer is the caller's to
    /// destroy.
    fn take_widened(&mut self) -> Option<Widened> {
        self.widened.take()
    }

    /// The store changed: a widened copy no longer holds its indices.
    fn invalidate_widened(&mut self) {
        if let Some(w) = &mut self.widened {
            w.fresh = false;
        }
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
        // The upload's staging copy, from client memory, then the shadow,
        // if the buffer keeps one (module docs).
        let staging = if data.is_null() || size == 0 {
            None
        } else {
            // SAFETY: the caller's `size` bytes, as the safety contract says.
            Some(c.stage(dev, || unsafe { copy_client(data, size as usize) })?)
        };
        let element = target == GL_ELEMENT_ARRAY_BUFFER;
        let shadow = if !element && c.gl.buffer(name).shadow.is_none() {
            None
        } else if let Some(bytes) = &staging {
            // SAFETY: `bytes` holds `size` bytes.
            Some(c.stage(dev, || unsafe { copy_client(bytes.as_ptr().cast(), size as usize) })?)
        } else {
            Some(c.stage(dev, || {
                let mut zeros = format::staging(size as usize)?;
                zeros.resize(size as usize, 0);
                Some(zeros)
            })?)
        };
        let (buffer, names) = c.gl.buffer_and_names(name);
        buffer.size = size;
        buffer.usage = usage;
        buffer.shadow = shadow;
        // A re-specified store drops its widened copy (`Widened`).
        if let Some(w) = buffer.take_widened() {
            names.release();
            c.push(dev, CALL, Command::BufferDestroy { buffer: w.exec });
        }
        let (buffer, names) = c.gl.buffer_and_names(name);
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
        let hint = if element { buf::ELEMENT_ARRAY_BUFFER } else { buf::ARRAY_BUFFER };
        let store = |src, src_offset| Command::BufferData { buffer: exec, size, usage, src, target: hint, src_offset };
        match staging {
            None => c.push(dev, CALL, store(buf::NO_SOURCE, 0)),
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
        if let Some(shadow) = &mut buffer.shadow {
            shadow[offset as usize..(offset + size) as usize].copy_from_slice(&bytes);
        }
        // A fresh widened copy (`Widened`) takes the changed indices,
        // widened, so it stays fresh: the whole indices the change
        // touches, within the whole indices the copy holds.
        let patch = match (buffer.widened.filter(|w| w.fresh), buffer.shadow.is_some()) {
            (Some(w), true) => {
                let from = w.from as u32;
                let start = offset / from * from;
                let end = (offset + size).div_ceil(from).saturating_mul(from).min(store / from * from);
                (start < end).then_some((w.exec, w.from, start, end))
            }
            _ => {
                buffer.invalidate_widened();
                None
            }
        };
        let exec = buffer.exec.expect("a store with a size has an executor buffer");
        c.push_upload(dev, CALL, |src, src_offset| Command::BufferSubData { buffer: exec, offset, size, src, src_offset }, bytes);
        if let Some((wide, from, start, end)) = patch {
            let Ok(mut out) = c.stage(dev, || format::staging(2 * (end - start) as usize)) else {
                c.gl.buffer_and_names(name).0.invalidate_widened();
                return Ok(());
            };
            let shadow = c.gl.buffer(name).contents().expect("checked above");
            super::draw::widen_into(&shadow[start as usize..end as usize], from, &mut out);
            let (offset, size) = (2 * start, 2 * (end - start));
            c.push_upload(dev, CALL, |src, src_offset| Command::BufferSubData { buffer: wide, offset, size, src, src_offset }, out);
        }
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
            for exec in c.gl.delete_buffer(name) {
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

/// One `read_back` in flight: the shadows the GPU writes, by buffer name.
struct PendingShadows {
    kgpu: u32,
    seqno: u64,
    shadows: Vec<(GLuint, Vec<u8>)>,
}

/// Makes each buffer `which` names hold a shadow (module docs, Ruling
/// F8b): those with a store and none are read back from the executor in
/// one submission, which this waits for without the driver lock, as
/// `glReadPixels` does. The context's error is `GL_OUT_OF_MEMORY` if a
/// shadow cannot be allocated. Whether every named buffer now holds its
/// contents: false after an error, or if the context is lost or has none
/// current, and the caller then draws nothing.
pub(crate) fn read_back<G: Gpu>(g: &mut G, call: &'static str, which: impl FnOnce(&State) -> Vec<GLuint>) -> bool {
    let pending = with_context(g, |c, dev| -> Result<Option<PendingShadows>, ()> {
        let mut names = which(&c.gl);
        names.sort_unstable();
        names.dedup();
        names.retain(|&n| c.gl.buffer(n).contents().is_none());
        if names.is_empty() {
            return Ok(None);
        }
        let mut shadows = Vec::new();
        for name in names {
            let size = c.gl.buffer(name).size as usize;
            let zeroed = c.stage(dev, || {
                let mut bytes = format::staging(size)?;
                bytes.resize(size, 0);
                Some(bytes)
            });
            match zeroed {
                Ok(bytes) => shadows.push((name, bytes)),
                Err(error) => {
                    c.gl.set_error(error);
                    return Err(());
                }
            }
        }
        c.call = call;
        for (name, bytes) in &mut shadows {
            let buffer = c.gl.buffer(*name);
            let exec = buffer.exec.expect("a store with a size has an executor buffer");
            let size = buffer.size;
            let target = crate::kgpu::Buffer::memory(bytes.as_mut_ptr() as usize as u64, size, KGPU_ACCESS_WRITE);
            let read = |dst| Command::BufferRead { buffer: exec, offset: 0, size, dst };
            if let Err(errno) = c.cmds.record_readback(dev, read, target) {
                c.fail(dev, call, "submit", errno);
                return Err(());
            }
        }
        let seqno = c.flush(dev, call)?.expect("the reads were queued");
        Ok(Some(PendingShadows { kgpu: c.kgpu_context(), seqno, shadows }))
    });
    let pending = match pending {
        Some(Ok(Some(pending))) => pending,
        Some(Ok(None)) => return true,
        _ => return false,
    };
    let result = g.wait(pending.kgpu, pending.seqno);
    if !apply_wait(g, call, pending.seqno, result) {
        // As for glReadPixels: after -EIO the GPU writes none of them;
        // after anything else it still may, so they are never freed.
        if result != Err(-EIO) {
            core::mem::forget(pending.shadows);
        }
        return false;
    }
    with_context(g, |c, _| {
        for (name, bytes) in pending.shadows {
            // The objects belong to this thread's current context, so the
            // buffer is as the read found it.
            let (buffer, _) = c.gl.buffer_and_names(name);
            buffer.shadow = Some(bytes);
        }
    })
    .is_some()
}
