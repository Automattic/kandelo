//! What a draw sends before its draw record (slice 4b): the vertex arrays
//! WebGL 2 cannot read in place, copied into staging buffers, and the
//! executor's vertex array state brought to the GL state, only where it
//! differs.
//!
//! Ownership: the GL vertex array state is `State`'s (tables 6.2 and
//! 6.16), one entry per generic attribute location, so two attributes a
//! program aliases to one location share it (§2.10.4, slice 4b F3). This
//! module owns the lowering of that state to the executor and what the
//! executor's state holds (`VertexSent`). The draw calls themselves are
//! slice 4b Task 5's; they call `prepare_arrays` (which reads back the
//! buffers staging needs, then calls `stage_vertex_range` and
//! `sync_vertex_arrays`), then encode the draw.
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
//! read in place and staged ones share the draw's vertex numbering. The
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
use kgpu_stream::{AttribPointer, buf, vtx};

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

/// The executor's vertex array state, and each location's staging buffer
/// (executor name, store size) once it has one.
#[derive(Debug)]
pub struct VertexSent {
    attribs: [SentAttrib; MAX_VERTEX_ATTRIBS],
    staging: [Option<(u32, u32)>; MAX_VERTEX_ATTRIBS],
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
        Self { attribs: [attrib; MAX_VERTEX_ATTRIBS], staging: [None; MAX_VERTEX_ATTRIBS] }
    }
}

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
            let store = Command::BufferData { buffer: exec, size: need, usage: buf::STREAM_DRAW, src: buf::NO_SOURCE, target: buf::ARRAY_BUFFER };
            self.push(dev, call, store);
        }
        self.gl.vertex_sent_mut().staging[s.location] = Some((exec, size.max(need)));
        let offset = s.offset;
        self.push_upload(dev, call, |src| Command::BufferSubData { buffer: exec, offset, size: len, src }, s.bytes);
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
