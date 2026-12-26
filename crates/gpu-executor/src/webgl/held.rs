//! What the one WebGL 2 context holds, and the calls that change it.
//!
//! Every kgpu context shares the GL context, so a binding one context's call
//! made is still in place when another's runs. Each call binds what it needs
//! through `Held`, which compares with what GL actually holds, never with
//! what a kgpu context last asked for. Deleting an object GL holds unbinds
//! it, as WebGL 2 does for the current context (ES 3.0.6 §2.10.1, §3.8.14,
//! §4.4.1); an element buffer binding is vertex array object state, kept per
//! vertex array object. Object numbers are used again after a deletion, so a
//! deleted object's number is dropped from every binding recorded here.

use alloc::vec::Vec;

use super::consts::*;
use super::gl;
use super::table::Table;

/// GL_MAX_VERTEX_ATTRIBS as the guest driver reports it.
pub const ATTRIBS: usize = 16;

/// How a generic attribute's current value was set, which picks the call that
/// sets it again. WebGL 2 refuses a draw whose current value's kind differs
/// from the shader input's; the guest driver skips such draws, so the kind
/// only needs carrying.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Float,
    Int,
    Uint,
    /// In `Held`: not known to be what GL holds.
    Unknown,
}

/// The generic attributes' current values, four words each.
#[derive(Clone, PartialEq, Eq)]
pub struct Current {
    pub values: [[u32; 4]; ATTRIBS],
    pub kinds: [ValueKind; ATTRIBS],
}

impl Current {
    /// GL's initial values: (0, 0, 0, 1).
    pub const INITIAL: Current =
        Current { values: [[0, 0, 0, 0x3f80_0000]; ATTRIBS], kinds: [ValueKind::Float; ATTRIBS] };
}

/// The words of the fixed-function state a draw applies (`Context::fixed_words`).
pub const FIXED_WORDS: usize = 14 + kgpu_stream::draw::STATE_WORDS;

pub struct Held {
    /// The framebuffer GL holds whenever no kgpu target is bound: an object
    /// with no attachments, so incomplete.
    ///
    /// WHY not null: null is the default framebuffer, which the presenter
    /// draws each frame into, and all kgpu contexts share it. A bind WebGL
    /// refuses leaves the previous binding, so if that were null a refused
    /// guest bind would let the run draw into, or read back, the display.
    /// With this bound instead, any clear, draw, read or copy the run makes
    /// after a refused bind fails with INVALID_FRAMEBUFFER_OPERATION, which
    /// the run's check reports, and touches nothing. Only `present` binds
    /// null, and binds this again before it returns.
    ///
    /// It stays incomplete only while nothing attaches to it, and stays bound
    /// only while this record matches GL. So a refused framebuffer bind binds
    /// it and records that (`bind_framebuffer`), an attach after a refused
    /// bind is skipped, deleting any framebuffer binds it again, and a failed
    /// check replaces it (`forget`), so no attachment a refused call made can
    /// reach another context's run.
    pub sentinel: u32,
    pub program: u32,
    pub vertex_array: u32,
    draw_framebuffer: u32,
    read_framebuffer: u32,
    renderbuffer: u32,
    /// The buffer at each target but ELEMENT_ARRAY_BUFFER.
    buffers: Vec<(u32, u32)>,
    /// Each vertex array object's ELEMENT_ARRAY_BUFFER binding.
    elements: Table<u32>,
    active_unit: u32,
    /// Each unit's bindings, by the target's index in `TEXTURE_TARGETS`.
    textures: Vec<[u32; 4]>,
    /// Each unit's sampler object, the guest's or a sibling's.
    samplers: Vec<u32>,
    /// The uniform buffer binding points a buffer is bound at, which the
    /// executor unbinds after each draw.
    uniform_points: Vec<u32>,
    /// The fixed-function state the last draw applied; none once a clear or
    /// blit has changed part of it.
    pub fixed: Option<[u32; FIXED_WORDS]>,
    /// The current values GL holds. A value is `Unknown` where a draw read the
    /// attribute's array: it is then set again before it is next read,
    /// whatever the platform keeps.
    current: Current,
    /// The vertex array object bound while an element twin is bound or
    /// filled, so no context's vertex array state changes.
    pub upload_vertex_array: u32,
}

impl Held {
    pub const fn new() -> Self {
        Held {
            sentinel: 0,
            program: 0,
            vertex_array: 0,
            draw_framebuffer: 0,
            read_framebuffer: 0,
            renderbuffer: 0,
            buffers: Vec::new(),
            elements: Table::new(),
            active_unit: 0,
            textures: Vec::new(),
            samplers: Vec::new(),
            uniform_points: Vec::new(),
            fixed: None,
            current: Current::INITIAL,
            upload_vertex_array: 0,
        }
    }

