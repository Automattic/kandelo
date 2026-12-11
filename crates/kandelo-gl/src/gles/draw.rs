//! What a draw sends before its draw record (slice 4b): the vertex arrays
//! WebGL 2 cannot read in place, copied into staging buffers, and the
//! executor's vertex array state brought to the GL state, only where it
//! differs.
//!
//! Ownership: the GL vertex array state is `State`'s (tables 6.2 and
//! 6.16), one entry per generic attribute location, so two attributes a
//! program aliases to one location share it (§2.10.4). On an
//! ES 3.0 context that state is the bound vertex array object's (ES 3.0.6
//! §2.10), which `State` swaps in at the bind; the executor has a single
//! vertex array state, so a bind encodes nothing and the next draw sends
//! what differs from the object last drawn with, as for any change. This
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
//!
//! OpenGL ES 3.0 adds integer arrays and current values, instance
//! divisors and instanced draws (ES 3.0.6 §2.9.3). An integer array goes
//! out as `AttribIPointer` and an integer current value as
//! `AttribCurrentI`; a divisor as `AttribDivisor`, only where it differs.
//! An array with divisor d reads elements `0..ceil(instances / d)`
//! whatever the vertex range, so that is what staging copies (at element
//! 0) and what the range check covers; a draw that is not instanced reads
//! element 0, as one instance. An ES 2.0 context sets none of these, so
//! its draws encode no version 24 record. WebGL 2 refuses a draw whose
//! array or current value is of another kind (float, signed or unsigned
//! integer) than the shader input it feeds, where ES 3.0.6 §2.9 leaves the
//! result undefined: such a draw is skipped with no GL error
//! (`inputs_match`).

use super::es3;
use super::state::{Attrib, Current, IndexedBinding, MAX_VERTEX_ATTRIBS, REPORT_UNIFORM_BUFFER, ValueKind};
use super::*;
use crate::kgpu::Device;
use alloc::string::String;
use alloc::vec::Vec;
use kgpu_stream::{AttribIPointer, AttribPointer, buf, draw, vtx};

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
    /// An integer array (`glVertexAttribIPointer`).
    pub integer: bool,
    /// The tight stride: `size` times the type's size.
    pub stride: u32,
    /// Where the first element copied goes in the staging buffer: vertex
    /// `first` at `first * stride`, or element 0 at 0 for an array with a
    /// divisor.
    pub offset: u32,
}

/// What `stage_vertex_range` copied for one draw.
#[derive(Debug, Default)]
pub struct StagedArrays {
    pub arrays: Vec<StagedArray>,
}

/// An array as the executor reads it: an `AttribPointer`, or with
/// `integer` the `AttribIPointer` of the same fields (never normalized).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Array {
    pointer: AttribPointer,
    integer: bool,
}

impl Array {
    fn record(self) -> Command {
        let p = self.pointer;
        if self.integer {
            let (index, buffer, size, type_, stride, offset) = (p.index, p.buffer, p.size, p.type_, p.stride, p.offset);
            Command::AttribIPointer(AttribIPointer { index, buffer, size, type_, stride, offset })
        } else {
            Command::AttribPointer(p)
        }
    }
}

/// What the executor's vertex array state holds for one location, as
/// encoded: its array (`None` until one is sent), whether it is enabled,
/// its divisor, and its current value, bitwise and of its kind.
#[derive(Clone, Copy, Debug)]
struct SentAttrib {
    array: Option<Array>,
    enabled: bool,
    divisor: u32,
    current: Current,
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
    /// The input kind mismatch diagnostic was written (once per context).
    kind_reported: bool,
    /// The unrestartable index diagnostic was written (once per context).
    restart_reported: bool,
}

impl Default for VertexSent {
    fn default() -> Self {
        Self::new()
    }
}

