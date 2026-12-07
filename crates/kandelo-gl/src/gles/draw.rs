//! What a draw sends before its draw record (slice 4b): the vertex arrays
//! WebGL 2 cannot read in place, copied into staging buffers, and the
//! executor's vertex array state brought to the GL state, only where it
//! differs.
//!
//! Ownership: the GL vertex array state is `State`'s (tables 6.2 and
//! 6.16), one entry per generic attribute location, so two attributes a
//! program aliases to one location share it (§2.10.4, slice 4b F3). This
//! module owns the lowering of that state to the executor and what the
//! executor's state holds (`VertexSent`), and the draw calls themselves
//! (`draw_arrays`, `draw_elements`, at the end of this file), which call
//! `prepare_arrays` (which reads back the buffers staging needs, then
//! calls `stage_vertex_range` and `sync_vertex_arrays`) and encode the
//! draw.
//!
//! An enabled array the current program reads is read by the executor in
//! place when WebGL 2 can: a buffer array of a WebGL type
//! (`kgpu_stream::vtx::TYPES`) with a stride of at most 255 and an offset
//! and stride that are multiples of the type's size. Every other such
//! array is staged: client memory (WebGL 1.0 "No Client Side Arrays"),
//! `GL_FIXED` (converted to `GL_FLOAT`, F6), and a buffer array WebGL 2
//! refuses, read from the driver's copy of the buffer (`Buffer::contents`),
//! which a buffer without one first reads back from the executor once
//! (`buffer::read_back`, Ruling F8b).
//! Staging copies the draw's vertex range, `first..first + count`, tightly
//! packed, at the call (F7): the application may change its memory as soon
//! as the call returns. The copy is the upload of a `BufferSubData` into
//! the location's own staging buffer, an executor buffer the driver owns,
//! at the byte where a draw from `first` reads vertex `first`, so arrays
//! read in place and staged ones share the draw's vertex numbering: the
//! store spans vertices `[0, first + count)`, since WebGL 2 has no base
//! vertex to renumber a range from 0 (slice 4b Task 5 obligation 4), so a
//! draw from a large `first` takes that much zero-filled store. The
//! staging buffer's store grows (`BufferData` without data) when a draw
//! needs more; the upload is held until its submission retires
//! (`CommandBuffer`).
//!
//! An array nothing reads is not staged and is disabled for the executor:
//! WebGL refuses a draw with an enabled array that has no buffer. A
//! disabled array's current value is sent when it differs from the
//! executor's (initially 0, 0, 0, 1, as GL's).

use super::state::{Attrib, MAX_VERTEX_ATTRIBS};
use super::*;
use crate::kgpu::Device;
use alloc::vec::Vec;
use kgpu_stream::{AttribPointer, buf, draw, vtx};

/// One staged array: its location, the tight copy of the draw's vertex
/// range, and how the executor reads it from its staging buffer.
#[derive(Debug)]
pub struct StagedArray {
    pub location: usize,
    pub bytes: Vec<u8>,
    pub size: i32,
    /// `GL_FLOAT` for a `GL_FIXED` array, else the array's type.
    pub type_: GLenum,
    pub normalized: bool,
    /// The tight stride: `size` times the type's size.
    pub stride: u32,
    /// Where vertex `first` goes in the staging buffer: `first * stride`.
    pub offset: u32,
}

/// What `stage_vertex_range` copied for one draw.
#[derive(Debug, Default)]
pub struct StagedArrays {
    pub arrays: Vec<StagedArray>,
}

/// What the executor's vertex array state holds for one location, as
/// encoded: its array (`None` until one is sent), whether it is enabled,
/// and its current value, bitwise.
#[derive(Clone, Copy, Debug)]
struct SentAttrib {
    pointer: Option<AttribPointer>,
    enabled: bool,
    current: [u32; 4],
}

/// The executor's vertex array state, each location's staging buffer
/// (executor name, store size) once it has one, and the staging buffer
/// for indices WebGL cannot read in place.
#[derive(Debug)]
pub struct VertexSent {
    attribs: [SentAttrib; MAX_VERTEX_ATTRIBS],
    staging: [Option<(u32, u32)>; MAX_VERTEX_ATTRIBS],
    index_staging: Option<(u32, u32)>,
    /// The out-of-range draw diagnostic was written (once per context).
    range_reported: bool,
}

const INITIAL_CURRENT: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

impl Default for VertexSent {
    fn default() -> Self {
        Self::new()
    }
}

impl VertexSent {
    /// A new executor context's: no arrays, all disabled, GL's initial
    /// current values.
    pub const fn new() -> Self {
        let attrib = SentAttrib { pointer: None, enabled: false, current: bits(INITIAL_CURRENT) };
        Self { attribs: [attrib; MAX_VERTEX_ATTRIBS], staging: [None; MAX_VERTEX_ATTRIBS], index_staging: None, range_reported: false }
    }