    pub fn open(&mut self) {
        self.sentinel = gl::createFramebuffer();
        gl::bindFramebuffer(FRAMEBUFFER, self.sentinel);
        (self.draw_framebuffer, self.read_framebuffer) = (self.sentinel, self.sentinel);
    }

    pub fn use_program(&mut self, program: u32) {
        if self.program != program {
            gl::useProgram(program);
            self.program = program;
        }
    }

    pub fn bind_vertex_array(&mut self, vertex_array: u32) {
        if self.vertex_array != vertex_array {
            gl::bindVertexArray(vertex_array);
            self.vertex_array = vertex_array;
        }
    }

    /// Bind the upload vertex array object, creating it the first time.
    pub fn bind_upload_vertex_array(&mut self) -> Result<(), i32> {
        if self.upload_vertex_array == 0 {
            self.upload_vertex_array = gl::createVertexArray();
        }
        if self.upload_vertex_array == 0 {
            return Err(ENOMEM);
        }
        self.bind_vertex_array(self.upload_vertex_array);
        Ok(())
    }

    /// Bind `framebuffer` at `target`, and answer whether GL holds it. WebGL
    /// refuses a bind (INVALID_OPERATION, left for the run's check) and keeps
    /// the previous binding, which could be the run's other framebuffer, so
    /// this record would name a binding GL never made and later calls would
    /// skip their bind and reach that one. A refused bind therefore binds the
    /// sentinel and records it. The binding is read back from GL to tell:
    /// WebGL answers a framebuffer binding from its own state, with no
    /// renderer round trip, and binds happen only when the target changes.
    pub fn bind_framebuffer(&mut self, target: u32, framebuffer: u32) -> bool {
        let (draw, read) = (target != READ_FRAMEBUFFER, target != DRAW_FRAMEBUFFER);
        if (!draw || self.draw_framebuffer == framebuffer) && (!read || self.read_framebuffer == framebuffer) {
            return true;
        }
        gl::bindFramebuffer(target, framebuffer);
        let holds = |pname| gl::framebufferIsBound(pname, framebuffer) != 0;
        let bound = framebuffer == self.sentinel
            || ((!draw || holds(DRAW_FRAMEBUFFER_BINDING)) && (!read || holds(READ_FRAMEBUFFER_BINDING)));
        let now = if bound { framebuffer } else { self.sentinel };
        if !bound {
            gl::bindFramebuffer(target, self.sentinel);
        }
        if draw {
            self.draw_framebuffer = now;
        }
        if read {
            self.read_framebuffer = now;
        }
        bound
    }

    pub fn bind_sentinel(&mut self) {
        self.bind_framebuffer(FRAMEBUFFER, self.sentinel);
    }

    /// Whether GL holds `framebuffer` at `target` (READ_ or DRAW_FRAMEBUFFER).
    pub fn holds_framebuffer(&self, target: u32, framebuffer: u32) -> bool {
        framebuffer != 0
            && framebuffer == if target == READ_FRAMEBUFFER { self.read_framebuffer } else { self.draw_framebuffer }
    }

    pub fn bind_renderbuffer(&mut self, renderbuffer: u32) {
        if self.renderbuffer != renderbuffer {
            gl::bindRenderbuffer(RENDERBUFFER, renderbuffer);
            self.renderbuffer = renderbuffer;
        }
    }

    /// Bind `buffer` at `target`; an element binding goes to the vertex array
    /// object GL holds now.
    pub fn bind_buffer(&mut self, target: u32, buffer: u32) {
        if target == ELEMENT_ARRAY_BUFFER {
            if self.elements.get(self.vertex_array).is_some_and(|&was| was == buffer) {
                return;
            }
            self.elements.insert(self.vertex_array, buffer);
        } else if core::mem::replace(self.buffer_slot(target), buffer) == buffer {
            return;
        }
        gl::bindBuffer(target, buffer);
    }

    fn buffer_slot(&mut self, target: u32) -> &mut u32 {
        let at = self.buffers.iter().position(|b| b.0 == target).unwrap_or_else(|| {
            self.buffers.push((target, 0));
            self.buffers.len() - 1
        });
        &mut self.buffers[at].1
    }

    /// Unbind every buffer bound at a target but ELEMENT_ARRAY_BUFFER.
    pub fn unbind_buffers(&mut self) {
        for (target, buffer) in &mut self.buffers {
            if core::mem::take(buffer) != 0 {
                gl::bindBuffer(*target, 0);
            }
        }
    }