impl VertexSent {
    /// A new executor context's: no arrays, all disabled, GL's initial
    /// current values.
    pub const fn new() -> Self {
        let attrib = SentAttrib { array: None, enabled: false, divisor: 0, current: Current::INITIAL };
        Self {
            attribs: [attrib; MAX_VERTEX_ATTRIBS],
            staging: [None; MAX_VERTEX_ATTRIBS],
            index_staging: None,
            range_reported: false,
            kind_reported: false,
            restart_reported: false,
        }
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

    /// The locations whose array reads one of executor buffers `buffers`,
    /// now recorded as pointing at none and disabled, as the
    /// `AttribDetach` records the caller sends leave them.
    fn detach(&mut self, buffers: &[u32]) -> Vec<u32> {
        let mut detached = Vec::new();
        for (index, a) in self.attribs.iter_mut().enumerate() {
            if a.array.is_some_and(|array| buffers.contains(&array.pointer.buffer)) {
                (a.array, a.enabled) = (None, false);
                detached.push(index as u32);
            }
        }
        detached
    }
}

/// A current value no `AttribCurrent` sends: float NaN bits a GL value
/// never compares equal to, since the comparison is bitwise against what
/// the application set, and an application NaN has the quiet bit.
const UNKNOWN_CURRENT: Current = Current { kind: ValueKind::Float, bits: [0x7f80_0001; 4] };

/// The generic attribute locations an attribute of GL type `ty` takes: a
/// matrix one per column (ES 3.0.6 §2.11.5).
fn columns(ty: GLenum) -> i32 {
    match ty {
        GL_FLOAT_MAT2 | es3::GL_FLOAT_MAT2x3 | es3::GL_FLOAT_MAT2x4 => 2,
        GL_FLOAT_MAT3 | es3::GL_FLOAT_MAT3x2 | es3::GL_FLOAT_MAT3x4 => 3,
        GL_FLOAT_MAT4 | es3::GL_FLOAT_MAT4x2 | es3::GL_FLOAT_MAT4x3 => 4,
        _ => 1,
    }
}

/// The kind of value a shader input of GL type `ty` reads.
fn input_kind(ty: GLenum) -> ValueKind {
    match ty {
        GL_INT | GL_INT_VEC2 | GL_INT_VEC3 | GL_INT_VEC4 => ValueKind::Int,
        GL_UNSIGNED_INT | es3::GL_UNSIGNED_INT_VEC2 | es3::GL_UNSIGNED_INT_VEC3 | es3::GL_UNSIGNED_INT_VEC4 => {
            ValueKind::Uint
        }
        _ => ValueKind::Float,
    }
}

/// The locations the current executable's attributes read, as a mask.
fn consumed(gl: &State) -> u32 {
    let Some(program) = gl.executable() else { return 0 };
    let mut mask = 0;
    for a in &program.attributes {
        for l in a.location..a.location + columns(a.ty) {
            if (0..MAX_VERTEX_ATTRIBS as i32).contains(&l) {
                mask |= 1 << l;
            }
        }
    }
    mask
}

/// The buffer keys a draw reads: those of the enabled arrays the current
/// program reads from buffers and those at the binding points its
/// uniform blocks read.
fn read_buffers(gl: &State) -> Vec<GLuint> {
    let mask = consumed(gl);
    let arrays = (0..MAX_VERTEX_ATTRIBS)
        .filter(|&i| mask & (1 << i) != 0)
        .map(|i| gl.attrib(i))
        .filter(|a| a.enabled && a.buffer != 0)
        .map(|a| a.buffer);
    let blocks = gl.uniform_block_buffers().into_iter().map(|(_, binding)| binding.buffer).filter(|&b| b != 0);
    arrays.chain(blocks).collect()
}

/// The elements an array with `divisor` reads in a draw of `instances`
/// instances (ES 3.0.6 §2.9.3: instance `i` reads element
/// `floor(i / divisor)`), `None` for an array read per vertex.
fn instanced_elements(divisor: u32, instances: u32) -> Option<u32> {
    (divisor != 0).then(|| instances.div_ceil(divisor))
}

/// How the executor can read an array.
enum Source {
    /// In place, from its buffer.
    Direct(Array),
    /// Through a staging copy.
    Staged,
    /// Not at all: its buffer has no store yet. A draw that reads it reads
    /// past its store (the draw's range check, Task 5).
    None,
}

/// The bytes of one vertex's `size` components of an attribute type: a
/// packed ES 3.0 type holds all four in one 4-byte word (ES 3.0.6 §2.9);
/// otherwise `size` components of 1 (bytes), 2 (shorts, half floats) or 4
/// bytes (`GL_FIXED`, floats and 32-bit integers).
fn element_size(type_: GLenum, size: GLint) -> usize {
    if vtx::is_packed(type_) {
        return 4;
    }
    let component = match type_ {
        GL_BYTE | GL_UNSIGNED_BYTE => 1,
        GL_SHORT | GL_UNSIGNED_SHORT | es3::GL_HALF_FLOAT => 2,
        _ => 4,
    };
    size as usize * component
}

/// The stride an array's vertices are apart: its own, or tight for 0.
fn stride_of(a: &Attrib) -> usize {
    if a.stride == 0 { element_size(a.type_, a.size) } else { a.stride as usize }
}

fn source(gl: &State, index: usize, a: &Attrib) -> Source {
    if a.buffer == 0 {
        return Source::Staged;
    }
    let Some(exec) = gl.buffer(a.buffer).exec() else { return Source::None };
    let unit = if a.integer { vtx::integer_type_size(a.type_) } else { vtx::type_size(a.type_) };
    let (Some(unit), Ok(offset)) = (unit, u32::try_from(a.pointer)) else {
        return Source::Staged;
    };
    let stride = stride_of(a);
    if stride > vtx::MAX_STRIDE as usize || stride % unit as usize != 0 || offset % unit != 0 {
        return Source::Staged;
    }
    let pointer = AttribPointer {
        index: index as u32,
        buffer: exec,
        size: a.size,
        type_: a.type_,
        normalized: a.normalized,
        stride: stride as i32,
        offset,
    };
    Source::Direct(Array { pointer, integer: a.integer })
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

/// What a draw of `count` vertices from `first`, and `instances`
/// instances, does before its draw record: reads back the buffers staging
/// needs and has no copy of (`buffer::read_back`, waiting without the
/// driver lock), then stages the arrays and brings the executor's vertex
/// array state to the GL state. `None` if the context is lost, has none
/// current, or the read back failed (its error, if any, is recorded); else
/// the staging result.
pub(crate) fn prepare_arrays<G: Gpu>(
    g: &mut G,
    call: &'static str,
    first: u32,
    count: u32,
    instances: u32,
) -> Option<Result<(), GLenum>> {
    if !buffer::read_back(g, call, staged_buffers) {
        return None;
    }
    with_context(g, |c, dev| {
        let staged = c.stage_vertex_range(dev, first, count, instances)?;
        c.sync_vertex_arrays(dev, call, staged)
    })
}

impl Context {
    /// Stages the arrays of a draw of `count` vertices from `first`, and
    /// `instances` instances, that the executor cannot read in place
    /// (module docs). `GL_OUT_OF_MEMORY`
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
        instances: u32,
    ) -> Result<StagedArrays, GLenum> {
        let mut staged = StagedArrays::default();
        if count == 0 || instances == 0 {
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
            let element = element_size(a.type_, a.size);
            let type_ = if a.type_ == GL_FIXED { GL_FLOAT } else { a.type_ };
            // Tight, and a multiple of the type's size, as WebGL requires.
            let stride = element_size(type_, a.size) as u64;
            // An instanced array's elements are numbered from 0 by
            // instance, not by vertex.
            let (first, count) = match instanced_elements(a.divisor, instances) {
                Some(elements) => (0, u64::from(elements)),
                None => (u64::from(first), u64::from(count)),
            };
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
                integer: a.integer,
                stride: stride as u32,
                offset: (first * stride) as u32,
            });
        }
        Ok(staged)
    }

    /// Encodes what brings the executor's vertex array state to the GL
    /// state for a draw that `staged` was staged for: the staged uploads,
    /// then, location by location, each array, enable, divisor (of an
    /// enabled array) and current value that differs from what the
    /// executor holds (module docs).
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
            let array = match by_location[index].take() {
                Some(s) => Some(self.upload_staged(dev, call, s)?),
                None if a.enabled => match source(&self.gl, index, &a) {
                    Source::Direct(array) => Some(array),
                    Source::Staged | Source::None => None,
                },
                None => None,
            };
            let sent = self.gl.vertex_sent_mut().attribs[index];
            let enabled = array.is_some();
            if let Some(array) = array.filter(|&array| sent.array != Some(array)) {
                self.push(dev, call, array.record());
                self.gl.vertex_sent_mut().attribs[index].array = Some(array);
            }
            if enabled != sent.enabled {
                self.push(dev, call, Command::AttribEnable { index: index as u32, enabled });
                self.gl.vertex_sent_mut().attribs[index].enabled = enabled;
            }
            if enabled && a.divisor != sent.divisor {
                self.push(dev, call, Command::AttribDivisor { index: index as u32, divisor: a.divisor });
                self.gl.vertex_sent_mut().attribs[index].divisor = a.divisor;
            }
            if !enabled && a.current != sent.current {
                let index = index as u32;
                let record = match a.current.kind {
                    ValueKind::Float => Command::AttribCurrent { index, value: a.current.floats() },
                    kind => Command::AttribCurrentI { index, unsigned: kind == ValueKind::Uint, value: a.current.bits },
                };
                self.push(dev, call, record);
                self.gl.vertex_sent_mut().attribs[index as usize].current = a.current;
            }
        }
        Ok(())
    }

    /// Uploads one staged array into its location's staging buffer,
    /// creating or growing it first, and returns the array that reads it.
    fn upload_staged(&mut self, dev: &mut impl Device, call: &'static str, s: StagedArray) -> Result<Array, GLenum> {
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
        let pointer = AttribPointer {
            index: s.location as u32,
            buffer: exec,
            size: s.size,
            type_: s.type_,
            normalized: s.normalized,
            stride: s.stride as i32,
            offset: 0,
        };
        Ok(Array { pointer, integer: s.integer })
    }
}