    /// A draw read the arrays enabled for the executor: their locations'
    /// current values are no longer known to hold what was sent, so a
    /// later draw with one disabled sends it again. ES 2.0 is silent;
    /// treating them as unknown is right whether or not the platform keeps
    /// them (slice 4b Task 5 obligation 5).
    fn forget_enabled_currents(&mut self) {
        for a in self.attribs.iter_mut().filter(|a| a.enabled) {
            a.current = UNKNOWN_CURRENT;
        }
    }
}

/// A current value no `AttribCurrent` sends: NaN bits a GL value never
/// compares equal to, since the comparison is bitwise against what the
/// application set, and an application NaN has the quiet bit.
const UNKNOWN_CURRENT: [u32; 4] = [0x7f80_0001; 4];

const fn bits(v: [f32; 4]) -> [u32; 4] {
    [v[0].to_bits(), v[1].to_bits(), v[2].to_bits(), v[3].to_bits()]
}

/// The locations the current executable's attributes read, as a mask: a
/// matrix reads one per column.
fn consumed(gl: &State) -> u32 {
    let Some(program) = gl.executable() else { return 0 };
    let mut mask = 0;
    for a in &program.attributes {
        let columns = match a.ty {
            GL_FLOAT_MAT2 => 2,
            GL_FLOAT_MAT3 => 3,
            GL_FLOAT_MAT4 => 4,
            _ => 1,
        };
        for l in a.location..a.location + columns {
            if (0..MAX_VERTEX_ATTRIBS as i32).contains(&l) {
                mask |= 1 << l;
            }
        }
    }
    mask
}

/// How the executor can read an array.
enum Source {
    /// In place, from its buffer.
    Direct(AttribPointer),
    /// Through a staging copy.
    Staged,
    /// Not at all: its buffer has no store yet. A draw that reads it reads
    /// past its store (the draw's range check, Task 5).
    None,
}

/// The bytes of one component of a GLES 2.0 attribute type.
fn component_size(type_: GLenum) -> usize {
    match type_ {
        GL_BYTE | GL_UNSIGNED_BYTE => 1,
        GL_SHORT | GL_UNSIGNED_SHORT => 2,
        _ => 4,
    }
}

/// The stride an array's vertices are apart: its own, or tight for 0.
fn stride_of(a: &Attrib) -> usize {
    if a.stride == 0 { a.size as usize * component_size(a.type_) } else { a.stride as usize }
}

fn source(gl: &State, index: usize, a: &Attrib) -> Source {
    if a.buffer == 0 {
        return Source::Staged;
    }
    let Some(exec) = gl.buffer(a.buffer).exec() else { return Source::None };
    let (Some(unit), Ok(offset)) = (vtx::type_size(a.type_), u32::try_from(a.pointer)) else {
        return Source::Staged;
    };
    let stride = stride_of(a);
    if stride > vtx::MAX_STRIDE as usize || stride % unit as usize != 0 || offset % unit != 0 {
        return Source::Staged;
    }
    Source::Direct(AttribPointer {
        index: index as u32,
        buffer: exec,
        size: a.size,
        type_: a.type_,
        normalized: a.normalized,
        stride: stride as i32,
        offset,
    })
}

/// Copies one vertex's `size` components of `type_` from `src` into
/// `out`, converting `GL_FIXED` 16.16 values to `GL_FLOAT` (§2.1.2).
fn copy_vertex(type_: GLenum, src: &[u8], out: &mut Vec<u8>) {
    if type_ != GL_FIXED {
        out.extend_from_slice(src);
        return;
    }
    for c in src.chunks_exact(4) {
        let fixed = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        out.extend_from_slice(&(fixed as f32 / 65536.0).to_le_bytes());
    }
}

/// The buffers whose stores `stage_vertex_range` reads on the CPU for the
/// current program and arrays, each once: those of the enabled, consumed
/// arrays it stages.
pub(crate) fn staged_buffers(gl: &State) -> Vec<GLuint> {
    let mask = consumed(gl);
    let mut names = Vec::new();
    for index in (0..MAX_VERTEX_ATTRIBS).filter(|&i| mask & (1 << i) != 0) {
        let a = gl.attrib(index);
        if a.enabled && a.buffer != 0 && matches!(source(gl, index, &a), Source::Staged) && !names.contains(&a.buffer) {
            names.push(a.buffer);
        }
    }
    names
}

/// What a draw of `count` vertices from `first` does before its draw
/// record: reads back the buffers staging needs and has no copy of
/// (`buffer::read_back`, waiting without the driver lock), then stages
/// the arrays and brings the executor's vertex array state to the GL
/// state. `None` if the context is lost, has none current, or the read
/// back failed (its error, if any, is recorded); else the staging result.
pub(crate) fn prepare_arrays<G: Gpu>(g: &mut G, call: &'static str, first: u32, count: u32) -> Option<Result<(), GLenum>> {
    if !buffer::read_back(g, call, staged_buffers) {
        return None;
    }
    with_context(g, |c, dev| {
        let staged = c.stage_vertex_range(dev, first, count)?;
        c.sync_vertex_arrays(dev, call, staged)
    })
}