    /// Whether vertex array object `vertex_array` holds element buffer `buffer`.
    pub fn holds_elements(&self, vertex_array: u32, buffer: u32) -> bool {
        self.elements.get(vertex_array) == Some(&buffer)
    }

    /// Bind `size` bytes at `offset` of `buffer` at uniform buffer point
    /// `index`, or nothing (0). A range bind binds the generic target too.
    pub fn bind_uniform_point(&mut self, index: u32, buffer: u32, offset: u32, size: u32) {
        if buffer == 0 {
            let Some(at) = self.uniform_points.iter().position(|&point| point == index) else { return };
            self.uniform_points.remove(at);
            gl::bindBufferBase(UNIFORM_BUFFER, index, 0);
        } else {
            gl::bindBufferRange(UNIFORM_BUFFER, index, buffer, offset, size);
            if !self.uniform_points.contains(&index) {
                self.uniform_points.push(index);
            }
        }
        *self.buffer_slot(UNIFORM_BUFFER) = buffer;
    }

    pub fn active_texture(&mut self, unit: u32) {
        if self.active_unit != unit {
            gl::activeTexture(TEXTURE0 + unit);
            self.active_unit = unit;
        }
    }

    /// Bind `texture` to `target` of the active unit.
    pub fn bind_texture(&mut self, target: u32, texture: u32) {
        let unit = self.active_unit as usize;
        if self.textures.len() <= unit {
            self.textures.resize(unit + 1, [0; 4]);
        }
        let Some(target_index) = TEXTURE_TARGETS.iter().position(|&t| t == target) else { return };
        let was = &mut self.textures[unit][target_index];
        if *was != texture {
            *was = texture;
            gl::bindTexture(target, texture);
        }
    }

    pub fn bind_sampler(&mut self, unit: u32, sampler: u32) {
        let at = unit as usize;
        if self.samplers.len() <= at {
            self.samplers.resize(at + 1, 0);
        }
        if self.samplers[at] != sampler {
            self.samplers[at] = sampler;
            gl::bindSampler(unit, sampler);
        }
    }

    /// Make current value `index` be `value` of `kind`, unless GL already holds
    /// those bits as that kind.
    pub fn vertex_attrib(&mut self, index: usize, kind: ValueKind, value: [u32; 4]) {
        if self.current.kinds[index] == kind && self.current.values[index] == value {
            return;
        }
        let i = index as u32;
        let [x, y, z, w] = value;
        match kind {
            ValueKind::Int => gl::vertexAttribI4i(i, x as i32, y as i32, z as i32, w as i32),
            ValueKind::Uint => gl::vertexAttribI4ui(i, x, y, z, w),
            _ => {
                let f = f32::from_bits;
                gl::vertexAttrib4f(i, f(x), f(y), f(z), f(w));
            }
        }
        self.current.values[index] = value;
        self.current.kinds[index] = kind;
    }

    /// Make every current value the context's.
    pub fn vertex_attribs(&mut self, current: &Current) {
        if self.current != *current {
            for i in 0..ATTRIBS {
                self.vertex_attrib(i, current.kinds[i], current.values[i]);
            }
        }
    }

    /// A draw read the arrays of `enabled`, by bit.
    pub fn arrays_read(&mut self, enabled: u32) {
        for (i, kind) in self.current.kinds.iter_mut().enumerate() {
            if enabled & (1 << i) != 0 {
                *kind = ValueKind::Unknown;
            }
        }
    }

    pub fn delete_buffer(&mut self, buffer: u32) {
        gl::deleteBuffer(buffer);
        self.buffers.retain(|b| b.1 != buffer);
        self.elements.retain(|_, &b| b != buffer);
    }

    pub fn delete_texture(&mut self, texture: u32) {
        gl::deleteTexture(texture);
        for bound in self.textures.iter_mut().flatten().filter(|t| **t == texture) {
            *bound = 0;
        }
    }

    /// Deleting a bound framebuffer binds the default one (ES 3.0.6 §4.4.1):
    /// bind the sentinel again instead. Always, not only where this record
    /// names it: GL may hold a framebuffer it does not name, and one bind per
    /// deletion costs little.
    pub fn delete_framebuffer(&mut self, framebuffer: u32) {
        gl::deleteFramebuffer(framebuffer);
        gl::bindFramebuffer(FRAMEBUFFER, self.sentinel);
        (self.draw_framebuffer, self.read_framebuffer) = (self.sentinel, self.sentinel);
    }

    /// Deleting a sampler unbinds it from every unit (ES 3.0.6 §3.8.2).
    pub fn delete_sampler(&mut self, sampler: u32) {
        gl::deleteSampler(sampler);
        for bound in self.samplers.iter_mut().filter(|s| **s == sampler) {
            *bound = 0;
        }
    }