/// The smallest and largest of the first `count` indices of `type_`
/// (`GL_UNSIGNED_BYTE`, `GL_UNSIGNED_SHORT` or `GL_UNSIGNED_INT`,
/// little-endian) in `data`: the vertex range an indexed draw reads (F7).
/// With `restart`, the type's largest value ends a primitive and names no
/// vertex (ES 3.0.6 §2.9.1), so it is left out. The caller reads a buffer
/// without a driver copy back first (`buffer::read_back`, Ruling F8b).
/// `None` if `count` is 0, `data` holds fewer than `count` indices, the
/// type is another, or with `restart` every index is the restart value.
pub fn index_range(type_: GLenum, data: &[u8], count: usize, restart: bool) -> Option<(u32, u32)> {
    let width = draw::index_size(type_)? as usize;
    let bytes = data.get(..count.checked_mul(width)?)?;
    let index = |c: &[u8]| match width {
        1 => u32::from(c[0]),
        2 => u32::from(u16::from_le_bytes([c[0], c[1]])),
        _ => u32::from_le_bytes([c[0], c[1], c[2], c[3]]),
    };
    let skip = restart.then(|| restart_index(width));
    let mut indices = bytes.chunks_exact(width).map(index).filter(|&i| Some(i) != skip);
    let first = indices.next()?;
    Some(indices.fold((first, first), |(lo, hi), i| (lo.min(i), hi.max(i))))
}

/// The largest of the first `count` indices (`index_range`, restart off).
pub fn max_index(type_: GLenum, data: &[u8], count: usize) -> Option<u32> {
    index_range(type_, data, count, false).map(|(_, hi)| hi)
}