impl Context {
    /// Stages the arrays of a draw of `count` vertices from `first` that
    /// the executor cannot read in place (module docs). `GL_OUT_OF_MEMORY`
    /// if a staging store would pass `buf::MAX_SIZE` or a copy cannot be
    /// allocated; `GL_INVALID_OPERATION` for a buffer array whose range
    /// passes its store, which the draw's range check rules out first (it
    /// is never read). Nothing is encoded. A buffer it reads holds its
    /// contents: `prepare_arrays` read it back first.
    pub(crate) fn stage_vertex_range(
        &mut self,
        dev: &mut impl Device,
        first: u32,
        count: u32,
    ) -> Result<StagedArrays, GLenum> {
        let mut staged = StagedArrays::default();
        if count == 0 {
            return Ok(staged);
        }
        let mask = consumed(&self.gl);
        let staged_here = |gl: &State, index: usize| {
            let a = gl.attrib(index);
            a.enabled && matches!(source(gl, index, &a), Source::Staged)
        };
        // Each staged location without a staging buffer needs an executor
        // name; with too few left the draw is GL_OUT_OF_MEMORY before any
        // copy is made.
        let to_stage: Vec<usize> =
            (0..MAX_VERTEX_ATTRIBS).filter(|&i| mask & (1 << i) != 0 && staged_here(&self.gl, i)).collect();
        let sent = self.gl.vertex_sent_mut();
        let new_staging = to_stage.iter().filter(|&&i| sent.staging[i].is_none()).count();
        if !self.gl.exec_buffers_mut().has_room(new_staging) {
            return Err(GL_OUT_OF_MEMORY);
        }
        for index in (0..MAX_VERTEX_ATTRIBS).filter(|&i| mask & (1 << i) != 0) {
            let a = self.gl.attrib(index);
            if !staged_here(&self.gl, index) {
                continue;
            }
            let element = a.size as usize * component_size(a.type_);
            let type_ = if a.type_ == GL_FIXED { GL_FLOAT } else { a.type_ };
            // Tight, and a multiple of the type's size, as WebGL requires.
            let stride = a.size as u64 * component_size(type_) as u64;
            let (first, count) = (u64::from(first), u64::from(count));
            if (first + count) * stride > u64::from(buf::MAX_SIZE) {
                return Err(GL_OUT_OF_MEMORY);
            }
            // The source bytes: vertex `v` at `pointer + v * stride_of`.
            let step = stride_of(&a) as u64;
            let start = a.pointer as u64 + first * step;
            let end = start + (count - 1) * step + element as u64;
            if a.buffer != 0 && end > u64::from(self.gl.buffer(a.buffer).size) {
                return Err(GL_INVALID_OPERATION);
            }
            if end > usize::MAX as u64 {
                return Err(GL_OUT_OF_MEMORY);
            }
            let len = (count * stride) as usize;
            let mut bytes = self.stage(dev, || format::staging(len))?;
            for v in 0..count {
                let at = (start + v * step) as usize;
                if a.buffer != 0 {
                    let contents = self.gl.buffer(a.buffer).contents().expect("prepare_arrays read the store back");
                    copy_vertex(a.type_, &contents[at..at + element], &mut bytes);
                } else {
                    // SAFETY: the application's array, as GLES makes it
                    // promise: each vertex the draw reads is readable at
                    // its pointer (§2.8).
                    let src = unsafe { core::slice::from_raw_parts(at as *const u8, element) };
                    copy_vertex(a.type_, src, &mut bytes);
                }
            }
            staged.arrays.push(StagedArray {
                location: index,
                bytes,
                size: a.size,
                type_,
                normalized: a.normalized,
                stride: stride as u32,
                offset: (first * stride) as u32,
            });
        }
        Ok(staged)
    }