    pub fn delete_renderbuffer(&mut self, renderbuffer: u32) {
        gl::deleteRenderbuffer(renderbuffer);
        if self.renderbuffer == renderbuffer {
            self.renderbuffer = 0;
        }
    }

    pub fn delete_vertex_array(&mut self, vertex_array: u32) {
        gl::deleteVertexArray(vertex_array);
        self.elements.remove(vertex_array);
        if self.vertex_array == vertex_array {
            self.vertex_array = 0;
        }
    }

    pub fn delete_program(&mut self, program: u32) {
        // A program GL holds stays installed until another is; none is.
        if self.program == program {
            self.use_program(0);
        }
        gl::deleteProgram(program);
    }

    /// Unbind everything this record names. Binding null is never refused, so
    /// a point recorded as null holds nothing, and an object recorded may be
    /// one a refused bind never made.
    pub fn unbind_all(&mut self) {
        if self.program != 0 {
            gl::useProgram(0);
        }
        // An element binding is vertex array object state. The upload object's
        // is unbound with it bound: left bound, a later context's refused
        // element bind would let its store land in this context's buffer. The
        // default object's is unbound with it.
        let upload = self.upload_vertex_array;
        if upload != 0 && self.elements.remove(upload).unwrap_or(0) != 0 {
            gl::bindVertexArray(upload);
            gl::bindBuffer(ELEMENT_ARRAY_BUFFER, 0);
            gl::bindVertexArray(0);
        } else if self.vertex_array != 0 {
            gl::bindVertexArray(0);
        }
        if self.elements.remove(0).unwrap_or(0) != 0 {
            gl::bindBuffer(ELEMENT_ARRAY_BUFFER, 0);
        }
        // Binding nothing at an indexed point also binds nothing at the generic
        // UNIFORM_BUFFER target.
        if !self.uniform_points.is_empty() {
            for point in core::mem::take(&mut self.uniform_points) {
                gl::bindBufferBase(UNIFORM_BUFFER, point, 0);
            }
            *self.buffer_slot(UNIFORM_BUFFER) = 0;
        }
        self.unbind_buffers();
        let mut units = false;
        for (unit, targets) in self.textures.iter_mut().enumerate() {
            for (bound, target) in targets.iter_mut().zip(TEXTURE_TARGETS) {
                if core::mem::take(bound) != 0 {
                    gl::activeTexture(TEXTURE0 + unit as u32);
                    gl::bindTexture(target, 0);
                    units = true;
                }
            }
        }
        if units || self.active_unit != 0 {
            gl::activeTexture(TEXTURE0);
        }
        for (unit, sampler) in self.samplers.iter_mut().enumerate() {
            if core::mem::take(sampler) != 0 {
                gl::bindSampler(unit as u32, 0);
            }
        }
        if self.draw_framebuffer != self.sentinel || self.read_framebuffer != self.sentinel {
            gl::bindFramebuffer(FRAMEBUFFER, self.sentinel);
        }
        if self.renderbuffer != 0 {
            gl::bindRenderbuffer(RENDERBUFFER, 0);
        }
        (self.program, self.vertex_array, self.renderbuffer, self.active_unit) = (0, 0, 0, 0);
        (self.draw_framebuffer, self.read_framebuffer) = (self.sentinel, self.sentinel);
    }

    /// After a failed check: a refused fixed-function call or current-value set
    /// leaves this record naming state GL never took, so the next draw applies
    /// all of it again. A fresh sentinel goes with it: whatever a refused call
    /// of the run attached to the old one is gone, so the one the next run
    /// meets is incomplete. The new one is bound before the old is deleted, so
    /// GL never holds the default framebuffer.
    pub fn forget(&mut self) {
        self.fixed = None;
        self.current.kinds = [ValueKind::Unknown; ATTRIBS];
        let fresh = gl::createFramebuffer();
        if fresh != 0 {
            gl::bindFramebuffer(FRAMEBUFFER, fresh);
            gl::deleteFramebuffer(self.sentinel);
            self.sentinel = fresh;
        } else {
            // No new object (a lost renderer): bind the old one again, which a
            // lost context makes inert anyway.
            gl::bindFramebuffer(FRAMEBUFFER, self.sentinel);
        }
        (self.draw_framebuffer, self.read_framebuffer) = (self.sentinel, self.sentinel);
    }
}

/// `enable` or `disable`.
pub fn switch(cap: u32, on: bool) {
    if on { gl::enable(cap) } else { gl::disable(cap) }
}