/// The fixed restart index of indices `width` bytes wide: the type's
/// largest value (ES 3.0.6 §2.9.1), which WebGL 2 always restarts at.
fn restart_index(width: usize) -> u32 {
    if width >= 4 { u32::MAX } else { (1 << (8 * width)) - 1 }
}

// --- Draws (§2.8, §2.10.5, §4.4.5): `glDrawArrays` and `glDrawElements`,
// and ES 3.0's instanced forms (ES 3.0.6 §2.9.3). ---------------------------

/// What the checks of a draw leave to do: the vertices it reads, and for
/// an indexed draw its indices.
struct DrawPlan {
    mode: u32,
    /// Indices: (type, count, source).
    indexed: Option<(GLenum, u32, Indices)>,
    /// `glDrawArrays`' first vertex and count.
    first: u32,
    count: u32,
    /// An instanced draw's instance count (at least 1); `None` for a draw
    /// that is not instanced, which reads instance 0 alone.
    instances: Option<u32>,
}

impl DrawPlan {
    /// The instances the draw reads, for staging and range checks.
    fn instances(&self) -> u32 {
        self.instances.unwrap_or(1)
    }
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
/// `GL_INVALID_ENUM`, a negative count or instance count (ES 3.0.6
/// §2.9.3) `GL_INVALID_VALUE`, an incomplete framebuffer
/// `GL_INVALID_FRAMEBUFFER_OPERATION`. With no program in use
/// the draw does nothing and is no error (§2.10.3: "the results ... are
/// undefined. However, this is not an error"). Samplers of different
/// types on one unit are `GL_INVALID_OPERATION` (§2.10.5). `Ok(false)`:
/// nothing to draw, with no error. A draw that is not instanced passes 1.
///
/// Transform feedback's errors follow (`feedback::check_draw`).
///
/// Then the ES 3.0 state a valid draw that draws something may meet:
/// with `GL_RASTERIZER_DISCARD` on, a draw has no effect unless transform
/// feedback captures it (ES 3.0.6 §3.1: every primitive is discarded
/// before rasterization, and transform feedback is the only stage before
/// it with an effect), so nothing is sent. A mapped buffer the draw would
/// read, through an array, the element binding or a uniform block's
/// binding point, is `GL_INVALID_OPERATION` (§2.10.3). The model does not
/// cover a blend WebGL 2 would clamp for some draw buffers and not
/// others, nor an external texture sampled through a sampler object
/// (`State::unmodeled_sampling`), so such a draw ends the process
/// (`State::refuse_unimplemented`) rather than draw something else.
fn check_draw(
    c: &mut Context,
    call: &str,
    mode: GLenum,
    count: GLsizei,
    instances: GLsizei,
    indexed: bool,
) -> Result<bool, ()> {
    let fail = |c: &mut Context, error| {
        c.gl.set_error(error);
        Err(())
    };
    if !draw::MODES.contains(&mode) {
        return fail(c, GL_INVALID_ENUM);
    }
    if count < 0 || instances < 0 {
        return fail(c, GL_INVALID_VALUE);
    }
    if !c.gl.framebuffer_complete() {
        return fail(c, GL_INVALID_FRAMEBUFFER_OPERATION);
    }
    // ES 3.0.6 §2.10.3: a draw may not source a mapped buffer, through an
    // enabled array or, for an indexed draw, the element array binding.
    let mapped = |name: GLuint| name != 0 && c.gl.buffer(name).mapped();
    let elements = c.gl.buffer_binding(GL_ELEMENT_ARRAY_BUFFER).unwrap_or(0);
    if (indexed && mapped(elements))
        || (0..MAX_VERTEX_ATTRIBS).any(|i| {
            let a = c.gl.attrib(i);
            a.enabled && mapped(a.buffer)
        })
    {
        return fail(c, GL_INVALID_OPERATION);
    }
    match super::feedback::check_draw(&mut c.gl, call, mode, count as u32, instances as u32, indexed) {
        Ok(()) => {}
        Err(Some(error)) => return fail(c, error),
        Err(None) => return Err(()),
    }
    if c.gl.executable().is_none() {
        return Ok(false);
    }
    // §2.10.3 again: a buffer at a binding point an active uniform block
    // reads.
    if c.gl.uniform_block_buffers().iter().any(|&(_, b)| b.buffer != 0 && c.gl.buffer(b.buffer).mapped()) {
        return fail(c, GL_INVALID_OPERATION);
    }
    if c.gl.programs().sampler_conflict().is_some() {
        return fail(c, GL_INVALID_OPERATION);
    }
    // A draw of no instances, or of fewer vertices than one of its
    // primitives, draws nothing (§2.6.1 ignores an incomplete primitive),
    // so nothing is sent.
    // [RUNTIME-WORKAROUND: FIREFOX-SHORT-UBYTE-DRAW-RESTART] Sending one
    // would not only be waste: on Firefox an `GL_UNSIGNED_BYTE` one stops
    // later draws from restarting at index 0xFF.
    let discarded = c.gl.rasterizer_discard() && c.gl.feedback().capturing().is_none();
    if count < primitive_vertices(mode) || instances == 0 || discarded {
        return Ok(false);
    }
    if c.gl.blend_fold_split() {
        c.gl.refuse_unimplemented(alloc::format!(
            "{call}: a constant blend factor WebGL 2 refuses with its destination factor, a blend color outside \
             [0, 1], and both fixed-point and floating-point draw buffers: a blend factor clamped for some draw \
             buffers and not others"
        ));
        return Err(());
    }
    if let Some(what) = c.gl.unmodeled_sampling(call) {
        c.gl.refuse_unimplemented(what);
        return Err(());
    }
    Ok(true)
}

/// The bytes of a binding's buffer a block reads from its start: the
/// whole store for `glBindBufferBase`, else the range clipped to the store
/// (OpenGL ES 3.0.6 §2.12.6.5); 0 for no buffer.
fn uniform_buffer_bytes(c: &Context, binding: IndexedBinding) -> u32 {
    if binding.buffer == 0 {
        return 0;
    }
    let store = i64::from(c.gl.buffer(binding.buffer).size);
    let size = if binding.size == 0 { store } else { binding.size.min(store - binding.start) };
    size.clamp(0, i64::from(u32::MAX)) as u32
}

/// Whether every active uniform block of the executable reads a buffer
/// holding its data size from its binding's start, and if not, the
/// diagnostic (once per context) and `false`: §2.12.6.5 leaves such a
/// draw's shader results undefined and WebGL 2 refuses it, so the draw is
/// skipped with no GL error, as one whose arrays fall short is
/// (`arrays_cover`).
fn uniform_buffers_cover(c: &mut Context, call: &str) -> bool {
    let short = c.gl.uniform_block_buffers().into_iter().enumerate().find_map(|(index, (needs, binding))| {
        let bytes = uniform_buffer_bytes(c, binding);
        (bytes < needs).then_some((index, needs, binding.buffer, bytes))
    });
    let Some((index, needs, buffer, bytes)) = short else { return true };
    if c.gl.first_report(REPORT_UNIFORM_BUFFER) {
        let name = c.gl.executable().map_or(String::new(), |l| l.blocks[index].name.clone());
        let holds =
            if buffer == 0 { String::from("no buffer") } else { alloc::format!("{bytes} bytes of buffer {buffer}") };
        crate::diag(format_args!(
            "{call}: uniform block {name} reads {holds} at its binding point, short of its {needs} bytes; WebGL 2 \
             refuses such a draw, so it is skipped"
        ));
    }
    false
}

/// The records that bind the range each active uniform block reads at the
/// executor's binding point of the block's own index (`kgpu_stream::prog`)
/// for the next draw record. `uniform_buffers_cover` found every range at
/// least the block's data size, so each is nonempty and inside its store.
fn uniform_buffer_records(c: &Context) -> Vec<Command> {
    let blocks = c.gl.uniform_block_buffers();
    let mut records = Vec::with_capacity(blocks.len());
    for (index, (_, binding)) in blocks.into_iter().enumerate() {
        let size = uniform_buffer_bytes(c, binding);
        let buffer = c.gl.buffer(binding.buffer).exec().expect("a nonempty store has an executor buffer");
        records.push(Command::UniformBufferBind { index: index as u32, buffer, offset: binding.start as u32, size });
    }
    records
}

/// The fewest vertices one primitive of `mode` takes (§2.6.1): a point
/// one, the line modes two, the triangle modes three.
fn primitive_vertices(mode: GLenum) -> GLsizei {
    match mode {
        0 => 1,
        1..=3 => 2,
        _ => 3,
    }
}

/// Review focus 1: whether each enabled array the program reads from a
/// buffer holds the elements it will read, vertices `0..=last`, or for an
/// array with a divisor the elements `instances` instances read, and if
/// not, the diagnostic (once per context) and `false`: GLES 2.0 leaves a
/// read past a buffer undefined and WebGL 2 refuses it, so the draw is
/// skipped with no GL error. Client arrays are the application's promise
/// (§2.8).
fn arrays_cover(c: &mut Context, call: &str, last: u32, instances: u32) -> bool {
    let mask = consumed(&c.gl);
    for index in (0..MAX_VERTEX_ATTRIBS).filter(|&i| mask & (1 << i) != 0) {
        let a = c.gl.attrib(index);
        if !a.enabled || a.buffer == 0 {
            continue;
        }
        // `instances` is at least 1, so an instanced array reads at least
        // element 0.
        let last = instanced_elements(a.divisor, instances).map_or(last, |n| n - 1);
        let end = a.pointer as u64 + u64::from(last) * stride_of(&a) as u64 + element_size(a.type_, a.size) as u64;
        if end > u64::from(c.gl.buffer(a.buffer).size) {
            if !c.gl.vertex_sent_mut().range_reported {
                c.gl.vertex_sent_mut().range_reported = true;
                crate::diag(format_args!(
                    "{call}: attribute {index} reads past the end of buffer {} (element {last}); the draw is \
                     skipped (GLES 2.0 leaves it undefined, WebGL 2 refuses it)",
                    a.buffer
                ));
            }
            return false;
        }
    }
    true
}

/// Whether each input of the current program reads its array or current
/// value as the kind it holds (float, signed or unsigned integer), and if
/// not, the diagnostic (once per context) and `false`. ES 3.0.6 §2.9
/// leaves such a draw's result undefined and WebGL 2 refuses it, so the
/// draw is skipped with no GL error. An enabled array holds floats unless
/// `glVertexAttribIPointer` set it, then its type's signedness; a disabled
/// one, its current value's kind. An ES 2.0 context holds floats only.
fn inputs_match(c: &mut Context, call: &str) -> bool {
    let Some(program) = c.gl.executable() else { return true };
    let mismatch = program.attributes.iter().find_map(|input| {
        let want = input_kind(input.ty);
        (input.location..input.location + columns(input.ty))
            .filter(|&l| (0..MAX_VERTEX_ATTRIBS as i32).contains(&l))
            .find(|&l| {
                let a = c.gl.attrib(l as usize);
                let have = match (a.enabled, a.integer) {
                    (true, true) => ValueKind::of_integer_type(a.type_),
                    (true, false) => ValueKind::Float,
                    (false, _) => a.current.kind,
                };
                have != want
            })
            .map(|l| (input.name.clone(), l))
    });
    let Some((name, location)) = mismatch else { return true };
    if !c.gl.vertex_sent_mut().kind_reported {
        c.gl.vertex_sent_mut().kind_reported = true;
        crate::diag(format_args!(
            "{call}: input {name} reads attribute {location} as another kind (float, int or uint) than it holds; \
             the draw is skipped (OpenGL ES 3.0 leaves it undefined, WebGL 2 refuses it)"
        ));
    }
    false
}

/// Whether each sampler of the current program reads a texture of its
/// kind (float, signed or unsigned integer, or depth comparison:
/// `Texture::sample_kind`), and if not, the diagnostic (once per context)
/// and `false`. ES 3.0.6 §2.12.9.4 and §3.8.16 leave such a draw's
/// results undefined and WebGL 2 refuses it, so the draw is skipped with
/// no GL error. A texture that is not complete is no mismatch: its
/// sampler reads the black texture of its own kind (§3.8.13).
fn samplers_match(c: &mut Context, call: &str) -> bool {
    let Some((name, unit, texture)) = c.gl.sampler_kind_mismatch() else { return true };
    if c.gl.first_kind_report() {
        crate::diag(format_args!(
            "{call}: sampler {name} (unit {unit}) reads texture {texture} of another kind (float, int, uint or \
             depth comparison) than it returns; the draw is skipped (OpenGL ES 3.0 leaves it undefined, WebGL 2 \
             refuses it)"
        ));
    }
    false
}

/// Whether each color the current program writes is of its draw buffer's
/// kind (float for a fixed- or floating-point buffer, int or uint for an
/// integer one), and if not, the diagnostic (once per context) and
/// `false`. ES 3.0.6 §3.9.2.3 leaves such a draw's result undefined and
/// WebGL 2 refuses it, so the draw is skipped with no GL error. A GLSL ES
/// 1.00 shader's `gl_FragColor` or `gl_FragData[0]` is a float color for
/// draw buffer 0; a draw buffer that is `GL_NONE`, or has no image, takes
/// any.
fn outputs_match(c: &mut Context, call: &str) -> bool {
    use super::framebuffer::ColorClass;
    let Some(program) = c.gl.executable() else { return true };
    let colors = c.gl.draw_colors();
    let fits = |location: usize, kind: ValueKind| match colors.get(location).copied().flatten() {
        None => true,
        Some(color) => match color.class {
            ColorClass::Fixed | ColorClass::Float => kind == ValueKind::Float,
            ColorClass::Int => kind == ValueKind::Int,
            ColorClass::Uint => kind == ValueKind::Uint,
        },
    };
    let legacy = (program.uses.frag_color || program.uses.frag_data) && !fits(0, ValueKind::Float);
    let mismatch = program.outputs.iter().find_map(|o| {
        let kind = input_kind(o.ty);
        (0..o.array.unwrap_or(1) as i32)
            .map(|i| (o.location + i) as usize)
            .find(|&l| !fits(l, kind))
            .map(|l| (o.name.clone(), l))
    });
    let mismatch = match mismatch {
        Some(m) => m,
        None if legacy => (alloc::string::String::from("gl_FragColor"), 0),
        None => return true,
    };
    if c.gl.first_report(state::REPORT_OUTPUT_KIND) {
        crate::diag(format_args!(
            "{call}: output {} writes draw buffer {} as another kind (float, int or uint) than its color buffer \
             holds; the draw is skipped (OpenGL ES 3.0 leaves it undefined, WebGL 2 refuses it)",
            mismatch.0, mismatch.1
        ));
    }
    false
}

/// Whether blending is off or every color buffer drawn to can be
/// blended, and if not, the diagnostic (once per context) and `false`.
/// A 32-bit float color buffer blends only with `GL_EXT_float_blend`,
/// which is not exposed: ES 3.0 with `GL_EXT_color_buffer_float` leaves
/// the result undefined and WebGL 2 refuses the draw, so it is skipped
/// with no GL error. Integer color buffers are not blended (§4.1.7).
fn blend_supported(c: &mut Context, call: &str) -> bool {
    use super::framebuffer::ColorClass;
    if !c.gl.blend_enabled() {
        return true;
    }
    let float32 = |color: &super::framebuffer::Color| color.class == ColorClass::Float && color.bits.contains(&32);
    let Some(i) = c.gl.draw_colors().iter().position(|color| color.as_ref().is_some_and(float32)) else {
        return true;
    };
    if c.gl.first_report(state::REPORT_FLOAT_BLEND) {
        crate::diag(format_args!(
            "{call}: blending into draw buffer {i}, a 32-bit float color buffer, needs GL_EXT_float_blend, which \
             is not supported; the draw is skipped (WebGL 2 refuses it)"
        ));
    }
    false
}

/// `glDrawArrays` (§2.8).
pub fn draw_arrays(g: &mut impl Gpu, mode: GLenum, first: GLint, count: GLsizei) {
    arrays(g, "glDrawArrays", mode, first, count, None)
}

/// `glDrawArraysInstanced` (ES 3.0.6 §2.9.3); an ES 2.0 context refuses
/// it with `GL_INVALID_OPERATION`.
pub fn draw_arrays_instanced(g: &mut impl Gpu, mode: GLenum, first: GLint, count: GLsizei, instances: GLsizei) {
    if with_context(g, |c, _| require_es3(c)) == Some(true) {
        arrays(g, "glDrawArraysInstanced", mode, first, count, Some(instances))
    }
}

fn arrays(
    g: &mut impl Gpu,
    call: &'static str,
    mode: GLenum,
    first: GLint,
    count: GLsizei,
    instances: Option<GLsizei>,
) {
    let plan = with_context(g, |c, _| {
        if first < 0 && draw::MODES.contains(&mode) && count >= 0 {
            c.gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        match check_draw(c, call, mode, count, instances.unwrap_or(1), false) {
            Ok(true) => {}
            _ => return None,
        }
        // WebGL takes first and count as GLint and GLsizei: a range past
        // that has no vertex WebGL can number, and no buffer holds it.
        if u64::from(first as u32) + u64::from(count as u32) > u64::from(draw::MAX_VERTICES) {
            c.gl.set_error(GL_INVALID_VALUE);
            return None;
        }
        let instances = instances.map(|n| n as u32);
        Some(DrawPlan { mode, indexed: None, first: first as u32, count: count as u32, instances })
    })
    .flatten();
    if let Some(plan) = plan {
        run_draw(g, call, plan);
    }
}

/// `glDrawElements` (§2.8): `GL_UNSIGNED_BYTE` and `GL_UNSIGNED_SHORT`
/// indices, and in an ES 3.0 context `GL_UNSIGNED_INT` (an ES 2.0 one
/// would need `GL_OES_element_index_uint`, which is not exposed), from the
/// element buffer at the offset `indices`, or from client memory with none
/// bound.
///
/// # Safety
/// With no element buffer bound, `indices` is readable for `count`
/// indices of `type_`, as GLES requires of the caller.
pub unsafe fn draw_elements(g: &mut impl Gpu, mode: GLenum, count: GLsizei, type_: GLenum, indices: *const core::ffi::c_void) {
    // SAFETY: as the contract says.
    unsafe { elements(g, "glDrawElements", mode, count, type_, indices, None) }
}

/// `glDrawElementsInstanced` (ES 3.0.6 §2.9.3), as `draw_elements`; an
/// ES 2.0 context refuses it with `GL_INVALID_OPERATION`.
///
/// # Safety
/// As `draw_elements`.
pub unsafe fn draw_elements_instanced(
    g: &mut impl Gpu,
    mode: GLenum,
    count: GLsizei,
    type_: GLenum,
    indices: *const core::ffi::c_void,
    instances: GLsizei,
) {
    if with_context(g, |c, _| require_es3(c)) == Some(true) {
        // SAFETY: as the contract says.
        unsafe { elements(g, "glDrawElementsInstanced", mode, count, type_, indices, Some(instances)) }
    }
}

/// `glDrawRangeElements` (ES 3.0.6 §2.9.3): `glDrawElements` with the
/// promise that every index is in `[start, end]`. The promise is only a
/// hint (indices outside it are not an error), and the driver scans the
/// indices for their range anyway, so it is checked (`end < start` is
/// `GL_INVALID_VALUE`) and not used. An ES 2.0 context refuses it with
/// `GL_INVALID_OPERATION`.
///
/// # Safety
/// As `draw_elements`.
pub unsafe fn draw_range_elements(
    g: &mut impl Gpu,
    mode: GLenum,
    start: GLuint,
    end: GLuint,
    count: GLsizei,
    type_: GLenum,
    indices: *const core::ffi::c_void,
) {
    let checked = with_context(g, |c, _| {
        if !require_es3(c) {
            return false;
        }
        if end < start {
            c.gl.set_error(GL_INVALID_VALUE);
            return false;
        }
        true
    });
    if checked == Some(true) {
        // SAFETY: as the contract says.
        unsafe { elements(g, "glDrawRangeElements", mode, count, type_, indices, None) }
    }
}

/// # Safety
/// As `draw_elements`.
unsafe fn elements(
    g: &mut impl Gpu,
    call: &'static str,
    mode: GLenum,
    count: GLsizei,
    type_: GLenum,
    indices: *const core::ffi::c_void,
    instances: Option<GLsizei>,
) {
    let plan = with_context(g, |c, dev| {
        // ES 3.0 makes `GL_UNSIGNED_INT` indices core (§2.9.3).
        let es3_uint = type_ == GL_UNSIGNED_INT && c.gl.api() == state::Api::Es3;
        if draw::MODES.contains(&mode) && !draw::INDEX_TYPES.contains(&type_) && !es3_uint {
            c.gl.set_error(GL_INVALID_ENUM);
            return None;
        }
        match check_draw(c, call, mode, count, instances.unwrap_or(1), true) {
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
        let instances = instances.map(|n| n as u32);
        Some(DrawPlan { mode, indexed: Some((type_, count as u32, source)), first: 0, count: count as u32, instances })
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
    // lock (`egl::window::reserve_present`).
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
                let restart = c.gl.primitive_restart();
                let Some((lo, hi)) = index_range(*type_, data, *count as usize, restart) else {
                    // The range check covered the indices, so every one is
                    // the restart value: no primitive has a vertex.
                    debug_assert!(restart);
                    return None;
                };
                if !restart && hi == u32::MAX {
                    if !c.gl.vertex_sent_mut().restart_reported {
                        c.gl.vertex_sent_mut().restart_reported = true;
                        crate::diag(format_args!(
                            "{call}: index 4294967295 is past GL_MAX_ELEMENT_INDEX; WebGL 2 always restarts at \
                             it, so with GL_PRIMITIVE_RESTART_FIXED_INDEX off the draw is skipped"
                        ));
                    }
                    return None;
                }
                (lo, hi)
            }
        };
        let reads = read_buffers(&c.gl);
        if !arrays_cover(c, call, hi, plan.instances())
            || !inputs_match(c, call)
            || !samplers_match(c, call)
            || !outputs_match(c, call)
            || !blend_supported(c, call)
            || !uniform_buffers_cover(c, call)
            || !super::feedback::sources_ok(&mut c.gl, call, &reads)
        {
            return None;
        }
        // Indices WebGL cannot read in place are staged now, before the
        // program, uniforms and arrays are queued, so a GL_OUT_OF_MEMORY
        // leaves nothing of the draw behind.
        if let Some((type_, count, source)) = &mut plan.indexed {
            let restart = c.gl.primitive_restart();
            if let Err(error) = stage_indices(c, dev, type_, *count, source, hi, restart) {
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
    match prepare_arrays(g, call, lo, hi - lo + 1, plan.instances()) {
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
        let (mode, instances) = (plan.mode, plan.instances);
        let draw_record = match plan.indexed {
            None => match instances {
                None => Command::Draw { mode, first: plan.first, count: plan.count },
                Some(instances) => Command::DrawInstanced { mode, first: plan.first, count: plan.count, instances },
            },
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
                match instances {
                    None => Command::DrawIndexed { mode, count, type_, buffer, offset },
                    Some(instances) => Command::DrawIndexedInstanced { mode, count, type_, buffer, offset, instances },
                }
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
                // GLES 2.0 §4.4.3: a texture sampled while it is an image
                // drawn to gives undefined results; WebGL 2 refuses
                // the draw. Skipped, with no GL error, and reported once
                // per context.
                if c.gl.first_feedback_report() {
                    crate::diag(format_args!(
                        "{call}: texture {texture} is sampled while it is an image drawn to (a feedback loop); \
                         the draw is skipped"
                    ));
                }
                return;
            }
        };
        for command in binds {
            c.push(dev, call, command);
        }
        // Each draw record's uniform buffer bindings serve it alone
        // (`UniformBufferBind`), so the second pass sends them again.
        let uniform_buffers = uniform_buffer_records(c);
        for &command in &uniform_buffers {
            c.push(dev, call, command);
        }
        // While transform feedback captures, the first pass is the
        // capture. WebGL 2 refuses it while an array of the bound vertex
        // array holds a buffer it writes, which no array the draw reads
        // does (`feedback::sources_ok`), so the others are let go of.
        let discard = c.gl.rasterizer_discard();
        let capture = super::feedback::plan(&c.gl, mode, plan.first, plan.count, instances.unwrap_or(1), discard);
        if let Some((f, _)) = &capture {
            let written: Vec<u32> = f.ranges[..f.points()].iter().map(|r| r.buffer).collect();
            for index in c.gl.vertex_sent_mut().detach(&written) {
                c.push(dev, call, Command::AttribDetach { index });
            }
        }
        c.push(dev, call, capture.as_ref().map_or(draw_record, |(f, _)| Command::FeedbackDraw(*f)));
        if let Some((f, keys)) = &capture {
            super::feedback::captured(&mut c.gl, f, keys);
        }
        // F10: the second pass, the same vertices under the other face's
        // stencil state (`State::draw_state`), drawn and not captured;
        // with the rasterizer discarding, there is nothing to draw.
        if let Some(second) = passes.second.filter(|_| !(capture.is_some() && discard)) {
            if let Some(draw_state) = c.gl.sync_draw_state(second) {
                c.push(dev, call, draw_state);
            }
            for &command in &uniform_buffers {
                c.push(dev, call, command);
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
///   ES 3.0.6 §2.9.1 `PRIMITIVE_RESTART_FIXED_INDEX`), where GLES 2.0, and
///   ES 3.0 with `restart` off, draw it as a vertex. The wider type's
///   largest value never occurs. With `restart` on, the indices mean what
///   WebGL 2 reads, and pass as they are.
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
    restart: bool,
) -> Result<(), GLenum> {
    let size = draw::index_size(*type_).expect("checked") as usize;
    let widen = !restart && (size < 4 && hi == restart_index(size));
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