    /// Encodes what brings the executor's vertex array state to the GL
    /// state for a draw that `staged` was staged for: the staged uploads,
    /// then, location by location, each array, enable and current value
    /// that differs from what the executor holds (module docs).
    /// `GL_OUT_OF_MEMORY` if a staging buffer would pass the executor's
    /// buffer limit; what was encoded before stays encoded and recorded.
    pub(crate) fn sync_vertex_arrays(
        &mut self,
        dev: &mut impl Device,
        call: &'static str,
        staged: StagedArrays,
    ) -> Result<(), GLenum> {
        let mut by_location: [Option<StagedArray>; MAX_VERTEX_ATTRIBS] = Default::default();
        for array in staged.arrays {
            let location = array.location;
            by_location[location] = Some(array);
        }
        for index in 0..MAX_VERTEX_ATTRIBS {
            let a = self.gl.attrib(index);
            let pointer = match by_location[index].take() {
                Some(s) => Some(self.upload_staged(dev, call, s)?),
                None if a.enabled => match source(&self.gl, index, &a) {
                    Source::Direct(pointer) => Some(pointer),
                    Source::Staged | Source::None => None,
                },
                None => None,
            };
            let sent = self.gl.vertex_sent_mut().attribs[index];
            let enabled = pointer.is_some();
            if let Some(p) = pointer.filter(|&p| sent.pointer != Some(p)) {
                self.push(dev, call, Command::AttribPointer(p));
                self.gl.vertex_sent_mut().attribs[index].pointer = Some(p);
            }
            if enabled != sent.enabled {
                self.push(dev, call, Command::AttribEnable { index: index as u32, enabled });
                self.gl.vertex_sent_mut().attribs[index].enabled = enabled;
            }
            if !enabled && bits(a.current) != sent.current {
                self.push(dev, call, Command::AttribCurrent { index: index as u32, value: a.current });
                self.gl.vertex_sent_mut().attribs[index].current = bits(a.current);
            }
        }
        Ok(())
    }

    /// Uploads one staged array into its location's staging buffer,
    /// creating or growing it first, and returns the array that reads it.
    fn upload_staged(&mut self, dev: &mut impl Device, call: &'static str, s: StagedArray) -> Result<AttribPointer, GLenum> {
        let len = s.bytes.len() as u32;
        // `stage_vertex_range` bounded the end by `buf::MAX_SIZE`.
        let need = s.offset + len;
        let (exec, size) = match self.gl.vertex_sent_mut().staging[s.location] {
            Some(held) => held,
            None => {
                let names = self.gl.exec_buffers_mut();
                if names.full() {
                    return Err(GL_OUT_OF_MEMORY);
                }
                let exec = names.take();
                self.push(dev, call, Command::BufferCreate { buffer: exec });
                (exec, 0)
            }
        };
        if size < need {
            let store = Command::BufferData { buffer: exec, size: need, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER, src_offset: 0 };
            self.push(dev, call, store);
        }
        self.gl.vertex_sent_mut().staging[s.location] = Some((exec, size.max(need)));
        let offset = s.offset;
        self.push_upload(dev, call, |src, src_offset| Command::BufferSubData { buffer: exec, offset, size: len, src, src_offset }, s.bytes);
        Ok(AttribPointer {
            index: s.location as u32,
            buffer: exec,
            size: s.size,
            type_: s.type_,
            normalized: s.normalized,
            stride: s.stride as i32,
            offset: 0,
        })
    }
}

/// The smallest and largest of the first `count` indices of `type_`
/// (`GL_UNSIGNED_BYTE` or `GL_UNSIGNED_SHORT`, little-endian) in `data`:
/// the vertex range an indexed draw reads (F7). The caller reads a buffer
/// without a driver copy back first (`buffer::read_back`, Ruling F8b).
/// `None` if `count` is 0,
/// `data` holds fewer than `count` indices, or the type is another.
pub fn index_range(type_: GLenum, data: &[u8], count: usize) -> Option<(u32, u32)> {
    let width = match type_ {
        GL_UNSIGNED_BYTE => 1,
        GL_UNSIGNED_SHORT => 2,
        _ => return None,
    };
    let bytes = data.get(..count.checked_mul(width)?)?;
    let index = |c: &[u8]| if width == 1 { u32::from(c[0]) } else { u32::from(u16::from_le_bytes([c[0], c[1]])) };
    let mut chunks = bytes.chunks_exact(width).map(index);
    let first = chunks.next()?;
    Some(chunks.fold((first, first), |(lo, hi), i| (lo.min(i), hi.max(i))))
}

/// The largest of the first `count` indices (`index_range`).
pub fn max_index(type_: GLenum, data: &[u8], count: usize) -> Option<u32> {
    index_range(type_, data, count).map(|(_, hi)| hi)
}

// --- Draws (§2.8, §2.10.5, §4.4.5): `glDrawArrays` and `glDrawElements`. --

/// What the checks of a draw leave to do: the vertices it reads, and for
/// an indexed draw its indices.
struct DrawPlan {
    mode: u32,
    /// Indices: (type, count, source).
    indexed: Option<(GLenum, u32, Indices)>,
    /// `glDrawArrays`' first vertex and count.
    first: u32,
    count: u32,
}

/// Where an indexed draw's indices are.
enum Indices {
    /// At `offset` of element buffer `buffer` (a GL name).
    Buffer { buffer: GLuint, offset: usize },
    /// Copied from client memory at the call (F7).
    Client(Vec<u8>),
    /// At `offset` of an element buffer's widened copy, executor buffer
    /// `exec` (`buffer::Widened`); only `stage_indices` makes it.
    Widened { exec: u32, offset: usize },
}

/// The checks every draw makes first, in this order (GLES 2.0.25 §2.8,
/// §2.10.3, §2.10.5, §4.4.5, plan constraints): an unknown mode is
/// `GL_INVALID_ENUM`, a negative count `GL_INVALID_VALUE`, an incomplete
/// framebuffer `GL_INVALID_FRAMEBUFFER_OPERATION`. With no program in use
/// the draw does nothing and is no error (§2.10.3: "the results ... are
/// undefined. However, this is not an error"). Samplers of different
/// types on one unit are `GL_INVALID_OPERATION` (§2.10.5). `Ok(false)`:
/// nothing to draw, with no error.
fn check_draw(c: &mut Context, mode: GLenum, count: GLsizei) -> Result<bool, ()> {
    let fail = |c: &mut Context, error| {
        c.gl.set_error(error);
        Err(())
    };
    if !draw::MODES.contains(&mode) {
        return fail(c, GL_INVALID_ENUM);
    }
    if count < 0 {
        return fail(c, GL_INVALID_VALUE);
    }
    if !c.gl.framebuffer_complete() {
        return fail(c, GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    if c.gl.executable().is_none() {
        return Ok(false);
    }
    if c.gl.programs().sampler_conflict().is_some() {
        return fail(c, GL_INVALID_OPERATION);
    }
    // A zero-count draw draws nothing, so nothing is sent.
    Ok(count != 0)
}

/// Review focus 1: whether each enabled array the program reads from a
/// buffer holds vertices `0..=last` it will read, and if not, the
/// diagnostic (once per context) and `false`: GLES 2.0 leaves a read past
/// a buffer undefined and WebGL 2 refuses it, so the draw is skipped with
/// no GL error. Client arrays are the application's promise (§2.8).
fn arrays_cover(c: &mut Context, call: &str, last: u32) -> bool {
    let mask = consumed(&c.gl);
    for index in (0..MAX_VERTEX_ATTRIBS).filter(|&i| mask & (1 << i) != 0) {
        let a = c.gl.attrib(index);
        if !a.enabled || a.buffer == 0 {
            continue;
        }
        let end = a.pointer as u64 + u64::from(last) * stride_of(&a) as u64 + (a.size as usize * component_size(a.type_)) as u64;
        if end > u64::from(c.gl.buffer(a.buffer).size) {
            if !c.gl.vertex_sent_mut().range_reported {
                c.gl.vertex_sent_mut().range_reported = true;
                crate::diag(format_args!(
                    "{call}: attribute {index} reads past the end of buffer {} (vertex {last}); the draw is \
                     skipped (GLES 2.0 leaves it undefined, WebGL 2 refuses it)",
                    a.buffer
                ));
            }
            return false;
        }
    }
    true
}

/// `glDrawArrays` (§2.8).
pub fn draw_arrays(g: &mut impl Gpu, mode: GLenum, first: GLint, count: GLsizei) {
    let call = "glDrawArrays";
    let plan = with_context(g, |c, _| {
        if first < 0 && draw::MODES.contains(&mode) && count >= 0 {
            c.gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        match check_draw(c, mode, count) {
            Ok(true) => {}
            _ => return None,
        }
        // WebGL takes first and count as GLint and GLsizei: a range past
        // that has no vertex WebGL can number, and no buffer holds it.
        if u64::from(first as u32) + u64::from(count as u32) > u64::from(draw::MAX_VERTICES) {
            c.gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        Some(DrawPlan { mode, indexed: None, first: first as u32, count: count as u32 })
    })
    .flatten();
    if let Some(plan) = plan {
        run_draw(g, call, plan);
    }
}

/// `glDrawElements` (§2.8): `GL_UNSIGNED_BYTE` and `GL_UNSIGNED_SHORT`
/// indices (`GL_UNSIGNED_INT` needs `GL_OES_element_index_uint`, which is
/// not exposed), from the element buffer at the offset `indices`, or from
/// client memory with none bound.
///
/// # Safety
/// With no element buffer bound, `indices` is readable for `count`
/// indices of `type_`, as GLES requires of the caller.
pub unsafe fn draw_elements(g: &mut impl Gpu, mode: GLenum, count: GLsizei, type_: GLenum, indices: *const core::ffi::c_void) {
    let call = "glDrawElements";
    let plan = with_context(g, |c, dev| {
        if draw::MODES.contains(&mode) && !draw::INDEX_TYPES.contains(&type_) {
            c.gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        match check_draw(c, mode, count) {
            Ok(true) => {}
            _ => return None,
        }
        let size = draw::index_size(type_).expect("checked") as u64;
        let bytes = count as u64 * size;
        let buffer = c.gl.buffer_binding(GL_ELEMENT_ARRAY_BUFFER).unwrap_or(0);
        let source = if buffer != 0 {
            // Review focus 5: indices past the buffer's store are refused,
            // as WebGL requires (§2.8 leaves the read undefined).
            let offset = indices as usize;
            if offset as u64 + bytes > u64::from(c.gl.buffer(buffer).size) {
                c.gl.set_error(GL_INVALID_OPERATION);
                return None;
            }
            Indices::Buffer { buffer, offset }
        } else {
            // F7: client indices are copied at the call. A count no staging
            // buffer can hold is GL_OUT_OF_MEMORY (review focus 5).
            if bytes > u64::from(buf::MAX_SIZE) {
                c.gl.set_error(GL_OUT_OF_MEMORY);
                return None;
            }
            let copy = c.stage(dev, || {
                let mut out = format::staging(bytes as usize)?;
                // SAFETY: the caller's indices, as GLES requires them.
                out.extend_from_slice(unsafe { core::slice::from_raw_parts(indices.cast::<u8>(), bytes as usize) });
                Some(out)
            });
            match copy {
                Ok(copy) => Indices::Client(copy),
                Err(error) => {
                    c.gl.set_error(error);
                    return None;
                }
            }
        };
        Some(DrawPlan { mode, indexed: Some((type_, count as u32, source)), first: 0, count: count as u32 })
    })
    .flatten();
    let Some(plan) = plan else { return };
    // An element buffer without a driver copy is read back once (Ruling
    // F8b), so its indices can be scanned.
    if let Some((_, _, Indices::Buffer { buffer, .. })) = &plan.indexed {
        let buffer = *buffer;
        if !buffer::read_back(g, call, |_| alloc::vec![buffer]) {
            return;
        }
    }
    run_draw(g, call, plan);
}

/// What follows a draw's checks (slice 4b Task 5 obligation 2): the
/// vertex range (an indexed draw's from its indices, F7), the range check
/// (review focus 1), `sync_program`, `flush_uniforms` and
/// `flush_driver_uniforms`, then
/// `prepare_arrays`, then the target, the clear-time and draw-time state,
/// the samplers, the indices if WebGL cannot read them in place, and the
/// draw record.
fn run_draw(g: &mut impl Gpu, call: &'static str, mut plan: DrawPlan) {
    // A Wayland window's frame is reserved first, without the driver
    // lock (slice 5 Task 10, `egl::window::reserve_present`).
    crate::egl::window::reserve_present(g);
    let range = with_context(g, |c, dev| -> Option<(u32, u32)> {
        let (lo, hi) = match &plan.indexed {
            None => (plan.first, plan.first + plan.count - 1),
            Some((type_, count, source)) => {
                let data: &[u8] = match source {
                    Indices::Client(bytes) => bytes,
                    Indices::Buffer { buffer, offset } => {
                        &c.gl.buffer(*buffer).contents().expect("read back above")[*offset..]
                    }
                    Indices::Widened { .. } => unreachable!("stage_indices, below, makes it"),
                };
                index_range(*type_, data, *count as usize).expect("the range check covered the indices")
            }
        };
        if !arrays_cover(c, call, hi) {
            return None;
        }
        // Indices WebGL cannot read in place are staged now, before the
        // program, uniforms and arrays are queued, so a GL_OUT_OF_MEMORY
        // leaves nothing of the draw behind.
        if let Some((type_, count, source)) = &mut plan.indexed {
            if let Err(error) = stage_indices(c, dev, type_, *count, source, hi) {
                c.gl.set_error(error);
                return None;
            }
        }
        c.sync_program(dev, call);
        if let Err(error) = c.flush_uniforms(dev, call) {
            c.gl.set_error(error);
            return None;
        }
        c.flush_driver_uniforms(dev, call);
        Some((lo, hi))
    })
    .flatten();
    let Some((lo, hi)) = range else { return };
    // Client staging covers [lo, hi] at its own vertex numbers, in a store
    // of [0, hi]: WebGL 2 has no base vertex to renumber a range from 0.
    match prepare_arrays(g, call, lo, hi - lo + 1) {
        Some(Ok(())) => {}
        Some(Err(error)) => {
            state(g, |s| s.set_error(error));
            return;
        }
        None => return,
    }
    with_context(g, |c, dev| {
        // A window's frame is reserved at its first color use; with no
        // free slot the draw is skipped (slice 5 ruling G9).
        if !c.color_ready(dev) {
            return;
        }
        let draw_record = match plan.indexed {
            None => Command::Draw { mode: plan.mode, first: plan.first, count: plan.count },
            Some((type_, count, source)) => {
                let (buffer, offset) = match source {
                    Indices::Buffer { buffer, offset } => {
                        (c.gl.buffer(buffer).exec().expect("a store holding the indices"), offset as u32)
                    }
                    Indices::Client(copy) => match c.upload_indices(dev, call, copy) {
                        Ok(exec) => (exec, 0),
                        Err(error) => return c.gl.set_error(error),
                    },
                    Indices::Widened { exec, offset } => (exec, offset as u32),
                };
                Command::DrawIndexed { mode: plan.mode, count, type_, buffer, offset }
            }
        };
        let target = match c.gl.sync_target() {
            Ok(target) => target,
            Err(error) => return c.gl.set_error(error),
        };
        for command in target {
            c.push(dev, call, command);
        }
        c.sync_gl(dev, call);
        if let Some(set_state) = c.gl.sync_clear_state() {
            c.push(dev, call, set_state);
        }
        let passes = c.gl.draw_state(plan.mode);
        if let Some(draw_state) = c.gl.sync_draw_state(passes.first) {
            c.push(dev, call, draw_state);
        }
        let binds = match c.gl.sync_samplers() {
            Ok(binds) => binds,
            Err(texture) => {
                // GLES 2.0 §4.4.3: a texture sampled while it is the color
                // image drawn to gives undefined results; WebGL 2 refuses
                // the draw. Skipped, with no GL error, and reported once
                // per context.
                if c.gl.first_feedback_report() {
                    crate::diag(format_args!(
                        "{call}: texture {texture} is sampled while it is the color image drawn to (a feedback \
                         loop); the draw is skipped"
                    ));
                }
                return;
            }
        };
        for command in binds {
            c.push(dev, call, command);
        }
        c.push(dev, call, draw_record);
        // F10: the second pass, the same vertices under the other face's
        // stencil state (`State::draw_state`).
        if let Some(second) = passes.second {
            if let Some(draw_state) = c.gl.sync_draw_state(second) {
                c.push(dev, call, draw_state);
            }
            c.push(dev, call, draw_record);
        }
        c.gl.vertex_sent_mut().forget_enabled_currents();
    });
}

/// Makes `source` a staged copy (`Indices::Client`) when WebGL cannot read
/// it in place:
///
/// - an element-buffer offset that is not a multiple of the index size is
///   copied from the driver's copy of the buffer, only the draw's `count`
///   indices, through fallible staging;
/// - indices whose largest, `hi`, is the type's largest value are widened
///   to the next type (`GL_UNSIGNED_BYTE` to `GL_UNSIGNED_SHORT`,
///   `GL_UNSIGNED_SHORT` to `GL_UNSIGNED_INT`), and `type_` with them:
///   WebGL 2 always restarts the primitive at that index (WebGL 2.0 §5.18,
///   ES 3.0.6 §2.9.1 `PRIMITIVE_RESTART_FIXED_INDEX`), where GLES 2.0
///   draws it as a vertex. The wider type's largest value never occurs.
///
/// Indices at an aligned offset of an element buffer are widened once for
/// the whole store, into the buffer's widened copy (`buffer::Widened`),
/// which later draws reuse until the store changes; the draw reads them at
/// twice its offset. Where the whole store widened would pass
/// `buf::MAX_SIZE`, no executor buffer name is left for the copy, or the
/// driver heap cannot hold the whole store widened, the draw's own
/// indices are staged widened instead, as client indices are: the copy
/// is a saving, never a reason a draw that fits would fail.
///
/// Widened indices past `buf::MAX_SIZE` are `GL_OUT_OF_MEMORY`. Also
/// checks that the index staging buffer exists or can be named, so
/// `upload_indices` cannot fail once the draw's other records are queued.
fn stage_indices(
    c: &mut Context,
    dev: &mut impl Device,
    type_: &mut GLenum,
    count: u32,
    source: &mut Indices,
    hi: u32,
) -> Result<(), GLenum> {
    let size = draw::index_size(*type_).expect("checked") as usize;
    let widen = (*type_ == GL_UNSIGNED_BYTE && hi == 0xff) || (*type_ == GL_UNSIGNED_SHORT && hi == 0xffff);
    let staged = match *source {
        Indices::Buffer { offset, .. } if offset % size == 0 && !widen => return Ok(()),
        Indices::Buffer { .. } | Indices::Client(_) if !widen => None,
        _ => Some(2 * size),
    };
    let bytes = count as usize * size;
    if let (true, Indices::Buffer { buffer, offset }) = (widen, &*source)
        && offset % size == 0
        && let Some(exec) = widened_copy(c, dev, *buffer, size)
    {
        *type_ = if size == 1 { GL_UNSIGNED_SHORT } else { kgpu_stream::draw::UNSIGNED_INT };
        *source = Indices::Widened { exec, offset: offset * 2 };
        return Ok(());
    }
    if let Some(wide) = staged {
        // Widening doubles the bytes: past what an executor buffer holds,
        // the draw is GL_OUT_OF_MEMORY here (review focus 5), never a
        // store the executor refuses.
        if count as u64 * wide as u64 > u64::from(buf::MAX_SIZE) {
            return Err(GL_OUT_OF_MEMORY);
        }
        let mut out = c.stage(dev, || format::staging(count as usize * wide))?;
        let data: &[u8] = match source {
            Indices::Buffer { buffer, offset } => {
                &c.gl.buffer(*buffer).contents().expect("read back above")[*offset..*offset + bytes]
            }
            Indices::Client(copy) => copy,
            Indices::Widened { .. } => unreachable!("made below"),
        };
        widen_into(data, size, &mut out);
        *type_ = if size == 1 { GL_UNSIGNED_SHORT } else { kgpu_stream::draw::UNSIGNED_INT };
        *source = Indices::Client(out);
    } else if let Indices::Buffer { buffer, offset } = *source {
        let copy = {
            let mut out = c.stage(dev, || format::staging(bytes))?;
            let contents = c.gl.buffer(buffer).contents().expect("read back above");
            out.extend_from_slice(&contents[offset..offset + bytes]);
            out
        };
        *source = Indices::Client(copy);
    }
    if c.gl.vertex_sent_mut().index_staging.is_none() && c.gl.exec_buffers_mut().full() {
        return Err(GL_OUT_OF_MEMORY);
    }
    Ok(())
}

/// Appends `data`'s indices of `size` bytes (1 or 2) to `out` at twice
/// that size.
pub(crate) fn widen_into(data: &[u8], size: usize, out: &mut Vec<u8>) {
    for index in data.chunks_exact(size) {
        if size == 1 {
            out.extend_from_slice(&u16::from(index[0]).to_le_bytes());
        } else {
            out.extend_from_slice(&u32::from(u16::from_le_bytes([index[0], index[1]])).to_le_bytes());
        }
    }
}

/// Element buffer `buffer`'s widened copy of its indices of `size` bytes
/// (`buffer::Widened`): its executor name, made or uploaded again first
/// if it has none or the store changed since. `None` where the draw must
/// stage its own indices instead (`stage_indices`): the store widened
/// would pass `buf::MAX_SIZE`, no executor buffer name is left, or the
/// whole store widened cannot be staged even after reclaiming retired
/// submissions (the draw's own indices are far smaller).
fn widened_copy(c: &mut Context, dev: &mut impl Device, buffer: GLuint, size: usize) -> Option<u32> {
    let held = c.gl.buffer(buffer).widened();
    if let Some(w) = held
        && w.fresh
        && w.from == size
    {
        return Some(w.exec);
    }
    let len = c.gl.buffer(buffer).size as usize / size * size;
    let wide = len * 2;
    if wide as u64 > u64::from(buf::MAX_SIZE) || (held.is_none() && c.gl.exec_buffers_mut().full()) {
        return None;
    }
    let Ok(mut out) = c.stage(dev, || format::staging(wide)) else { return None };
    widen_into(&c.gl.buffer(buffer).contents().expect("read back above")[..len], size, &mut out);
    const CALL: &str = "glDrawElements";
    let exec = match held {
        Some(w) => w.exec,
        None => {
            let exec = c.gl.exec_buffers_mut().take();
            c.push(dev, CALL, Command::BufferCreate { buffer: exec });
            exec
        }
    };
    let store = |src, src_offset| Command::BufferData {
        buffer: exec,
        size: wide as u32,
        usage: buf::STATIC_DRAW,
        src,
        target: buf::ELEMENT_ARRAY_BUFFER,
        src_offset,
    };
    c.push_upload(dev, CALL, store, out);
    c.gl.buffer_and_names(buffer).0.set_widened(buffer::Widened { exec, from: size, fresh: true });
    Some(exec)
}

impl Context {
    /// Uploads `indices` into the context's index staging buffer, creating
    /// or growing it (as an element store, so the executor makes its
    /// element twin first), and returns its executor name.
    fn upload_indices(&mut self, dev: &mut impl Device, call: &'static str, indices: Vec<u8>) -> Result<u32, GLenum> {
        let len = indices.len() as u32;
        let (exec, size) = match self.gl.vertex_sent_mut().index_staging {
            Some(held) => held,
            None => {
                let names = self.gl.exec_buffers_mut();
                if names.full() {
                    return Err(GL_OUT_OF_MEMORY);
                }
                let exec = names.take();
                self.push(dev, call, Command::BufferCreate { buffer: exec });
                (exec, 0)
            }
        };
        if size < len {
            let store = Command::BufferData {
                buffer: exec,
                size: len,
                usage: buf::STREAM_DRAW,
                src: buf::NO_SOURCE,
                target: buf::ELEMENT_ARRAY_BUFFER,
                src_offset: 0,
            };
            self.push(dev, call, store);
        }
        self.gl.vertex_sent_mut().index_staging = Some((exec, size.max(len)));
        self.push_upload(dev, call, |src, src_offset| Command::BufferSubData { buffer: exec, offset: 0, size: len, src, src_offset }, indices);
        Ok(exec)
    }
}
