//! A context's OpenGL ES 2.0 state: GLES 2.0.25 tables 6.2-6.24, except
//! the contents of objects (buffers, textures, renderbuffers, framebuffers,
//! shaders and programs), and the queries over it (§6.1).
//!
//! Ownership: `State` is the GL state the model answers every query from,
//! without a kgpu call, and the executor state it has already encoded, so
//! a change is encoded once and only when it differs. It lives in the EGL
//! context (`egl::Context::gl`), so GL errors and state are per context.
//!
//! What is encoded: the viewport and clear color (`sync`), and the state a
//! clear obeys (scissor, write masks, dither, clear depth and stencil),
//! which `sync_clear_state` encodes as one `SetState` record before a
//! clear that follows a change. State that only affects draws (blending,
//! depth and stencil tests, culling, polygon offset, sample coverage,
//! line width, depth range) is encoded by each draw as one `DrawState`
//! when any of it differs (`draw_state`, `sync_draw_state`), and the
//! texture units the program samples as `TextureBind`s (`sync_samplers`). The vertex arrays are encoded at
//! draw time by `draw`, which also lowers the arrays WebGL 2 refuses
//! (client memory, `GL_FIXED`, and strides and offsets outside WebGL's
//! rules). Blend factors that combine a constant color with a constant
//! alpha in the RGB pair, which WebGL 2 refuses, are lowered here: the
//! constant source factor is folded into the fragment shader's output
//! (ruling F12, `blend_fold`).
//!
//! Vertex array objects (ES 3.0.6 §2.10) are driver state only: the
//! executor has one vertex array state, which `draw` brings to whatever
//! the GL state is at each draw, so binding a vertex array object encodes
//! nothing. `attribs` and `element_array_buffer` are the bound object's
//! state, live, so every reader sees the bound object without a lookup;
//! the objects not bound are kept whole in `vertex_arrays`, the default
//! object (0) too while another is bound. The current generic attribute
//! values are context state (ES 3.0.6 Table 6.3), not the object's, so a
//! bind keeps them. An ES 2.0 context only ever has the default object.
//!
//! A deleted buffer that a vertex array object not bound still holds
//! lives on as an orphan (ES 3.0.6 Appendix D.1.2), which that object
//! keeps drawing from: it stays in `buffers` under its key, which no
//! name-facing path treats as a buffer (`orphan_buffers`). The object's
//! bindings still report the name it was deleted under, as a binding to
//! a deleted object reports it in an unbound container. Once no object
//! holds it, its executor buffers are destroyed (`release_orphan_buffers`).
//!
//! Object names are bound here. Binding an unused nonzero name creates
//! the object (§2.9, §3.7.13, §4.4.1, §4.4.3). Textures have their whole
//! model (`texture::Texture`), with the two default textures and the
//! names `glGenTextures` reserved, and so do buffers (`buffer::Buffer`)
//! with the names `glGenBuffers` reserved, renderbuffers and framebuffer
//! objects (`framebuffer`), with theirs. Completeness, the draw target's
//! size and bits, and the executor's view of the bound framebuffer are
//! computed here from those objects.

use super::buffer::Buffer;
use super::framebuffer::{
    Attachment, Color, ColorBuffers, ExecImage, Framebuffer, Image, Renderable, Renderbuffer,
};
use super::sampler::{Sampler, SamplerParams};
use super::texture::Texture;
use super::*;
use alloc::collections::{BTreeMap, BTreeSet};
use kgpu_stream::uni::{self, SampleKind};
use kgpu_stream::{DrawState, StateBlock, draw, fb, limits};

/// ES 3.0's general (non-indexed) buffer targets, each with its binding's
/// query (ES 3.0.6 §2.10.1, §6.2). The copy targets' bindings share
/// their targets' values.
pub(crate) const GENERAL_BUFFER_TARGETS: [(GLenum, GLenum); 6] = [
    (super::es3::GL_COPY_READ_BUFFER, super::es3::GL_COPY_READ_BUFFER_BINDING),
    (super::es3::GL_COPY_WRITE_BUFFER, super::es3::GL_COPY_WRITE_BUFFER_BINDING),
    (super::es3::GL_PIXEL_PACK_BUFFER, super::es3::GL_PIXEL_PACK_BUFFER_BINDING),
    (super::es3::GL_PIXEL_UNPACK_BUFFER, super::es3::GL_PIXEL_UNPACK_BUFFER_BINDING),
    (super::es3::GL_UNIFORM_BUFFER, super::es3::GL_UNIFORM_BUFFER_BINDING),
    (super::es3::GL_TRANSFORM_FEEDBACK_BUFFER, super::es3::GL_TRANSFORM_FEEDBACK_BUFFER_BINDING),
];

/// Every pname `glGetBooleanv`, `glGetIntegerv` and `glGetFloatv` answer:
/// the state tables' (§6.2, tables 6.2-6.24) with one of those Get
/// commands, and the IsEnabled capabilities, which §6.2 says they return
/// too. `GL_BLEND_COLOR` is set by `glBlendColor` (§4.1.6) and is in
/// `gl2.h`, though 2.0.25's tables omit it.
pub const PNAMES: &[GLenum] = &[
    // 6.2 Vertex array data.
    GL_ARRAY_BUFFER_BINDING,
    GL_ELEMENT_ARRAY_BUFFER_BINDING,
    // 6.4 Transformation.
    GL_VIEWPORT,
    GL_DEPTH_RANGE,
    // 6.5 Rasterization.
    GL_LINE_WIDTH,
    GL_CULL_FACE,
    GL_CULL_FACE_MODE,
    GL_FRONT_FACE,
    GL_POLYGON_OFFSET_FACTOR,
    GL_POLYGON_OFFSET_UNITS,
    GL_POLYGON_OFFSET_FILL,
    // 6.6 Multisampling.
    GL_SAMPLE_ALPHA_TO_COVERAGE,
    GL_SAMPLE_COVERAGE,
    GL_SAMPLE_COVERAGE_VALUE,
    GL_SAMPLE_COVERAGE_INVERT,
    // 6.7, 6.9 Textures.
    GL_TEXTURE_BINDING_2D,
    GL_TEXTURE_BINDING_CUBE_MAP,
    GL_ACTIVE_TEXTURE,
    // 6.10 Pixel operations.
    GL_SCISSOR_TEST,
    GL_SCISSOR_BOX,
    GL_STENCIL_TEST,
    GL_STENCIL_FUNC,
    GL_STENCIL_VALUE_MASK,
    GL_STENCIL_REF,
    GL_STENCIL_FAIL,
    GL_STENCIL_PASS_DEPTH_FAIL,
    GL_STENCIL_PASS_DEPTH_PASS,
    GL_STENCIL_BACK_FUNC,
    GL_STENCIL_BACK_VALUE_MASK,
    GL_STENCIL_BACK_REF,
    GL_STENCIL_BACK_FAIL,
    GL_STENCIL_BACK_PASS_DEPTH_FAIL,
    GL_STENCIL_BACK_PASS_DEPTH_PASS,
    GL_DEPTH_TEST,
    GL_DEPTH_FUNC,
    // 6.11 Pixel operations (cont.).
    GL_BLEND,
    GL_BLEND_SRC_RGB,
    GL_BLEND_SRC_ALPHA,
    GL_BLEND_DST_RGB,
    GL_BLEND_DST_ALPHA,
    GL_BLEND_EQUATION_RGB,
    GL_BLEND_EQUATION_ALPHA,
    GL_BLEND_COLOR,
    GL_DITHER,
    // 6.12 Framebuffer control.
    GL_COLOR_WRITEMASK,
    GL_DEPTH_WRITEMASK,
    GL_STENCIL_WRITEMASK,
    GL_STENCIL_BACK_WRITEMASK,
    GL_COLOR_CLEAR_VALUE,
    GL_DEPTH_CLEAR_VALUE,
    GL_STENCIL_CLEAR_VALUE,
    // 6.13 Pixels.
    GL_UNPACK_ALIGNMENT,
    GL_PACK_ALIGNMENT,
    // 6.15 Program object state.
    GL_CURRENT_PROGRAM,
    // 6.17 Hints.
    GL_GENERATE_MIPMAP_HINT,
    GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES,
    // 6.18-6.20 Implementation-dependent values.
    GL_SUBPIXEL_BITS,
    GL_MAX_TEXTURE_SIZE,
    GL_MAX_CUBE_MAP_TEXTURE_SIZE,
    GL_MAX_VIEWPORT_DIMS,
    GL_ALIASED_POINT_SIZE_RANGE,
    GL_ALIASED_LINE_WIDTH_RANGE,
    GL_SAMPLE_BUFFERS,
    GL_SAMPLES,
    GL_COMPRESSED_TEXTURE_FORMATS,
    GL_NUM_COMPRESSED_TEXTURE_FORMATS,
    GL_SHADER_BINARY_FORMATS,
    GL_NUM_SHADER_BINARY_FORMATS,
    GL_SHADER_COMPILER,
    GL_MAX_VERTEX_ATTRIBS,
    GL_MAX_VERTEX_UNIFORM_VECTORS,
    GL_MAX_VARYING_VECTORS,
    GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS,
    GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS,
    GL_MAX_TEXTURE_IMAGE_UNITS,
    GL_MAX_FRAGMENT_UNIFORM_VECTORS,
    GL_MAX_RENDERBUFFER_SIZE,
    // 6.21 Implementation-dependent pixel depths.
    GL_RED_BITS,
    GL_GREEN_BITS,
    GL_BLUE_BITS,
    GL_ALPHA_BITS,
    GL_DEPTH_BITS,
    GL_STENCIL_BITS,
    GL_IMPLEMENTATION_COLOR_READ_TYPE,
    GL_IMPLEMENTATION_COLOR_READ_FORMAT,
    // 6.23, 6.24 Renderbuffer and framebuffer bindings.
    GL_RENDERBUFFER_BINDING,
    GL_FRAMEBUFFER_BINDING,
];

/// The largest viewport (and surface) dimension: what every WebGL 2
/// implementation can allocate, and the executor's `MAX_SURFACE_DIM`.
pub const MAX_VIEWPORT_DIM: i32 = limits::MAX_VIEWPORT_DIM;
pub const MAX_VERTEX_ATTRIBS: usize = limits::MAX_VERTEX_ATTRIBS as usize;
/// ES 3.0's `MAX_ELEMENT_INDEX` (Table 6.31), the largest index a draw
/// may name: one below `GL_UNSIGNED_INT`'s restart value, which WebGL 2
/// always restarts at, so a context with primitive restart off cannot draw
/// it as a vertex. Every smaller index reaches the renderer unchanged and
/// is bounded by the arrays, not by a renderer limit, so no renderer
/// requirement backs it. Chromium and WebKit report the same value.
pub const MAX_ELEMENT_INDEX: u32 = u32::MAX - 1;
/// `MAX_ELEMENTS_VERTICES` and `MAX_ELEMENTS_INDICES`: the counts
/// `glDrawRangeElements` is recommended to stay within (ES 3.0.6 §2.9.3),
/// a performance hint with no minimum. These are the smallest any
/// supported engine reports (Firefox), so the hint holds on each.
pub const MAX_ELEMENTS_VERTICES: i32 = 1_048_575;
pub const MAX_ELEMENTS_INDICES: i32 = 150_000;
/// Texture units: `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`.
pub const TEXTURE_UNITS: usize = limits::MAX_COMBINED_TEXTURE_IMAGE_UNITS as usize;
/// ES 3.0's indexed uniform buffer binding points:
/// `GL_MAX_UNIFORM_BUFFER_BINDINGS`.
pub const UNIFORM_BUFFER_BINDINGS: usize = limits::MAX_UNIFORM_BUFFER_BINDINGS as usize;
/// The transform feedback buffer binding points:
/// `GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS` (ES 3.0.6 §2.15.2).
pub const FEEDBACK_BUFFER_BINDINGS: usize = limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS as usize;
/// Report bits for `Gl::first_report`: a glClearBuffer* value of
/// another kind than its color buffer's.
pub const REPORT_CLEAR_KIND: u32 = 1 << 29;
/// A fragment output of another kind than its draw buffer's.
pub const REPORT_OUTPUT_KIND: u32 = 1 << 28;
/// Blending into a 32-bit float color buffer.
pub const REPORT_FLOAT_BLEND: u32 = 1 << 27;
/// A draw whose uniform block reads a buffer range short of its data.
pub const REPORT_UNIFORM_BUFFER: u32 = 1 << 26;

/// `GL_MAX_DRAW_BUFFERS`: the fragment colors a framebuffer's draw
/// buffers select for (ES 3.0.6 §4.2.1).
pub const DRAW_BUFFERS: usize = limits::MAX_DRAW_BUFFERS as usize;
/// `GL_MAX_COLOR_ATTACHMENTS`: the `GL_COLOR_ATTACHMENTi` values draw and
/// read buffers may name (ES 3.0.6 Table 4.3).
pub const COLOR_ATTACHMENTS: usize = limits::MAX_COLOR_ATTACHMENTS as usize;

/// One indexed buffer binding point (ES 3.0.6 §2.10.1.1): the buffer, 0
/// for none, and the range `glBindBufferRange` gave. `glBindBufferBase`
/// and no buffer leave the range 0, 0, which the queries answer (§6.1.9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexedBinding {
    pub buffer: GLuint,
    pub start: i64,
    pub size: i64,
}

/// The executor's state for a new kgpu context (plan ruling S6; the WebGL 2
/// backend starts each context there): viewport 0,0,0,0, clear color
/// 0,0,0,0, and `CLEAR_STATE_AT_CREATE`.
const EXECUTOR_VIEWPORT: [i32; 4] = [0; 4];
const EXECUTOR_CLEAR_COLOR: [f32; 4] = [0.0; 4];

/// The state a clear obeys, as `kgpu_stream::StateBlock` carries it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClearState {
    scissor_box: [i32; 4],
    scissor_test: bool,
    dither: bool,
    color_mask: [bool; 4],
    depth_mask: bool,
    stencil_mask: [u32; 2],
    clear_depth: f32,
    clear_stencil: i32,
}

/// A new context's clear state in the executor (`kgpu_stream::StateBlock`):
/// GL's initial values, with the scissor box at 0,0,0,0.
const CLEAR_STATE_AT_CREATE: ClearState = ClearState {
    scissor_box: [0; 4],
    scissor_test: false,
    dither: true,
    color_mask: [true; 4],
    depth_mask: true,
    stencil_mask: [u32::MAX; 2],
    clear_depth: 1.0,
    clear_stencil: 0,
};

/// The most values one pname has: `GL_COMPRESSED_TEXTURE_FORMATS`' ten in
/// an ES 3.0 context (`etc::FORMATS`).
pub const MAX_VALUES: usize = 10;

/// A queried state value before §6.1.2 converts it to the type asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    /// `n` integers or enums.
    Ints { n: usize, v: [i32; MAX_VALUES] },
    /// A Z+ value that can exceed `i32`: a stencil mask, or an object
    /// name. GetIntegerv clamps it to `i32::MAX` (§6.1.2).
    Uint(u32),
    /// `n` floats, rounded to the nearest integer for GetIntegerv.
    Floats { n: usize, v: [f32; MAX_VALUES] },
    /// `n` color components, depth range values or a depth clear value,
    /// which GetIntegerv converts by Table 4.4's INT rule.
    Normalized { n: usize, v: [f32; MAX_VALUES] },
    Bools { n: usize, v: [bool; MAX_VALUES] },
}

impl Value {
    pub(crate) fn int(v: i32) -> Self {
        Value::ints([v])
    }

    fn enumerant(v: GLenum) -> Self {
        Value::int(v as i32)
    }

    fn ints<const N: usize>(values: [i32; N]) -> Self {
        let mut v = [0; MAX_VALUES];
        v[..N].copy_from_slice(&values);
        Value::Ints { n: N, v }
    }

    pub(crate) fn float(v: f32) -> Self {
        Value::float_array([v])
    }

    fn float_array<const N: usize>(values: [f32; N]) -> Self {
        let mut v = [0.0; MAX_VALUES];
        v[..N].copy_from_slice(&values);
        Value::Floats { n: N, v }
    }

    fn normalized<const N: usize>(values: [f32; N]) -> Self {
        let mut v = [0.0; MAX_VALUES];
        v[..N].copy_from_slice(&values);
        Value::Normalized { n: N, v }
    }

    fn bool(b: bool) -> Self {
        Value::bools([b])
    }

    fn bools<const N: usize>(values: [bool; N]) -> Self {
        let mut v = [false; MAX_VALUES];
        v[..N].copy_from_slice(&values);
        Value::Bools { n: N, v }
    }

    /// `glGetIntegerv` (§6.1.2): a boolean is 1 or 0, a float is rounded to
    /// the nearest integer except the normalized kinds, which follow
    /// Table 4.4's INT entry, and a value too large is the nearest one an
    /// integer can hold.
    pub fn integers(&self) -> ([i32; MAX_VALUES], usize) {
        match *self {
            Value::Ints { n, v } => (v, n),
            Value::Uint(u) => one(u.min(i32::MAX as u32) as i32, 0),
            Value::Floats { n, v } => (v.map(round_to_int), n),
            Value::Normalized { n, v } => (v.map(color_to_int), n),
            Value::Bools { n, v } => (v.map(i32::from), n),
        }
    }

    /// `glGetInteger64v` (ES 3.0.6 §6.1.2): as `integers`, except that a
    /// value past `i32` (`Uint`, a rounded float) keeps its magnitude.
    pub fn integers64(&self) -> ([i64; MAX_VALUES], usize) {
        match *self {
            Value::Uint(u) => one(i64::from(u), 0),
            Value::Floats { n, v } => (v.map(round_to_int64), n),
            _ => {
                let (v, n) = self.integers();
                (v.map(i64::from), n)
            }
        }
    }

    /// `glGetFloatv` (§6.1.2): an integer is coerced to floating point, a
    /// boolean is 1.0 or 0.0.
    pub fn floats(&self) -> ([f32; MAX_VALUES], usize) {
        match *self {
            Value::Ints { n, v } => (v.map(|i| i as f32), n),
            Value::Uint(u) => one(u as f32, 0.0),
            Value::Floats { n, v } | Value::Normalized { n, v } => (v, n),
            Value::Bools { n, v } => (v.map(|b| if b { 1.0 } else { 0.0 }), n),
        }
    }

    /// `glGetBooleanv`: a value is `GL_FALSE` if and only if it is zero
    /// (§6.1.2).
    pub fn booleans(&self) -> ([GLboolean; MAX_VALUES], usize) {
        let b = |nonzero: bool| if nonzero { GL_TRUE } else { GL_FALSE };
        match *self {
            Value::Ints { n, v } => (v.map(|i| b(i != 0)), n),
            Value::Uint(u) => one(b(u != 0), GL_FALSE),
            Value::Floats { n, v } | Value::Normalized { n, v } => (v.map(|f| b(f != 0.0)), n),
            Value::Bools { n, v } => (v.map(b), n),
        }
    }
}

/// One value `v`, the rest `zero`, as the conversions return it.
fn one<T: Copy>(v: T, zero: T) -> ([T; MAX_VALUES], usize) {
    let mut out = [zero; MAX_VALUES];
    out[0] = v;
    (out, 1)
}

/// The INT entry of GLES 2.0.25 Table 4.4: `c = ((2^32 - 1) f - 1) / 2`,
/// for `f` in [0, 1] (these values are clamped there). The result is
/// rounded to the nearest integer, halves up, so 0.0 is 0 and 1.0 is
/// `i32::MAX`.
fn color_to_int(f: f32) -> i32 {
    let c = (4_294_967_295.0 * f64::from(f) - 1.0) / 2.0;
    // c + 0.5 >= 0 for f >= 0, where truncation is the floor.
    ((c + 0.5) as i64).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A float rounded to the nearest integer, halves away from zero, and
/// clamped to `i32` (§6.1.2's nearest representable value). NaN, which
/// has no nearest integer, is 0.
pub(crate) fn round_to_int(f: f32) -> i32 {
    let f = f64::from(f);
    // `as` truncates toward zero and saturates, so offsetting by a half
    // away from zero rounds.
    let r = if f >= 0.0 { (f + 0.5) as i64 } else { -((-f + 0.5) as i64) };
    r.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// `round_to_int` for `glGetInteger64v`: clamped to `i64` instead.
pub(crate) fn round_to_int64(f: f32) -> i64 {
    let f = f64::from(f);
    if f >= 0.0 { (f + 0.5) as i64 } else { -((-f + 0.5) as i64) }
}

/// Clamps a `clampf` argument to [0, 1]; NaN, for which the spec gives
/// no result, and -0.0 become 0.0.
fn clampf(v: f32) -> f32 {
    if v > 0.0 { v.min(1.0) } else { 0.0 }
}

fn boolean(b: GLboolean) -> bool {
    b != GL_FALSE
}

/// §4.1.4 and §4.1.5's comparison functions.
pub(crate) const COMPARE_FUNCS: [GLenum; 8] =
    [GL_NEVER, GL_LESS, GL_EQUAL, GL_LEQUAL, GL_GREATER, GL_NOTEQUAL, GL_GEQUAL, GL_ALWAYS];
/// §4.1.4's stencil operations.
const STENCIL_OPS: [GLenum; 8] =
    [GL_KEEP, GL_ZERO, GL_REPLACE, GL_INCR, GL_DECR, GL_INVERT, GL_INCR_WRAP, GL_DECR_WRAP];
/// Table 4.2's blend factors. `GL_SRC_ALPHA_SATURATE` is a source factor
/// only in GLES 2.0, and either factor in ES 3.0 (ES 3.0.6 Table 4.2).
const BLEND_FACTORS: [GLenum; 14] = [
    GL_ZERO,
    GL_ONE,
    GL_SRC_COLOR,
    GL_ONE_MINUS_SRC_COLOR,
    GL_DST_COLOR,
    GL_ONE_MINUS_DST_COLOR,
    GL_SRC_ALPHA,
    GL_ONE_MINUS_SRC_ALPHA,
    GL_DST_ALPHA,
    GL_ONE_MINUS_DST_ALPHA,
    GL_CONSTANT_COLOR,
    GL_ONE_MINUS_CONSTANT_COLOR,
    GL_CONSTANT_ALPHA,
    GL_ONE_MINUS_CONSTANT_ALPHA,
];
/// §4.1.6's blend equations; ES 3.0 adds `GL_MIN` and `GL_MAX` (ES 3.0.6
/// §4.1.7).
const BLEND_EQUATIONS: [GLenum; 3] = [GL_FUNC_ADD, GL_FUNC_SUBTRACT, GL_FUNC_REVERSE_SUBTRACT];
/// §2.8's vertex attribute array types.
const ATTRIB_TYPES: [GLenum; 6] = [GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT, GL_FIXED, GL_FLOAT];
/// The types ES 3.0.6 §2.9 adds to `glVertexAttribPointer`.
const ATTRIB_ES3_TYPES: [GLenum; 5] = [
    GL_INT,
    GL_UNSIGNED_INT,
    super::es3::GL_HALF_FLOAT,
    super::es3::GL_INT_2_10_10_10_REV,
    super::es3::GL_UNSIGNED_INT_2_10_10_10_REV,
];
/// ES 3.0.6 §2.9's integer array types (`glVertexAttribIPointer`).
const ATTRIB_I_TYPES: [GLenum; 6] = [GL_BYTE, GL_UNSIGNED_BYTE, GL_SHORT, GL_UNSIGNED_SHORT, GL_INT, GL_UNSIGNED_INT];

/// The kind of value a generic attribute's current value holds, as the
/// call that set it last says (ES 3.0.6 §2.8): `glVertexAttrib*f` a float,
/// `glVertexAttribI4i[v]` a signed and `glVertexAttribI4ui[v]` an unsigned
/// integer. A shader input reads it only as that kind: the driver skips a
/// draw whose program reads it as another (`draw`), and the queries
/// convert from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Float,
    Int,
    Uint,
}

impl ValueKind {
    /// The kind an integer array of `type_` (one of `ATTRIB_I_TYPES`)
    /// gives a shader input: the type's signedness.
    pub(crate) fn of_integer_type(type_: GLenum) -> Self {
        match type_ {
            GL_UNSIGNED_BYTE | GL_UNSIGNED_SHORT | GL_UNSIGNED_INT => ValueKind::Uint,
            _ => ValueKind::Int,
        }
    }
}

/// A generic attribute's current value: its kind and its four components'
/// bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Current {
    pub(crate) kind: ValueKind,
    pub(crate) bits: [u32; 4],
}

impl Current {
    /// GL's initial value, (0, 0, 0, 1) as floats (§2.7).
    pub(crate) const INITIAL: Current = Current::float([0.0, 0.0, 0.0, 1.0]);

    pub(crate) const fn float(v: [f32; 4]) -> Self {
        Current { kind: ValueKind::Float, bits: [v[0].to_bits(), v[1].to_bits(), v[2].to_bits(), v[3].to_bits()] }
    }

    /// The value as floats: an integer one converted to the nearest float
    /// (`glGetVertexAttribfv`; ES 3.0.6 §6.1.12 leaves reading a value as
    /// another kind undefined, and conversion is what a caller expects).
    pub(crate) fn floats(self) -> [f32; 4] {
        self.bits.map(|b| match self.kind {
            ValueKind::Float => f32::from_bits(b),
            ValueKind::Int => b as i32 as f32,
            ValueKind::Uint => b as f32,
        })
    }

    /// The value as `glGetVertexAttribIiv` (`unsigned` false) or
    /// `glGetVertexAttribIuiv` reads it: an integer one's bits, a float one
    /// rounded to the nearest integer as §6.1.2 converts a float.
    pub(crate) fn integers(self) -> [u32; 4] {
        match self.kind {
            ValueKind::Float => self.bits.map(|b| round_to_int(f32::from_bits(b)) as u32),
            ValueKind::Int | ValueKind::Uint => self.bits,
        }
    }
}

/// The executor's names for one kind of object in a context: each is
/// chosen by the driver, never reused in the context, and at most `limit`
/// are live at once, the executor's own table limit for that kind. The
/// driver answers `GL_OUT_OF_MEMORY` rather than send the executor more,
/// which it would fault the context for.
#[derive(Clone, Copy, Debug)]
pub struct ExecNames {
    next: u32,
    live: usize,
    limit: usize,
}

impl ExecNames {
    pub const fn new(limit: usize) -> Self {
        Self { next: 1, live: 0, limit }
    }

    /// No more may be live.
    pub fn full(&self) -> bool {
        self.live >= self.limit
    }

    /// `n` more may be live.
    pub fn has_room(&self, n: usize) -> bool {
        self.live.saturating_add(n) <= self.limit
    }

    /// A fresh name, now live. The caller has checked `full`.
    pub fn take(&mut self) -> u32 {
        assert!(!self.full(), "the caller checks the executor's limit");
        let name = self.next;
        self.next = name.checked_add(1).expect("fewer than 2^32 objects per context");
        self.live += 1;
        name
    }

    /// One live name was destroyed.
    pub fn release(&mut self) {
        self.live -= 1;
    }

    /// Makes `live` names count as live, for tests.
    #[cfg(test)]
    pub(crate) fn set_live(&mut self, live: usize) {
        self.live = live;
    }
}

/// One generic vertex attribute (tables 6.2 and 6.16).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attrib {
    pub(crate) enabled: bool,
    pub(crate) size: i32,
    pub(crate) type_: GLenum,
    pub(crate) normalized: bool,
    pub(crate) stride: i32,
    /// The pointer argument: an offset into `buffer`, or a client address
    /// when `buffer` is 0.
    pub(crate) pointer: usize,
    pub(crate) buffer: GLuint,
    /// The array was set by `glVertexAttribIPointer`: its components reach
    /// the shader as integers (`VERTEX_ATTRIB_ARRAY_INTEGER`).
    pub(crate) integer: bool,
    /// The array advances once every `divisor` instances; 0, once a vertex
    /// (ES 3.0.6 §2.9.3).
    pub(crate) divisor: u32,
    pub(crate) current: Current,
}

const ATTRIB: Attrib = Attrib {
    enabled: false,
    size: 4,
    type_: GL_FLOAT,
    normalized: false,
    stride: 0,
    pointer: 0,
    buffer: 0,
    integer: false,
    divisor: 0,
    current: Current::INITIAL,
};

/// A vertex array object's state while another one is bound (ES 3.0.6
/// Table 6.2): each generic attribute's array and the element array
/// buffer binding. Each saved `Attrib`'s `current` is not the object's
/// (Table 6.3 makes current values context state): a bind keeps the
/// context's.
#[derive(Clone, Copy, Debug)]
struct SavedVertexArray {
    attribs: [Attrib; MAX_VERTEX_ATTRIBS],
    element_array_buffer: GLuint,
}

/// A new vertex array object's state (ES 3.0.6 §2.10): every array
/// disabled, of 4 floats, with no buffer.
const SAVED_VERTEX_ARRAY: SavedVertexArray =
    SavedVertexArray { attribs: [ATTRIB; MAX_VERTEX_ATTRIBS], element_array_buffer: 0 };

impl SavedVertexArray {
    /// Whether one of its bindings holds buffer key `name`.
    fn holds(&self, name: GLuint) -> bool {
        self.element_array_buffer == name || self.attribs.iter().any(|a| a.buffer == name)
    }

    /// Rewrites each of its bindings to key `from` to key `to`.
    fn rekey(&mut self, from: GLuint, to: GLuint) {
        rekey_bindings(&mut self.attribs, &mut self.element_array_buffer, from, to);
    }
}

/// Rewrites a vertex array's bindings to buffer key `from` to key `to`.
fn rekey_bindings(attribs: &mut [Attrib; MAX_VERTEX_ATTRIBS], element: &mut GLuint, from: GLuint, to: GLuint) {
    for a in attribs.iter_mut().filter(|a| a.buffer == from) {
        a.buffer = to;
    }
    if *element == from {
        *element = to;
    }
}

/// One face's stencil state (table 6.10, table 6.12's writemasks).
#[derive(Clone, Copy, Debug)]
struct Stencil {
    func: GLenum,
    /// As given; queries and tests clamp it to the stencil bits (§4.1.4).
    reference: GLint,
    value_mask: GLuint,
    fail: GLenum,
    depth_fail: GLenum,
    depth_pass: GLenum,
    writemask: GLuint,
}

const STENCIL: Stencil = Stencil {
    func: GL_ALWAYS,
    reference: 0,
    value_mask: u32::MAX,
    fail: GL_KEEP,
    depth_fail: GL_KEEP,
    depth_pass: GL_KEEP,
    writemask: u32::MAX,
};

/// The draw surface while one is bound: its EGL size and its config's
/// alpha, depth and stencil bits (alpha 0 for an RGB8 config) and samples
/// per pixel (`EGL_SAMPLES`, 0 for a single-sampled config).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceInfo {
    pub width: i32,
    pub height: i32,
    pub alpha_bits: i32,
    pub depth_bits: i32,
    pub stencil_bits: i32,
    pub samples: i32,
}

/// The OpenGL ES version a context was created for, fixed at creation.
/// An ES 2.0 context keeps ES 2.0's behavior exactly: ES 3.0's enums are
/// `GL_INVALID_ENUM` there and its entry points `GL_INVALID_OPERATION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Es2,
    Es3,
}

pub struct State {
    api: Api,
    /// An ES 3.0 enum this call was given that the model does not cover
    /// yet (`unknown_enum`); the call ends the process once the driver
    /// lock is released.
    unmodeled_enum: Option<GLenum>,
    /// What this call was asked to do that OpenGL ES 3.0 allows and the
    /// driver or renderer cannot do yet, as `<call>: <case>`
    /// (`refuse_unimplemented`, `not_implemented`). The call ends the process
    /// once the driver lock is released.
    unmodeled_case: Option<alloc::string::String>,
    /// The sticky error flag (§2.5): the first error since the last
    /// `glGetError`.
    error: GLenum,
    /// GL_EXT_robustness (ruling G6): whether the context was created with
    /// robust buffer access, which WebGL 2 always provides.
    robust_access: bool,
    /// `GL_LOSE_CONTEXT_ON_RESET_EXT` rather than the default
    /// `GL_NO_RESET_NOTIFICATION_EXT`.
    lose_context_on_reset: bool,
    /// The reset `glGetGraphicsResetStatusEXT` has yet to report (a
    /// `GL_*_CONTEXT_RESET_EXT`), or `GL_NO_ERROR`. It is set when the
    /// driver learns of the loss, at a kgpu call it already makes, and
    /// reported once.
    pending_reset: GLenum,
    // 6.2 Vertex array data.
    /// The bound vertex array object's arrays, with the context's current
    /// values (module docs).
    attribs: [Attrib; MAX_VERTEX_ATTRIBS],
    /// The vertex array state the executor holds, as encoded so far.
    vertex_sent: super::draw::VertexSent,
    array_buffer: GLuint,
    /// The bound vertex array object's element array buffer.
    element_array_buffer: GLuint,
    /// The buffers bound to ES 3.0's general targets, in
    /// `GENERAL_BUFFER_TARGETS` order. They are
    /// context state: deleting a buffer reverts them to 0, so they never
    /// hold an orphan's key.
    general_buffers: [GLuint; GENERAL_BUFFER_TARGETS.len()],
    /// ES 3.0's indexed uniform buffer bindings (§2.12.6.5).
    uniform_buffers: [IndexedBinding; UNIFORM_BUFFER_BINDINGS],
    /// The transform feedback objects, each with its buffer bindings
    /// (§2.15), and their sessions (`feedback`).
    feedback: super::feedback::Objects,
    /// The query objects and the active query of each target (§2.14,
    /// `query`).
    queries: super::query::Queries,
    /// The bound vertex array object's name, 0 for the default one.
    vertex_array: GLuint,
    /// Every vertex array object that exists and is not bound, by name;
    /// the default one (0) is here while another is bound.
    vertex_arrays: BTreeMap<GLuint, SavedVertexArray>,
    /// Names `glGenVertexArrays` returned that are not bound yet: the
    /// object is created at its first bind (ES 3.0.6 §2.10).
    reserved_vertex_arrays: BTreeSet<GLuint>,
    /// Where `glGenVertexArrays` looks for its next unused name.
    next_vertex_array_name: GLuint,
    // 6.4 Transformation.
    viewport: [i32; 4],
    depth_range: [f32; 2],
    // 6.5 Rasterization.
    line_width: f32,
    cull_face: bool,
    cull_face_mode: GLenum,
    front_face: GLenum,
    polygon_offset: [f32; 2],
    polygon_offset_fill: bool,
    // 6.6 Multisampling.
    sample_alpha_to_coverage: bool,
    sample_coverage: bool,
    sample_coverage_value: f32,
    sample_coverage_invert: bool,
    // 6.7, 6.9 Textures: the bindings of each unit, and the active one.
    texture_2d: [GLuint; TEXTURE_UNITS],
    texture_cube_map: [GLuint; TEXTURE_UNITS],
    /// `GL_OES_EGL_image_external`'s `GL_TEXTURE_EXTERNAL_OES` bindings.
    texture_external: [GLuint; TEXTURE_UNITS],
    /// ES 3.0's 3D and 2D array bindings (ES 3.0.6 Table 6.13).
    texture_3d: [GLuint; TEXTURE_UNITS],
    texture_2d_array: [GLuint; TEXTURE_UNITS],
    active_texture: usize,
    // 6.10 Pixel operations.
    scissor_test: bool,
    scissor_box: [i32; 4],
    stencil_test: bool,
    /// Front, back.
    stencil: [Stencil; 2],
    depth_test: bool,
    depth_func: GLenum,
    // 6.11 Pixel operations (cont.): (RGB, alpha) pairs.
    blend: bool,
    blend_src: [GLenum; 2],
    blend_dst: [GLenum; 2],
    blend_equation: [GLenum; 2],
    blend_color: [f32; 4],
    dither: bool,
    /// ES 3.0.6 §2.9.1 `PRIMITIVE_RESTART_FIXED_INDEX`, initially off.
    primitive_restart: bool,
    /// ES 3.0.6 §3.1 `RASTERIZER_DISCARD`, initially off.
    rasterizer_discard: bool,
    // 6.12 Framebuffer control.
    color_mask: [bool; 4],
    depth_mask: bool,
    clear_color: [f32; 4],
    clear_depth: f32,
    /// As given; a clear masks it to the stencil bits (§4.2.3).
    clear_stencil: GLint,
    // 6.13 Pixels.
    unpack_alignment: i32,
    pack_alignment: i32,
    /// `GL_EXT_unpack_subimage`'s `GL_UNPACK_ROW_LENGTH_EXT`,
    /// `GL_UNPACK_SKIP_ROWS_EXT` and `GL_UNPACK_SKIP_PIXELS_EXT`.
    unpack_row_length: i32,
    unpack_skip_rows: i32,
    unpack_skip_pixels: i32,
    /// ES 3.0's `GL_UNPACK_IMAGE_HEIGHT` and `GL_UNPACK_SKIP_IMAGES`,
    /// which only 3D uploads read, and its three pack parameters
    /// (ES 3.0.6 Table 3.1, §4.3.2).
    unpack_image_height: i32,
    unpack_skip_images: i32,
    pack_row_length: i32,
    pack_skip_rows: i32,
    pack_skip_pixels: i32,
    // 6.15 Program object state: shader and program objects, the
    // current program and its executable.
    programs: super::program::Objects,
    // 6.17 Hints.
    generate_mipmap_hint: GLenum,
    /// `GL_OES_standard_derivatives`' hint: modeled and answered, with no
    /// effect on what the executor runs, as GLES lets a hint have.
    derivative_hint: GLenum,
    // 6.23, 6.24.
    renderbuffer: GLuint,
    /// `GL_DRAW_FRAMEBUFFER_BINDING` (`GL_FRAMEBUFFER_BINDING`), and ES
    /// 3.0's `GL_READ_FRAMEBUFFER_BINDING` (ES 3.0.6 §4.4.1); an OpenGL ES
    /// 2.0 context binds both together.
    framebuffer: GLuint,
    read_framebuffer: GLuint,
    /// The default framebuffer's draw and read buffers (ES 3.0.6 §4.2.1,
    /// §4.3.1); each framebuffer object holds its own.
    default_buffers: ColorBuffers,
    /// Buffer objects by name (§2.9), and orphans by key.
    buffers: BTreeMap<GLuint, Buffer>,
    /// The keys in `buffers` that are not names, with the name each was
    /// deleted under: deleted buffers that a vertex array object not bound
    /// still holds (module docs).
    orphan_buffers: BTreeMap<GLuint, GLuint>,
    /// Names `glGenBuffers` returned that are not bound yet.
    reserved_buffers: BTreeSet<GLuint>,
    /// Where `glGenBuffers` looks for its next unused name.
    next_buffer_name: GLuint,
    /// The executor's buffer names: never reused in the context, and at
    /// most `buf::MAX_BUFFERS` live.
    exec_buffers: ExecNames,
    /// Named textures, each the target it was first bound to (§3.7.13).
    textures: BTreeMap<GLuint, Texture>,
    /// The default 2D, cube map, external, 3D and 2D array textures (name
    /// 0), shared by every unit (`texture_slot` order).
    default_textures: [Texture; 5],
    /// Names `glGenTextures` returned that are not bound yet.
    reserved_textures: BTreeSet<GLuint>,
    /// Where `glGenTextures` looks for its next unused name.
    next_texture_name: GLuint,
    /// The executor's texture names: never reused in the context, and at
    /// most `tex::MAX_TEXTURES` live.
    exec_textures: ExecNames,
    /// Sampler objects by name (ES 3.0.6 §3.8.2), each made by
    /// `glGenSamplers`.
    samplers: BTreeMap<GLuint, Sampler>,
    /// Where `glGenSamplers` looks for its next unused name.
    next_sampler_name: GLuint,
    /// The sampler bound to each unit, 0 for none (Table 6.10's
    /// `SAMPLER_BINDING`).
    unit_samplers: [GLuint; TEXTURE_UNITS],
    /// The executor's sampler names: at most `tex::MAX_SAMPLERS` live.
    exec_samplers: ExecNames,
    /// Sync objects by handle (ES 3.0.6 §5.2), each made by `glFenceSync`
    /// (`gles::sync`).
    pub(crate) syncs: BTreeMap<usize, super::sync::SyncObject>,
    /// Renderbuffer objects by name (§4.4.3).
    renderbuffers: BTreeMap<GLuint, Renderbuffer>,
    /// Names `glGenRenderbuffers` returned that are not bound yet.
    reserved_renderbuffers: BTreeSet<GLuint>,
    next_renderbuffer_name: GLuint,
    /// The executor's renderbuffer names: at most `fb::MAX_RENDERBUFFERS`.
    exec_renderbuffers: ExecNames,
    /// Framebuffer objects by name (§4.4.1).
    framebuffers: BTreeMap<GLuint, Framebuffer>,
    /// Deleted textures and renderbuffers that framebuffer attachments
    /// still hold, by orphan id (`Attachment::orphan`; ES 2.0.25 Appendix
    /// C.1.3), with how many attachments hold each.
    orphans: BTreeMap<u32, (Orphan, u32)>,
    next_orphan: u32,
    /// GEM handle references EGLImage siblings let go of (orphaned or
    /// destroyed), for the driver to release (`drm::Handles`) once no
    /// queued record names them; and whether the set of live siblings
    /// changed, so the BOs every submission lists are recomputed.
    pub(crate) released_siblings: Vec<u32>,
    pub(crate) siblings_changed: bool,
    /// The height of the window surface the default framebuffer is, if it
    /// is one (slice 5 ruling G9): its DRM buffer is stored top row first,
    /// so while it is the draw target every draw is lowered y-flipped
    /// (`flip_height`). `None` for a pbuffer or no surface. EGL window
    /// surfaces set it (`set_window`, slice 5 Task 9).
    window_height: Option<i32>,
    /// Executor objects whose last holder (a framebuffer attachment or a
    /// vertex array object) let go since they were last taken
    /// (`take_released`): their destroy records.
    released: alloc::vec::Vec<Command>,
    /// Names `glGenFramebuffers` returned that are not bound yet.
    reserved_framebuffers: BTreeSet<GLuint>,
    next_framebuffer_name: GLuint,
    /// The executor's framebuffer names: at most `fb::MAX_FRAMEBUFFERS`.
    exec_framebuffers: ExecNames,
    /// The executor framebuffer the context's executor targets, 0 for its
    /// surface.
    sent_framebuffer: u32,
    /// The draw surface while one is bound, `None` surfaceless.
    surface: Option<SurfaceInfo>,
    /// What the context's executor state holds, as encoded so far.
    sent_viewport: [i32; 4],
    sent_clear_color: [f32; 4],
    sent_clear_state: ClearState,
    /// The executor's draw-time state, as encoded so far.
    sent_draw_state: DrawState,
    /// What each texture unit the executor samples holds, as encoded:
    /// (target, executor texture or 0 for black, and black's sampler kind,
    /// `Float` with a texture).
    sent_units: [Option<(GLenum, u32, SampleKind)>; TEXTURE_UNITS],
    /// The executor sampler each unit samples with, as encoded; 0, the
    /// texture's own parameters, as a new executor context's units do.
    sent_unit_samplers: [u32; TEXTURE_UNITS],
    /// The draw-time diagnostics already written in this context, by bit:
    /// each is written once.
    reported: u32,
}

/// A deleted object a framebuffer attachment still holds (ES 2.0.25
/// Appendix C.1.3: in use while attached to any container object).
#[derive(Debug)]
enum Orphan {
    Texture(Texture),
    Renderbuffer(Renderbuffer),
}

/// The executor draw-time state of one GLES draw: one pass, or two when
/// the stencil faces differ on polygons with culling off (ruling F10;
/// `State::draw_state`). The draw record is sent after each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawPasses {
    pub first: DrawState,
    pub second: Option<DrawState>,
}

/// The current framebuffer as its queries see it (`State::snapshot`).
struct FramebufferSnapshot {
    /// Red, green, blue and alpha bits.
    color: [i32; 4],
    depth: i32,
    stencil: i32,
    /// The color buffer's pixel pair, if there is one to read.
    read: Option<(GLenum, GLenum)>,
}

impl Default for State {
    fn default() -> Self {
        Self::new()
    }
}

impl State {
    pub fn new() -> Self {
        Self::with_robustness(Api::Es2, false, false)
    }

    /// The OpenGL ES version the context was created for.
    pub fn api(&self) -> Api {
        self.api
    }

    /// An enum the call does not accept: `GL_INVALID_ENUM`, unless the
    /// context runs ES 3.0 and the value is one of ES 3.0's enums, which
    /// the model does not cover yet there. Then the call ends the process
    /// with `kandelo-gl: OpenGL ES 3.0 enum <value> not implemented` rather
    /// than answering an error ES 3.0 would not raise.
    pub fn unknown_enum(&mut self, value: GLenum) {
        if self.api == Api::Es3 && super::es3::is_es3_enum(value) {
            self.unmodeled_enum = Some(value);
        } else {
            self.set_error(GL_INVALID_ENUM);
        }
    }

    /// `unknown_enum` for a call that reports its error by return value:
    /// `GL_INVALID_ENUM` to record, and in an ES 3.0 context the abort
    /// for one of ES 3.0's enums, which then follows the call.
    pub fn invalid_enum(&mut self, value: GLenum) -> GLenum {
        self.unknown_enum(value);
        GL_INVALID_ENUM
    }

    /// An enum the call does not take as a value of a kind ES 2.0 has,
    /// such as an internal format, whose error is `error` there:
    /// `unknown_enum`'s abort in an ES 3.0 context if it is one of ES
    /// 3.0's, which the model does not cover yet, and `error` otherwise.
    pub fn unmodeled_value(&mut self, value: GLenum, error: GLenum) -> GLenum {
        if self.api == Api::Es3 && super::es3::is_es3_enum(value) {
            self.unmodeled_enum = Some(value);
        }
        error
    }

    /// A valid call would use state the renderer cannot act on yet, such
    /// as multiple render targets: rather than draw, clear or read
    /// something other than what GL says, the call ends the process with
    /// `kandelo-gl: <what> not implemented` once the driver lock is
    /// released. The first one a call finds is reported.
    pub fn refuse_unimplemented(&mut self, what: alloc::string::String) {
        self.unmodeled_case.get_or_insert(what);
    }

    /// The ES 3.0 enum `unknown_enum` found in this call, once.
    pub fn take_unmodeled_enum(&mut self) -> Option<GLenum> {
        self.unmodeled_enum.take()
    }

    /// `call` was asked to do `case`, which OpenGL ES 3.0 allows and the
    /// model does not cover yet: the call ends the process with
    /// `kandelo-gl: <call>: <case> not implemented` once the driver lock is
    /// released, rather than answering an error ES 3.0 would not raise or
    /// faking success. Returns `GL_INVALID_OPERATION` for a caller that
    /// must return an error; it is never recorded.
    pub fn not_implemented(&mut self, call: &'static str, case: &'static str) -> GLenum {
        self.refuse_unimplemented(alloc::format!("{call}: {case}"));
        GL_INVALID_OPERATION
    }

    /// What `refuse_unimplemented` or `not_implemented` found in this call,
    /// once.
    pub fn take_unmodeled_case(&mut self) -> Option<alloc::string::String> {
        self.unmodeled_case.take()
    }

    /// A context's state with its `EGL_EXT_create_context_robustness`
    /// choices.
    pub fn with_robustness(api: Api, robust_access: bool, lose_context_on_reset: bool) -> Self {
        Self {
            api,
            unmodeled_enum: None,
            unmodeled_case: None,
            error: GL_NO_ERROR,
            robust_access,
            lose_context_on_reset,
            pending_reset: GL_NO_ERROR,
            attribs: [ATTRIB; MAX_VERTEX_ATTRIBS],
            vertex_sent: super::draw::VertexSent::new(),
            array_buffer: 0,
            element_array_buffer: 0,
            general_buffers: [0; GENERAL_BUFFER_TARGETS.len()],
            uniform_buffers: [IndexedBinding::default(); UNIFORM_BUFFER_BINDINGS],
            feedback: super::feedback::Objects::new(),
            queries: super::query::Queries::new(),
            vertex_array: 0,
            vertex_arrays: BTreeMap::new(),
            reserved_vertex_arrays: BTreeSet::new(),
            next_vertex_array_name: 1,
            viewport: [0; 4],
            depth_range: [0.0, 1.0],
            line_width: 1.0,
            cull_face: false,
            cull_face_mode: GL_BACK,
            front_face: GL_CCW,
            polygon_offset: [0.0; 2],
            polygon_offset_fill: false,
            sample_alpha_to_coverage: false,
            sample_coverage: false,
            sample_coverage_value: 1.0,
            sample_coverage_invert: false,
            texture_2d: [0; TEXTURE_UNITS],
            texture_cube_map: [0; TEXTURE_UNITS],
            texture_external: [0; TEXTURE_UNITS],
            texture_3d: [0; TEXTURE_UNITS],
            texture_2d_array: [0; TEXTURE_UNITS],
            active_texture: 0,
            scissor_test: false,
            scissor_box: [0; 4],
            stencil_test: false,
            stencil: [STENCIL; 2],
            depth_test: false,
            depth_func: GL_LESS,
            blend: false,
            blend_src: [GL_ONE; 2],
            blend_dst: [GL_ZERO; 2],
            blend_equation: [GL_FUNC_ADD; 2],
            blend_color: [0.0; 4],
            dither: true,
            primitive_restart: false,
            rasterizer_discard: false,
            color_mask: [true; 4],
            depth_mask: true,
            clear_color: [0.0; 4],
            clear_depth: 1.0,
            clear_stencil: 0,
            unpack_alignment: 4,
            pack_alignment: 4,
            unpack_row_length: 0,
            unpack_skip_rows: 0,
            unpack_skip_pixels: 0,
            unpack_image_height: 0,
            unpack_skip_images: 0,
            pack_row_length: 0,
            pack_skip_rows: 0,
            pack_skip_pixels: 0,
            programs: super::program::Objects::new(),
            generate_mipmap_hint: GL_DONT_CARE,
            derivative_hint: GL_DONT_CARE,
            renderbuffer: 0,
            framebuffer: 0,
            read_framebuffer: 0,
            default_buffers: ColorBuffers::DEFAULT_FRAMEBUFFER,
            buffers: BTreeMap::new(),
            orphan_buffers: BTreeMap::new(),
            reserved_buffers: BTreeSet::new(),
            next_buffer_name: 1,
            exec_buffers: ExecNames::new(kgpu_stream::buf::MAX_BUFFERS),
            textures: BTreeMap::new(),
            default_textures: [
                Texture::new(GL_TEXTURE_2D),
                Texture::new(GL_TEXTURE_CUBE_MAP),
                Texture::new(GL_TEXTURE_EXTERNAL_OES),
                Texture::new(super::es3::GL_TEXTURE_3D),
                Texture::new(super::es3::GL_TEXTURE_2D_ARRAY),
            ],
            reserved_textures: BTreeSet::new(),
            next_texture_name: 1,
            exec_textures: ExecNames::new(kgpu_stream::tex::MAX_TEXTURES),
            samplers: BTreeMap::new(),
            next_sampler_name: 1,
            unit_samplers: [0; TEXTURE_UNITS],
            exec_samplers: ExecNames::new(kgpu_stream::tex::MAX_SAMPLERS),
            syncs: BTreeMap::new(),
            renderbuffers: BTreeMap::new(),
            reserved_renderbuffers: BTreeSet::new(),
            next_renderbuffer_name: 1,
            exec_renderbuffers: ExecNames::new(fb::MAX_RENDERBUFFERS),
            framebuffers: BTreeMap::new(),
            orphans: BTreeMap::new(),
            next_orphan: 1,
            released_siblings: Vec::new(),
            siblings_changed: false,
            window_height: None,
            released: alloc::vec::Vec::new(),
            reserved_framebuffers: BTreeSet::new(),
            next_framebuffer_name: 1,
            exec_framebuffers: ExecNames::new(fb::MAX_FRAMEBUFFERS),
            sent_framebuffer: 0,
            surface: None,
            sent_viewport: EXECUTOR_VIEWPORT,
            sent_clear_color: EXECUTOR_CLEAR_COLOR,
            sent_clear_state: CLEAR_STATE_AT_CREATE,
            sent_draw_state: DrawState::INITIAL,
            sent_units: [None; TEXTURE_UNITS],
            sent_unit_samplers: [0; TEXTURE_UNITS],
            reported: 0,
        }
    }

    /// Records `error` unless an earlier one is still unread (§2.5).
    pub fn set_error(&mut self, error: GLenum) {
        if self.error == GL_NO_ERROR {
            self.error = error;
        }
    }

    /// `glGetError`: the recorded error, and none from now on.
    pub fn take_error(&mut self) -> GLenum {
        core::mem::replace(&mut self.error, GL_NO_ERROR)
    }

    pub fn viewport(&self) -> [i32; 4] {
        self.viewport
    }

    pub fn clear_color(&self) -> [f32; 4] {
        self.clear_color
    }

    /// The draw surface's EGL size, or `None` without one.
    pub fn surface(&self) -> Option<(i32, i32)> {
        self.surface.map(|s| (s.width, s.height))
    }

    /// `GL_PACK_ALIGNMENT`.
    pub fn pack_alignment(&self) -> i32 {
        self.pack_alignment
    }

    /// `GL_UNPACK_ALIGNMENT`.
    pub fn unpack_alignment(&self) -> i32 {
        self.unpack_alignment
    }

    /// The pack state `glReadPixels` places its rows by: the alignment,
    /// and ES 3.0's `GL_PACK_ROW_LENGTH`, `GL_PACK_SKIP_ROWS` and
    /// `GL_PACK_SKIP_PIXELS`, 0 in an ES 2.0 context. ES 3.0.6 §4.3.2
    /// places packed rows as §3.7.1 reads unpacked ones, so they take the
    /// same form as the unpack state.
    pub fn pack(&self) -> super::format::Unpack {
        super::format::Unpack {
            alignment: self.pack_alignment,
            row_length: self.pack_row_length,
            skip_rows: self.pack_skip_rows,
            skip_pixels: self.pack_skip_pixels,
        }
    }

    /// The unpack state an upload reads client memory under: the
    /// alignment, and `GL_EXT_unpack_subimage`'s three.
    pub fn unpack(&self) -> super::format::Unpack {
        super::format::Unpack {
            alignment: self.unpack_alignment,
            row_length: self.unpack_row_length,
            skip_rows: self.unpack_skip_rows,
            skip_pixels: self.unpack_skip_pixels,
        }
    }

    /// `GL_UNPACK_IMAGE_HEIGHT` and `GL_UNPACK_SKIP_IMAGES`, which only a
    /// 3D upload reads (ES 3.0.6 §3.7.1).
    pub fn unpack_images(&self) -> (i32, i32) {
        (self.unpack_image_height, self.unpack_skip_images)
    }

    /// The texture bound to `target` (`GL_TEXTURE_2D` or
    /// `GL_TEXTURE_CUBE_MAP`) on the active unit.
    pub fn bound_texture(&self, target: GLenum) -> &Texture {
        let (name, default) = self.binding(target);
        if name == 0 { &self.default_textures[default] } else { &self.textures[&name] }
    }

    pub fn bound_texture_mut(&mut self, target: GLenum) -> &mut Texture {
        self.bound_texture_and_names(target).0
    }

    /// The bound texture, and the context's executor texture names.
    pub fn bound_texture_and_names(&mut self, target: GLenum) -> (&mut Texture, &mut ExecNames) {
        let (name, default) = self.binding(target);
        let texture = if name == 0 {
            &mut self.default_textures[default]
        } else {
            self.textures.get_mut(&name).expect("a bound name is a texture")
        };
        (texture, &mut self.exec_textures)
    }

    /// The active unit's binding of `target`, and its default texture's
    /// index.
    fn binding(&self, target: GLenum) -> (GLuint, usize) {
        let slot = texture_slot(target);
        (self.bindings(slot)[self.active_texture], slot)
    }

    /// Every unit's binding of the target in `slot` (`texture_slot`).
    fn bindings(&self, slot: usize) -> &[GLuint; TEXTURE_UNITS] {
        match slot {
            0 => &self.texture_2d,
            1 => &self.texture_cube_map,
            2 => &self.texture_external,
            3 => &self.texture_3d,
            _ => &self.texture_2d_array,
        }
    }

    fn bindings_mut(&mut self, slot: usize) -> &mut [GLuint; TEXTURE_UNITS] {
        match slot {
            0 => &mut self.texture_2d,
            1 => &mut self.texture_cube_map,
            2 => &mut self.texture_external,
            3 => &mut self.texture_3d,
            _ => &mut self.texture_2d_array,
        }
    }

    /// A name no texture uses and no earlier `glGenTextures` returned,
    /// marked as used for `glGenTextures` only (§3.7.13).
    pub fn reserve_texture_name(&mut self) -> GLuint {
        let mut name = self.next_texture_name;
        while name == 0 || self.textures.contains_key(&name) || self.reserved_textures.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next_texture_name = name.wrapping_add(1);
        self.reserved_textures.insert(name);
        name
    }

    /// `glDeleteTextures` of one name (§3.7.13): unbinds it from every
    /// unit, frees the name, and returns its executor texture, if any.
    /// It is also detached from the bound framebuffer, and left naming a
    /// deleted object in every other one (§4.4.3).
    pub fn delete_texture(&mut self, name: GLuint) -> Option<u32> {
        self.reserved_textures.remove(&name);
        let texture = self.textures.remove(&name)?;
        let bindings = self.bindings_mut(texture_slot(texture.target));
        for b in bindings.iter_mut().filter(|b| **b == name) {
            *b = 0;
        }
        if self.orphan_attachments(GL_TEXTURE, name, || Orphan::Texture(texture.clone())) {
            return None;
        }
        if let Some(handle) = texture.sibling() {
            self.release_sibling(handle);
        }
        let exec = texture.exec();
        if let Some(exec) = exec {
            self.destroyed_texture(exec);
        }
        exec
    }

    /// The executor texture `exec` is destroyed: its name is free, and its
    /// framebuffer points and units are what the executor leaves them.
    fn destroyed_texture(&mut self, exec: u32) {
        self.exec_textures.release();
        self.forget_exec(fb::TEXTURE, exec);
        // The executor's units holding it sample float black once it is
        // gone.
        for unit in self.sent_units.iter_mut().flatten().filter(|(_, t, _)| *t == exec) {
            *unit = (unit.0, 0, SampleKind::Float);
        }
    }

    /// The object `kind` `name` was deleted (§4.4.3, ES 2.0.25 Appendix
    /// C.1.3): the bound framebuffers (draw and read, ES 3.0.6 §4.4.2.3)
    /// detach it; an attachment of any other framebuffer keeps the object,
    /// which lives on as an orphan (made by `orphan`) while one holds it.
    /// True if one does, so the object is not destroyed yet.
    fn orphan_attachments(&mut self, kind: GLenum, name: GLuint, orphan: impl FnOnce() -> Orphan) -> bool {
        let bound = [self.framebuffer, self.read_framebuffer];
        let id = self.next_orphan;
        let mut holders = 0;
        for (&f, framebuffer) in self.framebuffers.iter_mut() {
            for p in framebuffer.points.iter_mut() {
                if p.is_some_and(|a| a.orphan == 0 && a.kind == kind && a.name == name) {
                    if bound.contains(&f) {
                        *p = None;
                    } else if let Some(a) = p {
                        a.orphan = id;
                        holders += 1;
                    }
                }
            }
        }
        if holders > 0 {
            self.next_orphan = self.next_orphan.checked_add(1).expect("fewer than 2^32 deletions of attached objects");
            self.orphans.insert(id, (orphan(), holders));
        }
        holders > 0
    }

    /// An attachment holding `a` lets go of it: an orphan whose last
    /// holder this was is destroyed (its executor object's destroy record
    /// is queued for `take_released`).
    fn release_attachment(&mut self, a: Option<Attachment>) {
        let Some(a) = a.filter(|a| a.orphan != 0) else { return };
        let (_, holders) = self.orphans.get_mut(&a.orphan).expect("a held orphan exists");
        *holders -= 1;
        if *holders > 0 {
            return;
        }
        let (orphan, _) = self.orphans.remove(&a.orphan).expect("checked");
        let sibling = match &orphan {
            Orphan::Texture(t) => t.sibling(),
            Orphan::Renderbuffer(rb) => rb.sibling,
        };
        if let Some(handle) = sibling {
            self.release_sibling(handle);
        }
        match orphan {
            Orphan::Texture(t) => {
                if let Some(exec) = t.exec() {
                    self.destroyed_texture(exec);
                    self.released.push(Command::TextureDestroy { texture: exec });
                }
            }
            Orphan::Renderbuffer(rb) => {
                if let Some(exec) = rb.exec() {
                    self.exec_renderbuffers.release();
                    self.forget_exec(fb::RENDERBUFFER, exec);
                    self.released.push(Command::RenderbufferDestroy { renderbuffer: exec });
                }
            }
        }
    }

    /// An EGLImage sibling let go of its reference to BO `handle`.
    pub(crate) fn release_sibling(&mut self, handle: u32) {
        self.released_siblings.push(handle);
        self.siblings_changed = true;
    }

    /// The GEM handle of every live EGLImage sibling of the context:
    /// textures (the defaults too), renderbuffers, and orphans an
    /// attachment still holds.
    pub(crate) fn sibling_handles(&self) -> Vec<u32> {
        let mut out: Vec<u32> = self.textures.values().chain(self.default_textures.iter()).filter_map(Texture::sibling)
            .chain(self.renderbuffers.values().filter_map(|rb| rb.sibling))
            .chain(self.orphans.values().filter_map(|(o, _)| match o {
                Orphan::Texture(t) => t.sibling(),
                Orphan::Renderbuffer(rb) => rb.sibling,
            }))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The destroy records of executor objects whose last holder let go
    /// (`release_attachment`, `release_orphan_buffers`), for the caller to
    /// queue.
    pub fn take_released(&mut self) -> alloc::vec::Vec<Command> {
        core::mem::take(&mut self.released)
    }

    /// The executor destroyed object `exec` of `kind`, detaching it from
    /// each of its framebuffers.
    fn forget_exec(&mut self, kind: u32, exec: u32) {
        for framebuffer in self.framebuffers.values_mut() {
            framebuffer.forget_exec(kind, exec);
        }
    }

    /// Texture `name`, if it exists (`egl::image`).
    pub(crate) fn texture_mut(&mut self, name: GLuint) -> Option<&mut Texture> {
        self.textures.get_mut(&name)
    }

    /// Renderbuffer `name`, if it exists (`egl::image`).
    pub(crate) fn renderbuffer_mut(&mut self, name: GLuint) -> Option<&mut Renderbuffer> {
        self.renderbuffers.get_mut(&name)
    }

    /// The target `name` was first bound to, if it is a texture.
    pub fn texture_target(&self, name: GLuint) -> Option<GLenum> {
        self.textures.get(&name).map(|t| t.target)
    }

    /// The name the active unit binds to `target`.
    pub fn texture_binding(&self, target: GLenum) -> GLuint {
        self.binding(target).0
    }

    /// The executor texture names, for tests that fill the table.
    #[cfg(test)]
    pub(crate) fn exec_textures_mut(&mut self) -> &mut ExecNames {
        &mut self.exec_textures
    }

    /// `glGenSamplers` of one name (ES 3.0.6 §3.8.2): a new sampler object
    /// with the initial state at a name no sampler uses.
    pub fn create_sampler(&mut self) -> GLuint {
        let mut name = self.next_sampler_name;
        while name == 0 || self.samplers.contains_key(&name) {
            name = name.wrapping_add(1);
        }
        self.next_sampler_name = name.wrapping_add(1);
        self.samplers.insert(name, Sampler::new());
        name
    }

    /// Sampler object `name`, if it is one.
    pub fn sampler(&self, name: GLuint) -> Option<&Sampler> {
        self.samplers.get(&name)
    }

    /// Sampler object `name`, if it is one, with the executor's sampler
    /// names.
    pub fn sampler_and_names(&mut self, name: GLuint) -> Option<(&mut Sampler, &mut ExecNames)> {
        Some((self.samplers.get_mut(&name)?, &mut self.exec_samplers))
    }

    /// The executor sampler names, for tests that fill the table.
    #[cfg(test)]
    pub(crate) fn exec_samplers_mut(&mut self) -> &mut ExecNames {
        &mut self.exec_samplers
    }

    /// Binds sampler `name` (a sampler object, or 0) to `unit`.
    pub fn bind_unit_sampler(&mut self, unit: usize, name: GLuint) {
        self.unit_samplers[unit] = name;
    }

    /// `glDeleteSamplers` of one name (§3.8.2): unbinds it from every unit
    /// first, frees the name, and returns its executor sampler, if any,
    /// which the executor unbinds from its units when it is destroyed.
    pub fn delete_sampler(&mut self, name: GLuint) -> Option<u32> {
        let sampler = self.samplers.remove(&name)?;
        for unit in self.unit_samplers.iter_mut().filter(|u| **u == name) {
            *unit = 0;
        }
        let exec = sampler.exec()?;
        self.exec_samplers.release();
        for unit in self.sent_unit_samplers.iter_mut().filter(|u| **u == exec) {
            *unit = 0;
        }
        Some(exec)
    }

    /// The sampler state unit `unit` samples `texture` with (§3.8.2): the
    /// bound sampler object's, else the texture's own.
    fn unit_sampling(&self, unit: usize, texture: &Texture) -> SamplerParams {
        match self.samplers.get(&self.unit_samplers[unit]) {
            Some(sampler) => *sampler.params(),
            None => texture.own_sampling(),
        }
    }

    /// A framebuffer name no object uses and no earlier
    /// `glGenFramebuffers` returned, reserved for it (§4.4.1).
    pub fn reserve_framebuffer_name(&mut self) -> GLuint {
        let mut name = self.next_framebuffer_name;
        while name == 0 || self.framebuffers.contains_key(&name) || self.reserved_framebuffers.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next_framebuffer_name = name.wrapping_add(1);
        self.reserved_framebuffers.insert(name);
        name
    }

    /// `glDeleteFramebuffers` of one name: deleting a bound one binds 0
    /// in its place (draw, read or both). Returns its executor
    /// framebuffer, if any; the executor targets its surface once that one
    /// is destroyed.
    pub fn delete_framebuffer(&mut self, name: GLuint) -> Option<u32> {
        self.reserved_framebuffers.remove(&name);
        let framebuffer = self.framebuffers.remove(&name)?;
        if self.framebuffer == name {
            self.framebuffer = 0;
        }
        if self.read_framebuffer == name {
            self.read_framebuffer = 0;
        }
        for a in framebuffer.points {
            self.release_attachment(a);
        }
        let exec = framebuffer.exec();
        if let Some(exec) = exec {
            self.exec_framebuffers.release();
            if self.sent_framebuffer == exec {
                self.sent_framebuffer = 0;
            }
        }
        exec
    }

    pub fn framebuffer_exists(&self, name: GLuint) -> bool {
        self.framebuffers.contains_key(&name)
    }

    /// Framebuffer object `name`, which exists.
    pub fn framebuffer(&self, name: GLuint) -> &Framebuffer {
        &self.framebuffers[&name]
    }

    /// Sets attachment point `i` of framebuffer object `name`, which is
    /// bound.
    pub fn attach(&mut self, name: GLuint, i: usize, attachment: Option<Attachment>) {
        let point = &mut self.framebuffers.get_mut(&name).expect("a framebuffer object is bound").points[i];
        let old = core::mem::replace(point, attachment);
        self.release_attachment(old);
    }

    /// A renderbuffer name no object uses and no earlier
    /// `glGenRenderbuffers` returned, reserved for it (§4.4.3).
    pub fn reserve_renderbuffer_name(&mut self) -> GLuint {
        let mut name = self.next_renderbuffer_name;
        while name == 0 || self.renderbuffers.contains_key(&name) || self.reserved_renderbuffers.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next_renderbuffer_name = name.wrapping_add(1);
        self.reserved_renderbuffers.insert(name);
        name
    }

    /// `glDeleteRenderbuffers` of one name (§4.4.3): unbinds it, detaches
    /// it from the bound framebuffer (other framebuffers keep naming it),
    /// and returns its executor renderbuffer, if any.
    pub fn delete_renderbuffer(&mut self, name: GLuint) -> Option<u32> {
        self.reserved_renderbuffers.remove(&name);
        let rb = self.renderbuffers.remove(&name)?;
        if self.renderbuffer == name {
            self.renderbuffer = 0;
        }
        if self.orphan_attachments(GL_RENDERBUFFER, name, || Orphan::Renderbuffer(rb.clone())) {
            return None;
        }
        if let Some(handle) = rb.sibling {
            self.release_sibling(handle);
        }
        let exec = rb.exec();
        if let Some(exec) = exec {
            self.exec_renderbuffers.release();
            self.forget_exec(fb::RENDERBUFFER, exec);
        }
        exec
    }

    pub fn renderbuffer_exists(&self, name: GLuint) -> bool {
        self.renderbuffers.contains_key(&name)
    }

    /// `GL_RENDERBUFFER_BINDING`.
    pub fn renderbuffer_binding(&self) -> GLuint {
        self.renderbuffer
    }

    /// Renderbuffer `name`, which exists.
    pub fn renderbuffer(&self, name: GLuint) -> &Renderbuffer {
        &self.renderbuffers[&name]
    }

    /// Renderbuffer `name`, and the context's executor renderbuffer names.
    pub fn renderbuffer_and_names(&mut self, name: GLuint) -> (&mut Renderbuffer, &mut ExecNames) {
        (self.renderbuffers.get_mut(&name).expect("a bound name is a renderbuffer"), &mut self.exec_renderbuffers)
    }

    /// The executor renderbuffer names, for tests that fill the table.
    #[cfg(test)]
    pub(crate) fn exec_renderbuffers_mut(&mut self) -> &mut ExecNames {
        &mut self.exec_renderbuffers
    }

    #[cfg(test)]
    pub(crate) fn exec_framebuffers_mut(&mut self) -> &mut ExecNames {
        &mut self.exec_framebuffers
    }

    /// The image `a` attaches, if its object exists and holds one at the
    /// attached level (§4.4.5; ES 3.0.6 §4.4.4.1).
    pub(crate) fn attachment_image(&self, a: &Attachment) -> Option<Image> {
        let orphan = (a.orphan != 0).then(|| &self.orphans[&a.orphan].0);
        if a.kind == GL_RENDERBUFFER {
            let rb = match orphan {
                Some(Orphan::Renderbuffer(rb)) => rb,
                Some(Orphan::Texture(_)) => unreachable!("an orphan of the attachment's kind"),
                None => self.renderbuffers.get(&a.name)?,
            };
            let exec = rb.exec().map(|e| ExecImage {
                kind: fb::RENDERBUFFER, name: e, target: fb::RENDERBUFFER, level: 0, layer: None,
            });
            // Before glRenderbufferStorage the renderbuffer holds an image of
            // no size and no bits (ES 3.0.6 Table 6.15's initial values), which
            // its attachment's size queries answer as 0; a zero-size image is
            // attachment incomplete whatever it renders as.
            let renderable = if rb.stored() {
                super::framebuffer::renderbuffer_renderable(rb.format)
            } else {
                super::framebuffer::Renderable::Not
            };
            let component = super::framebuffer::renderbuffer_component(rb.format);
            let samples = rb.samples;
            return Some(Image { width: rb.width, height: rb.height, renderable, component, samples, exec });
        }
        let texture = match orphan {
            Some(Orphan::Texture(t)) => t,
            Some(Orphan::Renderbuffer(_)) => unreachable!("an orphan of the attachment's kind"),
            None => self.textures.get(&a.name)?,
        };
        let face = match a.face {
            GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                (a.face - GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize
            }
            _ => 0,
        };
        let level = texture.level(face, usize::try_from(a.level).ok()?)?;
        // ES 3.0.6 §4.4.4.1: a layer must be one the image has.
        if a.layered() && a.layer >= level.depth {
            return None;
        }
        // A sized image is what WebGL 2 holds for its GLES 2.0 pair when it
        // has one; any other is OpenGL ES 3.0's (`sized_renderable`).
        let renderable = match (level.es2_pair(), level.sized()) {
            (Some((format, type_)), _) => super::framebuffer::texture_renderable(format, type_),
            (None, Some(sized)) => super::framebuffer::sized_renderable(sized, self.api == Api::Es3),
            (None, None) => Renderable::Not,
        };
        let component = match (level.sized(), level.es2_pair()) {
            (Some(sized), _) => super::framebuffer::sized_component(sized),
            (None, Some((_, type_))) => super::framebuffer::type_component(type_),
            (None, None) => GL_UNSIGNED_NORMALIZED_EXT,
        };
        let exec = texture.exec().map(|e| ExecImage {
            kind: fb::TEXTURE,
            name: e,
            target: a.face,
            level: a.level,
            layer: a.layered().then_some(a.layer),
        });
        Some(Image { width: level.width, height: level.height, renderable, component, samples: 0, exec })
    }

    /// Framebuffer object `name`'s images by point, once each is
    /// attachment complete (§4.4.5; ES 3.0.6 §4.4.4.1), or the status that
    /// says why not (ES 3.0.6 §4.4.4.2).
    fn complete_images(&self, name: GLuint) -> Result<[Option<Image>; 6], GLenum> {
        let f = &self.framebuffers[&name];
        let mut images = [None; 6];
        for (i, p) in f.points.iter().enumerate() {
            let Some(a) = p else { continue };
            // A missing image: the object holds none at the attached
            // level, or not the attached layer.
            let image = self.attachment_image(a).ok_or(GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT)?;
            if image.width == 0 || image.height == 0 || !image.renderable.fits(i) {
                return Err(GL_FRAMEBUFFER_INCOMPLETE_ATTACHMENT);
            }
            images[i] = Some(image);
        }
        let mut sizes = images.iter().flatten().map(|i| (i.width, i.height));
        let Some(first) = sizes.next() else { return Err(GL_FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT) };
        // ES 3.0.6 §4.4.4.2: every image has the same sample count.
        let mut samples = images.iter().flatten().map(|i| i.samples);
        let one = samples.next();
        if samples.any(|s| Some(s) != one) {
            return Err(super::es3::GL_FRAMEBUFFER_INCOMPLETE_MULTISAMPLE);
        }
        if sizes.any(|s| s != first) {
            // GLES 2.0 §4.4.5 requires one size. ES 3.0 does not, and
            // WebGL 2 still refuses attachments of different sizes
            // (FRAMEBUFFER_INCOMPLETE_DIMENSIONS), so an ES 3.0 context
            // reports the combination as one it does not support.
            return Err(match self.api {
                Api::Es2 => GL_FRAMEBUFFER_INCOMPLETE_DIMENSIONS,
                Api::Es3 => GL_FRAMEBUFFER_UNSUPPORTED,
            });
        }
        // ES 3.0.6 §4.4.4.2 (and WebGL 2): depth and stencil attachments,
        // if both are present, are the same image. No GLES 2.0 image is
        // both, so there every such framebuffer is unsupported. WebGL 2
        // does not render to RGB half floats.
        let same = match (f.points[super::framebuffer::DEPTH_POINT], f.points[super::framebuffer::STENCIL_POINT]) {
            (Some(d), Some(s)) => d == s,
            _ => true,
        };
        if !same
            || images.iter().flatten().any(|i| i.renderable == Renderable::UnsupportedColor)
        {
            return Err(GL_FRAMEBUFFER_UNSUPPORTED);
        }
        Ok(images)
    }

    /// `glCheckFramebufferStatus` of framebuffer `name` (§4.4.5): the
    /// default one is complete with a surface and undefined without one
    /// (GL_OES_surfaceless_context, ES 3.0.6 `GL_FRAMEBUFFER_UNDEFINED`).
    pub fn framebuffer_status_of(&self, name: GLuint) -> GLenum {
        if name == 0 {
            return if self.surface.is_some() {
                GL_FRAMEBUFFER_COMPLETE
            } else {
                super::framebuffer::GL_FRAMEBUFFER_UNDEFINED_OES
            };
        }
        match self.complete_images(name) {
            Ok(_) => GL_FRAMEBUFFER_COMPLETE,
            Err(status) => status,
        }
    }

    /// The draw framebuffer's status.
    pub fn framebuffer_status(&self) -> GLenum {
        self.framebuffer_status_of(self.framebuffer)
    }

    /// The size of framebuffer `name`, if it is complete.
    pub(crate) fn size_of(&self, name: GLuint) -> Option<(i32, i32)> {
        if name == 0 {
            return self.surface();
        }
        let images = self.complete_images(name).ok()?;
        images.iter().flatten().next().map(|i| (i.width, i.height))
    }

    /// The sample count of framebuffer `name` (`GL_SAMPLES`), if it is
    /// complete: its images', and the surface's config's for the default
    /// one (`EGL_SAMPLES`, 0 single-sampled).
    pub fn samples_of(&self, name: GLuint) -> Option<i32> {
        if name == 0 {
            return self.surface.map(|s| s.samples);
        }
        let images = self.complete_images(name).ok()?;
        images.iter().flatten().next().map(|i| i.samples)
    }

    /// The read framebuffer is a complete, multisampled framebuffer
    /// object: ES 3.0.6 §4.3.2 and §3.8.5 refuse to read or copy from it.
    /// Both refusals name a nonzero read framebuffer binding only; a
    /// multisampled default framebuffer is read and copied resolved (EGL
    /// 1.5 §3.4, the multisample buffer).
    pub fn read_multisampled(&self) -> bool {
        self.read_framebuffer != 0 && self.samples_of(self.read_framebuffer).is_some_and(|s| s > 0)
    }

    /// The default framebuffer is the read framebuffer and is
    /// multisampled: reads and copies of it read its resolved samples.
    pub fn read_default_multisampled(&self) -> bool {
        self.read_framebuffer == 0 && self.samples_of(0).is_some_and(|s| s > 0)
    }

    /// `size_of`, for a record that names framebuffer `name`.
    pub fn framebuffer_size(&self, name: GLuint) -> Option<(i32, i32)> {
        self.size_of(name)
    }

    /// The window surface's height, if the default framebuffer is one
    /// (`flip_height`, whatever is bound).
    pub fn window_height(&self) -> Option<i32> {
        self.window_height
    }

    /// The size of the draw framebuffer, if it is complete.
    pub fn target_size(&self) -> Option<(i32, i32)> {
        self.size_of(self.framebuffer)
    }

    /// The size of the read framebuffer, if it is complete.
    pub fn read_target_size(&self) -> Option<(i32, i32)> {
        self.size_of(self.read_framebuffer)
    }

    /// The default framebuffer's color buffer: RGBA8, fixed point.
    const SURFACE_COLOR: Color = Color {
        format: GL_RGBA,
        type_: GL_UNSIGNED_BYTE,
        bits: [8; 4],
        class: super::framebuffer::ColorClass::Fixed,
        bgra: false,
        srgb: false,
        es2: true,
    };

    /// The color buffer each fragment color `i` is written to (ES 3.0.6
    /// §4.2.1), once the draw framebuffer is complete: `None` where the
    /// draw buffer is `GL_NONE` or names a point with no image. An OpenGL
    /// ES 2.0 context writes fragment color 0 to its one color buffer.
    pub fn draw_colors(&self) -> [Option<Color>; DRAW_BUFFERS] {
        let mut out = [None; DRAW_BUFFERS];
        if self.framebuffer == 0 {
            if self.surface.is_some() && self.default_buffers.draw[0] == GL_BACK {
                out[0] = Some(Self::SURFACE_COLOR);
            }
            return out;
        }
        let Ok(images) = self.complete_images(self.framebuffer) else { return out };
        let buffers = self.framebuffers[&self.framebuffer].buffers;
        for (i, slot) in out.iter_mut().enumerate() {
            if buffers.draw[i] != GL_NONE {
                *slot = images[super::framebuffer::color_point(i)].and_then(|i| i.color());
            }
        }
        out
    }

    /// Whether the color buffers drawn to are floating point
    /// (`GL_EXT_color_buffer_half_float`, `GL_EXT_color_buffer_float`):
    /// some is, and none is fixed-point. A draw into one neither clamps
    /// the fragment color (§3.8.2) nor the blend color (§4.1.6).
    pub fn draw_target_float(&self) -> bool {
        use super::framebuffer::ColorClass;
        let colors = self.draw_colors();
        let has = |class| colors.iter().flatten().any(|c| c.class == class);
        has(ColorClass::Float) && !has(ColorClass::Fixed)
    }

    /// The mask of draw buffers whose color GL clamps to [0, 1] before
    /// blending and storing it (ES 3.0.6 §4.1.7): bit `i` set unless draw
    /// buffer `i` is floating point. The fragment wrapper of a GLSL ES
    /// 3.00 program reads it (`kandelo_glsl::FLIP_UNIFORM`); only its
    /// float outputs use it, so integer and absent buffers may be set.
    pub fn draw_clamp_mask(&self) -> u32 {
        let float = |c: &Color| c.class == super::framebuffer::ColorClass::Float;
        let colors = self.draw_colors();
        colors.iter().enumerate().filter(|(_, c)| !c.as_ref().is_some_and(float)).fold(0, |m, (i, _)| m | 1 << i)
    }

    /// Whether blending is enabled (`GL_BLEND`).
    pub fn blend_enabled(&self) -> bool {
        self.blend
    }

    /// Whether the folded blend factor (`blend_fold`) would differ between
    /// draw buffers: blending folds a constant factor, the blend color is
    /// outside [0, 1], and both fixed-point draw buffers, which clamp it
    /// (§4.1.6), and floating-point ones, which do not, are drawn to. One
    /// factor uniform serves every output, so such a draw is not
    /// implemented.
    pub fn blend_fold_split(&self) -> bool {
        use super::framebuffer::ColorClass;
        let func = [self.blend_src[0], self.blend_dst[0], self.blend_src[1], self.blend_dst[1]];
        let in_range = self.blend_color.iter().all(|v| (0.0..=1.0).contains(v));
        if !self.blend || !draw::constant_blend_conflict(func) || in_range {
            return false;
        }
        let colors = self.draw_colors();
        let has = |class| colors.iter().flatten().any(|c| c.class == class);
        has(ColorClass::Float) && has(ColorClass::Fixed)
    }

    /// The read framebuffer's read buffer (ES 3.0.6 §4.3.1), if the read
    /// framebuffer is complete and it selects a color image: the default
    /// framebuffer's surfaces are RGBA8.
    pub fn read_color(&self) -> Option<Color> {
        let read = self.read_buffers().read;
        if self.read_framebuffer == 0 {
            return self.surface.filter(|_| read == GL_BACK).map(|_| Self::SURFACE_COLOR);
        }
        let i = read.checked_sub(GL_COLOR_ATTACHMENT0).filter(|&i| (i as usize) < COLOR_ATTACHMENTS)?;
        self.complete_images(self.read_framebuffer).ok()?[super::framebuffer::color_point(i as usize)]?.color()
    }

    /// The buffer at point `point` (`fb::ATTACHMENTS` order) of
    /// framebuffer `name`, complete, that a blit reads or writes: the
    /// default framebuffer's color buffer at point 0, and its depth and
    /// stencil buffers where the surface has bits of them.
    pub(crate) fn blit_buffer(&self, name: GLuint, point: usize) -> Option<BlitBuffer> {
        use super::framebuffer::{DEPTH_POINT, STENCIL_POINT};
        if name == 0 {
            let s = self.surface?;
            let renderable = match point {
                0 => Renderable::Color(Self::SURFACE_COLOR),
                DEPTH_POINT | STENCIL_POINT if s.depth_bits > 0 && s.stencil_bits > 0 => {
                    Renderable::DepthStencil(s.depth_bits, s.stencil_bits)
                }
                DEPTH_POINT if s.depth_bits > 0 => Renderable::Depth(s.depth_bits),
                STENCIL_POINT if s.stencil_bits > 0 => Renderable::Stencil(s.stencil_bits),
                _ => return None,
            };
            return Some(BlitBuffer { renderable, image: BlitImage::Surface(point) });
        }
        let image = self.complete_images(name).ok()?[point]?;
        let a = self.framebuffers[&name].points[point]?;
        let storage = if a.kind == GL_RENDERBUFFER {
            match (a.orphan != 0).then(|| &self.orphans[&a.orphan].0) {
                Some(Orphan::Renderbuffer(rb)) => rb.storage(),
                Some(Orphan::Texture(_)) => unreachable!("an orphan of the attachment's kind"),
                None => self.renderbuffers.get(&a.name)?.storage(),
            }
        } else {
            match (a.orphan != 0).then(|| &self.orphans[&a.orphan].0) {
                Some(Orphan::Texture(t)) => t.storage(),
                Some(Orphan::Renderbuffer(_)) => unreachable!("an orphan of the attachment's kind"),
                None => self.textures.get(&a.name)?.storage(),
            }
        };
        let at = (a.face, a.level, a.layer);
        Some(BlitBuffer { renderable: image.renderable, image: BlitImage::Object(storage, at) })
    }

    /// The read framebuffer's read buffer, as a blit reads it, if it
    /// selects an image (ES 3.0.6 §4.3.3).
    pub(crate) fn blit_read_color(&self) -> Option<BlitBuffer> {
        self.blit_buffer(self.read_framebuffer, self.read_color_point()?)
    }

    /// The attachment point the read framebuffer's read buffer selects.
    fn read_color_point(&self) -> Option<usize> {
        match self.read_buffers().read {
            GL_BACK => Some(0),
            read => {
                let i = read.checked_sub(GL_COLOR_ATTACHMENT0).filter(|&i| (i as usize) < COLOR_ATTACHMENTS)?;
                Some(super::framebuffer::color_point(i as usize))
            }
        }
    }

    /// The single-sampled images a blit copies the read framebuffer into
    /// before it blits that copy onto its destination
    /// (`kgpu_stream::BlitResolve`): the executor format of the read
    /// buffer's image and of the depth and stencil points', for the bits
    /// of `mask` (each one the framebuffer has; 0 for one no renderbuffer
    /// can hold), `width` by `height`.
    pub(crate) fn blit_copy(&self, mask: GLbitfield, width: i32, height: i32) -> kgpu_stream::BlitResolve {
        use super::framebuffer::{DEPTH_POINT, STENCIL_POINT};
        let name = self.read_framebuffer;
        let pick = |bit: GLbitfield, point: Option<usize>| {
            if mask & bit != 0 { point.and_then(|p| self.copy_format(name, p)).unwrap_or(0) } else { 0 }
        };
        kgpu_stream::BlitResolve {
            width,
            height,
            color: pick(GL_COLOR_BUFFER_BIT, self.read_color_point()),
            depth: pick(GL_DEPTH_BUFFER_BIT, Some(DEPTH_POINT)),
            stencil: pick(GL_STENCIL_BUFFER_BIT, Some(STENCIL_POINT)),
        }
    }

    /// The renderbuffer format the executor copies the image at `point` of
    /// framebuffer `name` into for a blit: a renderbuffer's own, a texture
    /// image's sized format or its pair's, the surface's buffers'.
    fn copy_format(&self, name: GLuint, point: usize) -> Option<GLenum> {
        use super::framebuffer::{DEPTH_POINT, STENCIL_POINT, exec_renderbuffer_format};
        if name == 0 {
            let s = self.surface?;
            return match point {
                // The surface's own storage: a resolve from a multisampled
                // window copies its samples into an image of the same
                // format, which WebGL 2 requires.
                0 if s.alpha_bits == 0 => Some(fb::RGB8),
                0 => Some(fb::RGBA8),
                DEPTH_POINT | STENCIL_POINT if s.depth_bits > 0 && s.stencil_bits > 0 => {
                    Some(kgpu_stream::tex::DEPTH24_STENCIL8)
                }
                DEPTH_POINT if s.depth_bits > 16 => Some(kgpu_stream::tex::DEPTH_COMPONENT24),
                DEPTH_POINT if s.depth_bits > 0 => Some(fb::DEPTH_COMPONENT16),
                STENCIL_POINT if s.stencil_bits > 0 => Some(fb::STENCIL_INDEX8),
                _ => None,
            };
        }
        let a = self.framebuffers[&name].points[point]?;
        let orphan = (a.orphan != 0).then(|| &self.orphans[&a.orphan].0);
        if a.kind == GL_RENDERBUFFER {
            let rb = match orphan {
                Some(Orphan::Renderbuffer(rb)) => rb,
                Some(Orphan::Texture(_)) => unreachable!("an orphan of the attachment's kind"),
                None => self.renderbuffers.get(&a.name)?,
            };
            return Some(exec_renderbuffer_format(rb.format));
        }
        let texture = match orphan {
            Some(Orphan::Texture(t)) => t,
            Some(Orphan::Renderbuffer(_)) => unreachable!("an orphan of the attachment's kind"),
            None => self.textures.get(&a.name)?,
        };
        let face = match a.face {
            GL_TEXTURE_CUBE_MAP_POSITIVE_X..=GL_TEXTURE_CUBE_MAP_NEGATIVE_Z => {
                (a.face - GL_TEXTURE_CUBE_MAP_POSITIVE_X) as usize
            }
            _ => 0,
        };
        let level = texture.level(face, usize::try_from(a.level).ok()?)?;
        let format = match level.sized() {
            Some(sized) => sized.internalformat,
            None => {
                let desc = kgpu_stream::ImageDesc { width: 0, height: 0, format: level.format, type_: level.type_ };
                kgpu_stream::img::renderbuffer_format(&desc)?
            }
        };
        Some(exec_renderbuffer_format(format)).filter(|&f| fb::renderbuffer_format_since(f).is_some())
    }

    /// The draw framebuffer's draw buffers that select an image, as a
    /// blit writes them.
    pub(crate) fn blit_draw_colors(&self) -> Vec<BlitBuffer> {
        let draw = self.color_buffers().draw;
        draw.iter()
            .filter_map(|&b| match b {
                GL_BACK => Some(0),
                GL_NONE => None,
                _ => Some(super::framebuffer::color_point(b.wrapping_sub(GL_COLOR_ATTACHMENT0) as usize)),
            })
            .filter_map(|point| self.blit_buffer(self.framebuffer, point))
            .collect()
    }

    /// `sync_framebuffer` of framebuffer `name` (complete) for a record
    /// that names it rather than binding it: its executor name, 0 for the
    /// default framebuffer.
    pub fn sync_named(&mut self, name: GLuint, out: &mut Vec<Command>) -> Result<u32, GLenum> {
        if name == 0 { Ok(0) } else { self.sync_framebuffer(name, out) }
    }

    /// The read framebuffer's read buffer is image `face` (a cube face,
    /// `GL_TEXTURE_2D`, or for a layer `GL_TEXTURE_3D` or
    /// `GL_TEXTURE_2D_ARRAY`) at `level` and `layer` (0 for a 2D image) of
    /// texture `name` (a copy into it would read itself).
    pub fn read_attachment_is(&self, name: GLuint, face: GLenum, level: i32, layer: i32) -> bool {
        let read = self.read_buffers().read;
        let Some(i) = read.checked_sub(GL_COLOR_ATTACHMENT0).filter(|&i| (i as usize) < COLOR_ATTACHMENTS) else {
            return false;
        };
        self.read_framebuffer != 0
            && self.framebuffers[&self.read_framebuffer].points[super::framebuffer::color_point(i as usize)]
                .is_some_and(|a| {
                    a.orphan == 0
                        && a.kind == GL_TEXTURE
                        && a.name == name
                        && a.face == face
                        && a.level == level
                        && a.layer == layer
                })
    }

    /// The commands that make the executor's framebuffer object for
    /// framebuffer `name` (complete) hold what it holds: its executor
    /// framebuffer once (`GL_OUT_OF_MEMORY` past `fb::MAX_FRAMEBUFFERS`),
    /// each point that differs from what the executor holds, and its draw
    /// and read buffers when they changed. Returns its executor name.
    fn sync_framebuffer(&mut self, name: GLuint, out: &mut Vec<Command>) -> Result<u32, GLenum> {
        let images = self.complete_images(name).expect("the caller checked completeness");
        let want = images.map(|i| i.map(|i| i.exec.expect("an image with an area has an executor object")));
        let names = &mut self.exec_framebuffers;
        let f = self.framebuffers.get_mut(&name).expect("a framebuffer object");
        let exec = match f.exec() {
            Some(exec) => exec,
            None => {
                if names.full() {
                    return Err(GL_OUT_OF_MEMORY);
                }
                let exec = names.take();
                f.set_exec(exec);
                out.push(Command::FramebufferCreate { framebuffer: exec });
                exec
            }
        };
        for (i, sent) in f.sent_mut().iter_mut().enumerate() {
            if *sent != want[i] {
                out.push(ExecImage::attach(want[i], exec, i));
                *sent = want[i];
            }
        }
        let buffers = f.buffers.exec();
        let sent = f.sent_buffers_mut();
        if *sent != buffers {
            out.push(Command::FramebufferBuffers { framebuffer: exec, draw: buffers.0, read: buffers.1 });
            *sent = buffers;
        }
        Ok(exec)
    }

    /// The commands that make the executor target framebuffer `name`,
    /// which is complete (`framebuffer` module docs): for a framebuffer
    /// object, `sync_framebuffer`'s and the bind; for the default one, the
    /// bind of 0.
    fn sync_target_of(&mut self, name: GLuint) -> Result<Vec<Command>, GLenum> {
        let mut out = Vec::new();
        let exec = if name == 0 { 0 } else { self.sync_framebuffer(name, &mut out)? };
        if self.sent_framebuffer != exec {
            out.push(Command::FramebufferBind { framebuffer: exec });
            self.sent_framebuffer = exec;
        }
        Ok(out)
    }

    /// `sync_target_of` the draw framebuffer, which draws and clears
    /// write.
    pub fn sync_target(&mut self) -> Result<Vec<Command>, GLenum> {
        self.sync_target_of(self.framebuffer)
    }

    /// `sync_target_of` the read framebuffer, which reads and copies read.
    pub fn sync_read_target(&mut self) -> Result<Vec<Command>, GLenum> {
        self.sync_target_of(self.read_framebuffer)
    }

    /// `GL_FRAMEBUFFER_BINDING`, the draw framebuffer.
    pub fn framebuffer_binding(&self) -> GLuint {
        self.framebuffer
    }

    /// `GL_READ_FRAMEBUFFER_BINDING`.
    pub fn read_framebuffer_binding(&self) -> GLuint {
        self.read_framebuffer
    }

    /// `glGetFramebufferAttachmentParameteriv` of the default framebuffer's
    /// point `i` (`GL_BACK`, `GL_DEPTH` or `GL_STENCIL`) in an ES 3.0
    /// context (ES 3.0.6 §6.1.13): `GL_FRAMEBUFFER_DEFAULT` and the
    /// surface's sizes, component type and encoding, and no object name
    /// (`GL_INVALID_ENUM`); with no surface, or a buffer of no bits, the
    /// object type `GL_NONE`, its name 0 and every other pname
    /// `GL_INVALID_OPERATION`.
    pub fn default_attachment_parameter(&self, i: usize, pname: GLenum) -> Result<GLint, GLenum> {
        use super::es3::{
            GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING, GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE,
            GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE, GL_FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE, GL_FRAMEBUFFER_DEFAULT,
            GL_UNSIGNED_NORMALIZED,
        };
        use super::framebuffer::{DEPTH_POINT, STENCIL_POINT};
        let fbs = self.snapshot();
        let bits = match i {
            DEPTH_POINT => fbs.depth,
            STENCIL_POINT => fbs.stencil,
            _ => fbs.color.iter().sum(),
        };
        if self.surface.is_none() || bits == 0 {
            return match pname {
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => Ok(GL_NONE as GLint),
                GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => Ok(0),
                _ => Err(GL_INVALID_OPERATION),
            };
        }
        let sizes = match i {
            DEPTH_POINT => [0, 0, 0, 0, fbs.depth, 0],
            STENCIL_POINT => [0, 0, 0, 0, 0, fbs.stencil],
            _ => [fbs.color[0], fbs.color[1], fbs.color[2], fbs.color[3], 0, 0],
        };
        Ok(match pname {
            GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => GL_FRAMEBUFFER_DEFAULT as GLint,
            GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE..=GL_FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => {
                sizes[(pname - GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE) as usize]
            }
            GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => {
                (if i == STENCIL_POINT { GL_UNSIGNED_INT } else { GL_UNSIGNED_NORMALIZED }) as GLint
            }
            GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => GL_LINEAR as GLint,
            // §6.1.13 gives an attachment of type FRAMEBUFFER_DEFAULT no
            // object name (only renderbuffers and textures have one) and
            // no texture pnames: "any combination of framebuffer type and
            // pname not described above" is GL_INVALID_ENUM.
            _ => return Err(GL_INVALID_ENUM),
        })
    }

    /// `name` is a texture object: bound at least once, and not deleted.
    pub fn texture_exists(&self, name: GLuint) -> bool {
        self.textures.contains_key(&name)
    }

    /// The draw framebuffer, which draws and clears target, is complete
    /// (§4.4.5; ES 3.0.6 §4.4.4.2).
    pub fn framebuffer_complete(&self) -> bool {
        self.framebuffer_status() == GL_FRAMEBUFFER_COMPLETE
    }

    /// The read framebuffer, which reads and copies read, is complete.
    pub fn read_framebuffer_complete(&self) -> bool {
        self.framebuffer_status_of(self.read_framebuffer) == GL_FRAMEBUFFER_COMPLETE
    }

    /// EGL 1.5 §3.7.3: the first time the context is made current, the
    /// viewport and scissor box become the draw surface's size, or 0x0
    /// surfaceless.
    pub fn first_bind(&mut self, width: i32, height: i32) {
        self.viewport = [0, 0, width, height];
        self.scissor_box = [0, 0, width, height];
    }

    /// The context is now current with this draw surface, or surfaceless.
    pub fn bind_surface(&mut self, surface: Option<SurfaceInfo>) {
        self.surface = surface;
    }

    /// What the framebuffer queries of §4.4.6 and §4.3.1 read, from one
    /// look at the current framebuffer: the default one's are the
    /// surface's (RGBA8888 and its config's depth and stencil; surfaceless
    /// there is no color buffer), a complete framebuffer object's are its
    /// images', and an incomplete one has none (§4.4.6 leaves those
    /// undefined). The read pair is the color buffer's own, if there is
    /// one.
    fn snapshot(&self) -> FramebufferSnapshot {
        let none = FramebufferSnapshot { color: [0; 4], depth: 0, stencil: 0, read: None };
        if self.framebuffer == 0 {
            return match self.surface {
                Some(s) => FramebufferSnapshot {
                    color: [8, 8, 8, s.alpha_bits],
                    depth: s.depth_bits,
                    stencil: s.stencil_bits,
                    read: self.read_color().map(|c| c.read_pair()),
                },
                None => none,
            };
        }
        let Ok(images) = self.complete_images(self.framebuffer) else { return none };
        let sizes = |i: Option<Image>| i.map_or([0; 6], |i| i.renderable.sizes());
        let color = sizes(images[0]);
        // The read pair is the read framebuffer's read buffer's (ES 3.0.6
        // §4.3.2), the same buffer in an OpenGL ES 2.0 context.
        let read = self.read_color().map(|c| c.read_pair());
        FramebufferSnapshot {
            color: [color[0], color[1], color[2], color[3]],
            depth: sizes(images[super::framebuffer::DEPTH_POINT])[4],
            stencil: sizes(images[super::framebuffer::STENCIL_POINT])[5],
            read,
        }
    }

    // --- Setters (§2-§4), each after the no-context check. -------------

    /// `glViewport`.
    pub fn set_viewport(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if w < 0 || h < 0 {
            return self.set_error(GL_INVALID_VALUE);
        }
        // §2.12.1: clamped to GL_MAX_VIEWPORT_DIMS when specified.
        self.viewport = [x, y, w.min(MAX_VIEWPORT_DIM), h.min(MAX_VIEWPORT_DIM)];
    }

    /// `glClearColor`: with `GL_EXT_color_buffer_half_float` the
    /// components "are stored as floating-point values" (its §4.2.3), so a
    /// floating-point color buffer clears to them unclamped, and a
    /// fixed-point one clamps each to [0, 1] when it is cleared (WebGL 2
    /// does both). NaN is stored as 0, a Kandelo choice GLES leaves open.
    pub fn set_clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color = [r, g, b, a].map(|v| if v.is_nan() { 0.0 } else { v });
    }

    /// `glEnable` (`on`) and `glDisable` (§2.11, §3.4-§4.1).
    pub fn enable(&mut self, cap: GLenum, on: bool) {
        match self.capability(cap) {
            Some(flag) => *flag = on,
            None => self.set_error(GL_INVALID_ENUM),
        }
    }

    /// Whether ES 3.0's fixed-index primitive restart is on (always off
    /// in an ES 2.0 context, which cannot enable it).
    pub fn primitive_restart(&self) -> bool {
        self.primitive_restart
    }

    /// Whether ES 3.0's `GL_RASTERIZER_DISCARD` is on (always off in an
    /// ES 2.0 context, which cannot enable it).
    pub fn rasterizer_discard(&self) -> bool {
        self.rasterizer_discard
    }

    /// `glIsEnabled` (§6.1.1).
    pub fn is_enabled(&mut self, cap: GLenum) -> GLboolean {
        match self.capability(cap) {
            Some(flag) => {
                if *flag {
                    GL_TRUE
                } else {
                    GL_FALSE
                }
            }
            None => {
                self.unknown_enum(cap);
                GL_FALSE
            }
        }
    }

    fn capability(&mut self, cap: GLenum) -> Option<&mut bool> {
        Some(match cap {
            GL_CULL_FACE => &mut self.cull_face,
            GL_POLYGON_OFFSET_FILL => &mut self.polygon_offset_fill,
            GL_SAMPLE_ALPHA_TO_COVERAGE => &mut self.sample_alpha_to_coverage,
            GL_SAMPLE_COVERAGE => &mut self.sample_coverage,
            GL_SCISSOR_TEST => &mut self.scissor_test,
            GL_STENCIL_TEST => &mut self.stencil_test,
            GL_DEPTH_TEST => &mut self.depth_test,
            GL_BLEND => &mut self.blend,
            GL_DITHER => &mut self.dither,
            super::es3::GL_PRIMITIVE_RESTART_FIXED_INDEX if self.api == Api::Es3 => &mut self.primitive_restart,
            super::es3::GL_RASTERIZER_DISCARD if self.api == Api::Es3 => &mut self.rasterizer_discard,
            _ => return None,
        })
    }

    /// `glBlendColor`: with `GL_EXT_color_buffer_half_float` the constant
    /// color is no longer clamped when specified (its §4.1.6), so it is
    /// stored and queried as given, and clamped to [0, 1] when a draw
    /// blends into a fixed-point color buffer (`blend_color_for_target`).
    /// NaN is stored as 0, as `glClearColor`'s.
    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.blend_color = [r, g, b, a].map(|v| if v.is_nan() { 0.0 } else { v });
    }

    /// The constant blend color a draw into the color buffers drawn to
    /// uses: clamped to [0, 1] for fixed-point buffers (§4.1.6), as given
    /// for floating-point ones (`blend_fold_split` refuses a draw into
    /// both where the two differ).
    fn blend_color_for_target(&self) -> [f32; 4] {
        if self.draw_target_float() { self.blend_color } else { self.blend_color.map(clampf) }
    }

    /// `glBlendEquation` and `glBlendEquationSeparate`.
    pub fn blend_equation_separate(&mut self, rgb: GLenum, alpha: GLenum) {
        let es3 = self.api == Api::Es3;
        let ok = |e: GLenum| BLEND_EQUATIONS.contains(&e) || (es3 && matches!(e, super::es3::GL_MIN | super::es3::GL_MAX));
        if !ok(rgb) || !ok(alpha) {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.blend_equation = [rgb, alpha];
    }

    /// `glBlendFunc` and `glBlendFuncSeparate` (Table 4.2).
    pub fn blend_func_separate(&mut self, src_rgb: GLenum, dst_rgb: GLenum, src_alpha: GLenum, dst_alpha: GLenum) {
        let es3 = self.api == Api::Es3;
        let src = |f: GLenum| BLEND_FACTORS.contains(&f) || f == GL_SRC_ALPHA_SATURATE;
        let dst = |f: GLenum| BLEND_FACTORS.contains(&f) || (es3 && f == GL_SRC_ALPHA_SATURATE);
        if !src(src_rgb) || !src(src_alpha) || !dst(dst_rgb) || !dst(dst_alpha) {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.blend_src = [src_rgb, src_alpha];
        self.blend_dst = [dst_rgb, dst_alpha];
    }

    /// `glCullFace` (§3.5.1).
    pub fn cull_face(&mut self, mode: GLenum) {
        if ![GL_FRONT, GL_BACK, GL_FRONT_AND_BACK].contains(&mode) {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.cull_face_mode = mode;
    }

    /// `glFrontFace` (§3.5.1).
    pub fn front_face(&mut self, mode: GLenum) {
        if mode != GL_CW && mode != GL_CCW {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.front_face = mode;
    }

    /// `glDepthFunc` (§4.1.5).
    pub fn depth_func(&mut self, func: GLenum) {
        if !COMPARE_FUNCS.contains(&func) {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.depth_func = func;
    }

    /// `glDepthMask` (§4.2.2).
    pub fn depth_mask(&mut self, flag: GLboolean) {
        self.depth_mask = boolean(flag);
    }

    /// `glColorMask` (§4.2.2).
    pub fn color_mask(&mut self, r: GLboolean, g: GLboolean, b: GLboolean, a: GLboolean) {
        self.color_mask = [r, g, b, a].map(boolean);
    }

    /// The depth range as set (`glDepthRangef`, clamped to [0, 1]):
    /// near, far.
    pub fn depth_range_set(&self) -> [f32; 2] {
        self.depth_range
    }

    /// `glDepthRangef` (§2.12.1): each clamped to [0, 1].
    pub fn depth_range(&mut self, near: f32, far: f32) {
        self.depth_range = [clampf(near), clampf(far)];
    }

    /// `glClearDepthf` (§4.2.3): clamped to [0, 1].
    pub fn clear_depth(&mut self, depth: f32) {
        self.clear_depth = clampf(depth);
    }

    /// `glClearStencil` (§4.2.3).
    pub fn clear_stencil(&mut self, s: GLint) {
        self.clear_stencil = s;
    }

    /// The faces `face` names: `[front, back]`.
    fn faces(face: GLenum) -> Option<[bool; 2]> {
        match face {
            GL_FRONT => Some([true, false]),
            GL_BACK => Some([false, true]),
            GL_FRONT_AND_BACK => Some([true, true]),
            _ => None,
        }
    }

    fn for_faces(&mut self, face: GLenum, valid: bool, f: impl Fn(&mut Stencil)) {
        let Some(faces) = Self::faces(face) else {
            return self.set_error(GL_INVALID_ENUM);
        };
        if !valid {
            return self.set_error(GL_INVALID_ENUM);
        }
        for (stencil, on) in self.stencil.iter_mut().zip(faces) {
            if on {
                f(stencil);
            }
        }
    }

    /// `glStencilFunc` (`GL_FRONT_AND_BACK`) and `glStencilFuncSeparate`
    /// (§4.1.4).
    pub fn stencil_func_separate(&mut self, face: GLenum, func: GLenum, reference: GLint, mask: GLuint) {
        self.for_faces(face, COMPARE_FUNCS.contains(&func), |s| {
            s.func = func;
            s.reference = reference;
            s.value_mask = mask;
        });
    }

    /// `glStencilOp` (`GL_FRONT_AND_BACK`) and `glStencilOpSeparate`.
    pub fn stencil_op_separate(&mut self, face: GLenum, fail: GLenum, depth_fail: GLenum, depth_pass: GLenum) {
        let valid = [fail, depth_fail, depth_pass].iter().all(|op| STENCIL_OPS.contains(op));
        self.for_faces(face, valid, |s| {
            s.fail = fail;
            s.depth_fail = depth_fail;
            s.depth_pass = depth_pass;
        });
    }

    /// `glStencilMask` (`GL_FRONT_AND_BACK`) and `glStencilMaskSeparate`
    /// (§4.2.2).
    pub fn stencil_mask_separate(&mut self, face: GLenum, mask: GLuint) {
        self.for_faces(face, true, |s| s.writemask = mask);
    }

    /// `glLineWidth` (§3.4): not positive is `GL_INVALID_VALUE`. The value
    /// is kept as given; rasterization clamps it to the aliased range.
    pub fn line_width(&mut self, width: f32) {
        // NaN is not greater than zero either.
        if !(width > 0.0) {
            return self.set_error(GL_INVALID_VALUE);
        }
        self.line_width = width;
    }

    /// `glPolygonOffset` (§3.5.2).
    pub fn polygon_offset(&mut self, factor: f32, units: f32) {
        self.polygon_offset = [factor, units];
    }

    /// `glSampleCoverage` (§4.1.3): the value clamped to [0, 1].
    pub fn sample_coverage(&mut self, value: f32, invert: bool) {
        self.sample_coverage_value = clampf(value);
        self.sample_coverage_invert = invert;
    }

    /// `glScissor` (§4.1.2).
    pub fn scissor(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if w < 0 || h < 0 {
            return self.set_error(GL_INVALID_VALUE);
        }
        self.scissor_box = [x, y, w, h];
    }

    /// `glHint` (§5.2), and `GL_OES_standard_derivatives`' hint.
    pub fn hint(&mut self, target: GLenum, mode: GLenum) {
        if ![GL_FASTEST, GL_NICEST, GL_DONT_CARE].contains(&mode) {
            return self.set_error(GL_INVALID_ENUM);
        }
        match target {
            GL_GENERATE_MIPMAP_HINT => self.generate_mipmap_hint = mode,
            GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES => self.derivative_hint = mode,
            _ => self.set_error(GL_INVALID_ENUM),
        }
    }

    /// `glPixelStorei` (§3.6.1, §4.3.1), with `GL_EXT_unpack_subimage`'s
    /// three, each in [0, ∞) (its Table 3.1 rows), which ES 3.0 makes core
    /// with the same values, and in an ES 3.0 context the image and pack
    /// parameters, also in [0, ∞) (ES 3.0.6 Table 3.1, §3.7.1). Model
    /// state only: an upload applies the unpack row parameters in its
    /// staging copy (`format::repack`), the image parameters only matter
    /// to 3D uploads, and `glReadPixels` places its rows by the pack
    /// parameters (`pack`).
    pub fn pixel_store(&mut self, pname: GLenum, param: GLint) {
        let es3 = self.api == Api::Es3;
        let (slot, valid) = match pname {
            GL_PACK_ALIGNMENT => (&mut self.pack_alignment, [1, 2, 4, 8].contains(&param)),
            GL_UNPACK_ALIGNMENT => (&mut self.unpack_alignment, [1, 2, 4, 8].contains(&param)),
            GL_UNPACK_ROW_LENGTH_EXT => (&mut self.unpack_row_length, param >= 0),
            GL_UNPACK_SKIP_ROWS_EXT => (&mut self.unpack_skip_rows, param >= 0),
            GL_UNPACK_SKIP_PIXELS_EXT => (&mut self.unpack_skip_pixels, param >= 0),
            super::es3::GL_UNPACK_IMAGE_HEIGHT if es3 => (&mut self.unpack_image_height, param >= 0),
            super::es3::GL_UNPACK_SKIP_IMAGES if es3 => (&mut self.unpack_skip_images, param >= 0),
            super::es3::GL_PACK_ROW_LENGTH if es3 => (&mut self.pack_row_length, param >= 0),
            super::es3::GL_PACK_SKIP_ROWS if es3 => (&mut self.pack_skip_rows, param >= 0),
            super::es3::GL_PACK_SKIP_PIXELS if es3 => (&mut self.pack_skip_pixels, param >= 0),
            _ => return self.unknown_enum(pname),
        };
        if !valid {
            return self.set_error(GL_INVALID_VALUE);
        }
        *slot = param;
    }

    /// `glActiveTexture` (§3.7): a unit below
    /// `GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`.
    pub fn active_texture(&mut self, texture: GLenum) {
        let unit = texture.wrapping_sub(GL_TEXTURE0) as usize;
        if unit >= TEXTURE_UNITS {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.active_texture = unit;
    }

    /// `glBindBuffer` (§2.9, ES 3.0.6 §2.10.1): binding an unused name
    /// creates the buffer. A name that is an orphan's key is unused: the
    /// orphan moves to another key first (`rekey_orphan_buffer`).
    pub fn bind_buffer(&mut self, target: GLenum, buffer: GLuint) {
        let general = self.general_slot(target);
        if !matches!(target, GL_ARRAY_BUFFER | GL_ELEMENT_ARRAY_BUFFER) && general.is_none() {
            return self.set_error(GL_INVALID_ENUM);
        }
        if self.orphan_buffers.contains_key(&buffer) {
            self.rekey_orphan_buffer(buffer);
        }
        match general {
            Some(slot) => self.general_buffers[slot] = buffer,
            None if target == GL_ARRAY_BUFFER => self.array_buffer = buffer,
            None => self.element_array_buffer = buffer,
        }
        if buffer != 0 && !self.buffers.contains_key(&buffer) {
            self.reserved_buffers.remove(&buffer);
            self.buffers.insert(buffer, Buffer::new());
        }
        // The bound vertex array object's element array binding may have
        // been an orphan's last holder.
        self.release_orphan_buffers();
    }

    /// The buffer bound to `target`, 0 for none, or `None` if `target` is
    /// not a buffer target of the context's version: `GL_ARRAY_BUFFER` or
    /// `GL_ELEMENT_ARRAY_BUFFER`, and ES 3.0's general targets. The
    /// element array binding of a vertex array object may hold an orphan's
    /// key: the object is still bound there (ES 3.0.6 Appendix D.1.2), so
    /// calls on the target act on it.
    pub fn buffer_binding(&self, target: GLenum) -> Option<GLuint> {
        match target {
            GL_ARRAY_BUFFER => Some(self.array_buffer),
            GL_ELEMENT_ARRAY_BUFFER => Some(self.element_array_buffer),
            _ => self.general_slot(target).map(|slot| self.general_buffers[slot]),
        }
    }

    /// `glBindBufferBase` (`range` `None`) and `glBindBufferRange` (ES
    /// 3.0.6 §2.10.1.1) in an ES 3.0 context: binds `buffer` to point
    /// `index` of `target`'s indexed bindings and to its general binding,
    /// creating a buffer for an unused name as `glBindBuffer` does.
    /// `GL_UNIFORM_BUFFER` and `GL_TRANSFORM_FEEDBACK_BUFFER` are the only
    /// indexed targets of ES 3.0, so any other is `GL_INVALID_ENUM`, and
    /// an index past the target's points `GL_INVALID_VALUE`. For a buffer,
    /// a range with a negative offset, a size of 0 or less, or an offset
    /// or size off the target's alignment (§2.12.6.5:
    /// `GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT` for the offset; §2.15.2: 4 for
    /// both) is `GL_INVALID_VALUE`. A transform feedback point of the
    /// bound object, while it is active, is `GL_INVALID_OPERATION`
    /// (§2.15.2), and the binding is the object's.
    pub fn bind_buffer_indexed(&mut self, target: GLenum, index: GLuint, buffer: GLuint, range: Option<(i64, i64)>) {
        let (points, alignment) = match target {
            super::es3::GL_UNIFORM_BUFFER => (UNIFORM_BUFFER_BINDINGS, (limits::UNIFORM_BUFFER_OFFSET_ALIGNMENT, 1)),
            super::es3::GL_TRANSFORM_FEEDBACK_BUFFER => (FEEDBACK_BUFFER_BINDINGS, (4, 4)),
            _ => return self.set_error(GL_INVALID_ENUM),
        };
        if index as usize >= points {
            return self.set_error(GL_INVALID_VALUE);
        }
        let (start, size) = match range {
            Some((offset, size)) if buffer != 0 => {
                let (offset_align, size_align) = (i64::from(alignment.0), i64::from(alignment.1));
                if offset < 0 || size <= 0 || offset % offset_align != 0 || size % size_align != 0 {
                    return self.set_error(GL_INVALID_VALUE);
                }
                (offset, size)
            }
            _ => (0, 0),
        };
        if target == super::es3::GL_TRANSFORM_FEEDBACK_BUFFER && self.feedback.active() {
            return self.set_error(GL_INVALID_OPERATION);
        }
        self.bind_buffer(target, buffer);
        let binding = IndexedBinding { buffer, start, size };
        match target {
            super::es3::GL_UNIFORM_BUFFER => self.uniform_buffers[index as usize] = binding,
            _ => self.feedback.set_point(index as usize, binding).expect("checked: not active"),
        }
    }

    /// `glGetIntegeri_v` and `glGetInteger64i_v` (ES 3.0.6 §6.1.2,
    /// §6.1.9) of `pname` at `index`, in an ES 3.0 context: the indexed
    /// uniform and transform feedback buffer bindings, their starts and
    /// sizes, which are all the indexed state ES 3.0 has. `Err` is the
    /// error: `GL_INVALID_ENUM` for another pname, `GL_INVALID_VALUE` for
    /// an index past the points.
    pub fn indexed_query(&self, pname: GLenum, index: GLuint) -> Result<i64, GLenum> {
        use super::es3::*;
        let points: &[IndexedBinding] = match pname {
            GL_UNIFORM_BUFFER_BINDING | GL_UNIFORM_BUFFER_START | GL_UNIFORM_BUFFER_SIZE => &self.uniform_buffers,
            GL_TRANSFORM_FEEDBACK_BUFFER_BINDING | GL_TRANSFORM_FEEDBACK_BUFFER_START
            | GL_TRANSFORM_FEEDBACK_BUFFER_SIZE => self.feedback.points(),
            _ => return Err(GL_INVALID_ENUM),
        };
        let binding = points.get(index as usize).ok_or(GL_INVALID_VALUE)?;
        Ok(match pname {
            // An unbound transform feedback object may hold an orphan.
            GL_UNIFORM_BUFFER_BINDING | GL_TRANSFORM_FEEDBACK_BUFFER_BINDING => {
                i64::from(self.buffer_name(binding.buffer))
            }
            GL_UNIFORM_BUFFER_START | GL_TRANSFORM_FEEDBACK_BUFFER_START => binding.start,
            _ => binding.size,
        })
    }

    /// The draw and read buffers of framebuffer `name`.
    fn buffers_of(&self, name: GLuint) -> &ColorBuffers {
        if name == 0 { &self.default_buffers } else { &self.framebuffers[&name].buffers }
    }

    fn buffers_of_mut(&mut self, name: GLuint) -> &mut ColorBuffers {
        match name {
            0 => &mut self.default_buffers,
            _ => &mut self.framebuffers.get_mut(&name).expect("bound").buffers,
        }
    }

    /// The draw framebuffer's draw and read buffers: its draw buffers are
    /// the ones `glDrawBuffers` sets and draws use (ES 3.0.6 §4.2.1).
    pub fn color_buffers(&self) -> &ColorBuffers {
        self.buffers_of(self.framebuffer)
    }

    /// The read framebuffer's: its read buffer is the one `glReadBuffer`
    /// sets and reads and copies use (ES 3.0.6 §4.3.1).
    pub fn read_buffers(&self) -> &ColorBuffers {
        self.buffers_of(self.read_framebuffer)
    }

    /// `glDrawBuffers` (ES 3.0.6 §4.2.1) in an ES 3.0 context, of the draw
    /// framebuffer, with `bufs`
    /// the caller's `n` values (`n` already in [0, `GL_MAX_DRAW_BUFFERS`]).
    /// A value other than `GL_BACK`, `GL_NONE` or a `GL_COLOR_ATTACHMENTi`
    /// below `GL_MAX_COLOR_ATTACHMENTS` is `GL_INVALID_ENUM`. The default
    /// framebuffer takes exactly one value, `GL_BACK` or `GL_NONE`, and a
    /// framebuffer object `GL_COLOR_ATTACHMENTi` or `GL_NONE` in place
    /// `i`; otherwise `GL_INVALID_OPERATION`. Fragment colors past `n` are
    /// written nowhere (`GL_NONE`).
    pub fn draw_buffers(&mut self, bufs: &[GLenum]) {
        let attachment = |b: GLenum| b.wrapping_sub(GL_COLOR_ATTACHMENT0) as usize;
        if bufs.iter().any(|&b| b != GL_BACK && b != GL_NONE && attachment(b) >= COLOR_ATTACHMENTS) {
            return self.set_error(GL_INVALID_ENUM);
        }
        let fits = if self.framebuffer == 0 {
            matches!(bufs, [GL_BACK | GL_NONE])
        } else {
            bufs.iter().enumerate().all(|(i, &b)| b == GL_NONE || attachment(b) == i)
        };
        if !fits {
            return self.set_error(GL_INVALID_OPERATION);
        }
        let draw = &mut self.buffers_of_mut(self.framebuffer).draw;
        *draw = [GL_NONE; DRAW_BUFFERS];
        draw[..bufs.len()].copy_from_slice(bufs);
    }

    /// `glReadBuffer` (ES 3.0.6 §4.3.1) in an ES 3.0 context, of the read
    /// framebuffer: `GL_BACK` or `GL_NONE` for the default framebuffer, and `GL_NONE` or a
    /// `GL_COLOR_ATTACHMENTi` for a framebuffer object. Another value of
    /// those is `GL_INVALID_OPERATION` (an attachment past
    /// `GL_MAX_COLOR_ATTACHMENTS` included), and any other value
    /// `GL_INVALID_ENUM`.
    pub fn read_buffer(&mut self, src: GLenum) {
        let attachment = src.wrapping_sub(GL_COLOR_ATTACHMENT0);
        // Table 4.3's names reach GL_COLOR_ATTACHMENT31.
        if src != GL_BACK && src != GL_NONE && attachment >= 32 {
            return self.set_error(GL_INVALID_ENUM);
        }
        let fits = match src {
            GL_NONE => true,
            GL_BACK => self.read_framebuffer == 0,
            _ => self.read_framebuffer != 0 && (attachment as usize) < COLOR_ATTACHMENTS,
        };
        if !fits {
            return self.set_error(GL_INVALID_OPERATION);
        }
        self.buffers_of_mut(self.read_framebuffer).read = src;
    }

    /// Whether the read framebuffer's read buffer selects an image to
    /// read: not `GL_NONE`, and for a framebuffer object a color point with
    /// an image. Reads from no image are `GL_INVALID_OPERATION` (ES 3.0.6
    /// §3.8.5, §4.3.2.1).
    pub fn read_buffer_has_image(&self) -> bool {
        let read = self.read_buffers().read;
        match read {
            GL_NONE => false,
            GL_BACK => self.read_framebuffer == 0,
            _ => read
                .checked_sub(GL_COLOR_ATTACHMENT0)
                .filter(|&i| (i as usize) < COLOR_ATTACHMENTS)
                .is_some_and(|i| {
                    self.framebuffers[&self.read_framebuffer].points[super::framebuffer::color_point(i as usize)]
                        .is_some()
                }),
        }
    }

    /// The default framebuffer is the draw framebuffer and its draw
    /// buffer is `GL_NONE`: draws and clears write no color. The executor
    /// targets a surface with its own color buffer always drawn, so the
    /// write is masked instead (`sync_clear_state`), which writes exactly
    /// nothing as GL_NONE does.
    pub fn default_draws_none(&self) -> bool {
        self.framebuffer == 0 && self.default_buffers.draw[0] == GL_NONE
    }

    /// `target`'s place in `general_buffers`, in an ES 3.0 context.
    fn general_slot(&self, target: GLenum) -> Option<usize> {
        if self.api != Api::Es3 {
            return None;
        }
        GENERAL_BUFFER_TARGETS.iter().position(|&(t, _)| t == target)
    }

    /// Buffer `name`, which is bound.
    pub fn buffer(&self, name: GLuint) -> &Buffer {
        &self.buffers[&name]
    }

    /// Buffer `name`, which is bound, and the executor's buffer names.
    pub fn buffer_and_names(&mut self, name: GLuint) -> (&mut Buffer, &mut ExecNames) {
        (self.buffers.get_mut(&name).expect("a bound name is a buffer"), &mut self.exec_buffers)
    }

    /// `name` is a buffer object: bound at least once, and not deleted.
    pub fn buffer_exists(&self, name: GLuint) -> bool {
        self.buffers.contains_key(&name) && !self.orphan_buffers.contains_key(&name)
    }

    /// The name a binding to buffer key `key` reports: for an orphan, the
    /// name it was deleted under. Deleting a buffer leaves the bindings of
    /// a vertex array object not bound untouched (ES 3.0.6 §2.10.1,
    /// Appendix D.1.2), so they still refer to the object by that name,
    /// even once a new buffer takes the name.
    pub(crate) fn buffer_name(&self, key: GLuint) -> GLuint {
        self.orphan_buffers.get(&key).copied().unwrap_or(key)
    }

    /// A key no buffer or orphan uses and no `glGenBuffers` holds.
    fn unused_buffer_name(&mut self) -> GLuint {
        let mut name = self.next_buffer_name;
        while name == 0 || self.buffers.contains_key(&name) || self.reserved_buffers.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next_buffer_name = name.wrapping_add(1);
        name
    }

    /// A name no buffer uses and no earlier `glGenBuffers` returned,
    /// reserved for it (§2.9). An orphan's key is skipped too, though it
    /// is not a name: `glBindBuffer` would have to move the orphan.
    pub fn reserve_buffer_name(&mut self) -> GLuint {
        let name = self.unused_buffer_name();
        self.reserved_buffers.insert(name);
        name
    }

    /// `glDeleteBuffers` of one name (§2.9, ES 3.0.6 Appendix D.1.2): the
    /// name is freed and every binding to it reverts to 0, in the context
    /// (every target) and in the bound vertex array object (each attribute
    /// array and the element array buffer). An orphan's key and an unused
    /// name are ignored. The executor buffers, the buffer's own and its
    /// widened copy's (`buffer::Widened`), are returned to destroy, unless
    /// a vertex array object not bound still holds the buffer: it lives on
    /// as an orphan, which that object keeps drawing from.
    pub fn delete_buffer(&mut self, name: GLuint) -> alloc::vec::Vec<u32> {
        self.reserved_buffers.remove(&name);
        if !self.buffer_exists(name) {
            return alloc::vec::Vec::new();
        }
        // Deleting a mapped buffer unmaps it (ES 3.0.6 §2.10.1), even if a
        // vertex array object keeps it as an orphan.
        self.buffers.get_mut(&name).expect("checked").drop_mapping();
        if self.array_buffer == name {
            self.array_buffer = 0;
        }
        for bound in &mut self.general_buffers {
            if *bound == name {
                *bound = 0;
            }
        }
        for binding in self.uniform_buffers.iter_mut() {
            if binding.buffer == name {
                *binding = IndexedBinding::default();
            }
        }
        self.feedback.unbind_buffer(name);
        rekey_bindings(&mut self.attribs, &mut self.element_array_buffer, name, 0);
        if self.vertex_arrays.values().any(|v| v.holds(name)) || self.feedback.holds(name) {
            self.orphan_buffers.insert(name, name);
            return alloc::vec::Vec::new();
        }
        let buffer = self.buffers.remove(&name).expect("checked");
        self.free_exec_buffers(&buffer)
    }

    /// Releases the executor names of `buffer`, its own and its widened
    /// copy's, and returns them to destroy.
    fn free_exec_buffers(&mut self, buffer: &Buffer) -> alloc::vec::Vec<u32> {
        let execs: alloc::vec::Vec<u32> = buffer.exec().into_iter().chain(buffer.widened().map(|w| w.exec)).collect();
        for _ in &execs {
            self.exec_buffers.release();
        }
        execs
    }

    /// Whether a vertex array object, bound or not, holds buffer key `key`.
    fn buffer_held(&self, key: GLuint) -> bool {
        self.element_array_buffer == key
            || self.attribs.iter().any(|a| a.buffer == key)
            || self.vertex_arrays.values().any(|v| v.holds(key))
            || self.feedback.holds(key)
    }

    /// Destroys each orphan no vertex array or transform feedback object
    /// holds any more: its executor buffers' destroy records are queued
    /// for `take_released`.
    pub(crate) fn release_orphan_buffers(&mut self) {
        if self.orphan_buffers.is_empty() {
            return;
        }
        let free: alloc::vec::Vec<GLuint> =
            self.orphan_buffers.keys().copied().filter(|&k| !self.buffer_held(k)).collect();
        for key in free {
            self.orphan_buffers.remove(&key);
            let buffer = self.buffers.remove(&key).expect("an orphan is in buffers");
            for exec in self.free_exec_buffers(&buffer) {
                self.released.push(Command::BufferDestroy { buffer: exec });
            }
        }
    }

    /// `glBindBuffer` of name `key`, which an orphan uses as its key: the
    /// name is unused (it was deleted), so the orphan moves to an unused
    /// key and every vertex array object's binding follows it, leaving the
    /// name free for a new buffer.
    fn rekey_orphan_buffer(&mut self, key: GLuint) {
        let to = self.unused_buffer_name();
        let buffer = self.buffers.remove(&key).expect("an orphan is in buffers");
        self.buffers.insert(to, buffer);
        let name = self.orphan_buffers.remove(&key).expect("an orphan");
        self.orphan_buffers.insert(to, name);
        rekey_bindings(&mut self.attribs, &mut self.element_array_buffer, key, to);
        for v in self.vertex_arrays.values_mut() {
            v.rekey(key, to);
        }
        self.feedback.rekey(key, to);
    }

    /// A name no vertex array object uses and no earlier
    /// `glGenVertexArrays` returned, reserved for it (ES 3.0.6 §2.10).
    pub fn reserve_vertex_array_name(&mut self) -> GLuint {
        let mut name = self.next_vertex_array_name;
        while name == 0 || self.vertex_array_exists(name) || self.reserved_vertex_arrays.contains(&name) {
            name = name.wrapping_add(1);
        }
        self.next_vertex_array_name = name.wrapping_add(1);
        self.reserved_vertex_arrays.insert(name);
        name
    }

    /// `glIsVertexArray` (ES 3.0.6 §6.1.10): `array` names a vertex array
    /// object, created by a bind and not deleted. A name `glGenVertexArrays`
    /// returned that was never bound is not one yet, and 0 never is.
    pub fn vertex_array_exists(&self, array: GLuint) -> bool {
        array != 0 && (array == self.vertex_array || self.vertex_arrays.contains_key(&array))
    }

    /// `glBindVertexArray` (ES 3.0.6 §2.10): the bound object's state is
    /// saved and `array`'s loaded, which a reserved name creates first. A
    /// name neither in use nor reserved is `GL_INVALID_OPERATION`. The
    /// executor is not told: the next draw brings it to the new state.
    pub fn bind_vertex_array(&mut self, array: GLuint) {
        if array == self.vertex_array {
            return;
        }
        let saved = match self.vertex_arrays.remove(&array) {
            Some(saved) => saved,
            None if self.reserved_vertex_arrays.remove(&array) => SAVED_VERTEX_ARRAY,
            None => return self.set_error(GL_INVALID_OPERATION),
        };
        let bound = SavedVertexArray { attribs: self.attribs, element_array_buffer: self.element_array_buffer };
        self.vertex_arrays.insert(self.vertex_array, bound);
        for (live, a) in self.attribs.iter_mut().zip(saved.attribs) {
            *live = Attrib { current: live.current, ..a };
        }
        self.element_array_buffer = saved.element_array_buffer;
        self.vertex_array = array;
    }

    /// `glDeleteVertexArrays` of one name (ES 3.0.6 §2.10): deleting the
    /// bound object binds the default one first; 0 and unused names are
    /// ignored, and a reserved name is freed. Orphans only the object held
    /// are destroyed.
    pub fn delete_vertex_array(&mut self, array: GLuint) {
        if array == 0 {
            return;
        }
        self.reserved_vertex_arrays.remove(&array);
        if array == self.vertex_array {
            self.bind_vertex_array(0);
        }
        if self.vertex_arrays.remove(&array).is_some() {
            self.release_orphan_buffers();
        }
    }

    /// The executor's buffer names: the draw-time staging buffers take
    /// theirs from the same table (`draw`), and tests fill it.
    pub(crate) fn exec_buffers_mut(&mut self) -> &mut ExecNames {
        &mut self.exec_buffers
    }

    /// Generic attribute `index`'s state; `index` is below
    /// `MAX_VERTEX_ATTRIBS`.
    pub(crate) fn attrib(&self, index: usize) -> Attrib {
        self.attribs[index]
    }

    /// The vertex array state the executor holds, as `draw` encodes it.
    pub(crate) fn vertex_sent_mut(&mut self) -> &mut super::draw::VertexSent {
        &mut self.vertex_sent
    }

    /// `glBindTexture` (§3.7.13): binding an unused name creates a texture
    /// of that target; a texture bound to another target is
    /// `GL_INVALID_OPERATION`. An ES 3.0 context adds the 3D and 2D array
    /// targets (ES 3.0.6 §3.8.1).
    pub fn bind_texture(&mut self, target: GLenum, texture: GLuint) {
        let volume = self.api == Api::Es3 && super::texture::is_volume_target(target);
        if !(volume || matches!(target, GL_TEXTURE_2D | GL_TEXTURE_CUBE_MAP | GL_TEXTURE_EXTERNAL_OES)) {
            return self.unknown_enum(target);
        }
        if texture != 0 {
            match self.textures.get(&texture) {
                Some(t) if t.target != target => return self.set_error(GL_INVALID_OPERATION),
                Some(_) => {}
                None => {
                    self.reserved_textures.remove(&texture);
                    self.textures.insert(texture, Texture::new(target));
                }
            }
        }
        let unit = self.active_texture;
        self.bindings_mut(texture_slot(target))[unit] = texture;
    }

    /// `glBindFramebuffer` (§4.4.1; ES 3.0.6 §4.4.1): `GL_FRAMEBUFFER`
    /// binds the draw and read framebuffers both, and an ES 3.0 context's
    /// `GL_DRAW_FRAMEBUFFER` and `GL_READ_FRAMEBUFFER` one each.
    pub fn bind_framebuffer(&mut self, target: GLenum, framebuffer: GLuint) {
        let es3 = self.api == Api::Es3;
        match target {
            GL_FRAMEBUFFER => {
                self.framebuffer = framebuffer;
                self.read_framebuffer = framebuffer;
            }
            super::es3::GL_DRAW_FRAMEBUFFER if es3 => self.framebuffer = framebuffer,
            super::es3::GL_READ_FRAMEBUFFER if es3 => self.read_framebuffer = framebuffer,
            _ => return self.set_error(GL_INVALID_ENUM),
        }
        if framebuffer != 0 && !self.framebuffers.contains_key(&framebuffer) {
            self.reserved_framebuffers.remove(&framebuffer);
            self.framebuffers.insert(framebuffer, Framebuffer::default());
        }
    }

    /// `glBindRenderbuffer` (§4.4.3).
    pub fn bind_renderbuffer(&mut self, target: GLenum, renderbuffer: GLuint) {
        if target != GL_RENDERBUFFER {
            return self.set_error(GL_INVALID_ENUM);
        }
        self.renderbuffer = renderbuffer;
        if renderbuffer != 0 && !self.renderbuffers.contains_key(&renderbuffer) {
            self.reserved_renderbuffers.remove(&renderbuffer);
            self.renderbuffers.insert(renderbuffer, Renderbuffer::new());
        }
    }

    /// `glUseProgram` (§2.10.3).
    pub fn use_program(&mut self, program: GLuint) {
        if let Err(error) = self.programs.use_program(program) {
            self.set_error(error);
        }
    }

    /// The transform feedback objects.
    pub fn feedback(&self) -> &super::feedback::Objects {
        &self.feedback
    }

    pub fn feedback_mut(&mut self) -> &mut super::feedback::Objects {
        &mut self.feedback
    }

    /// The query objects.
    pub fn queries(&self) -> &super::query::Queries {
        &self.queries
    }

    pub fn queries_mut(&mut self) -> &mut super::query::Queries {
        &mut self.queries
    }

    /// The shader and program objects.
    pub fn programs(&mut self) -> &mut super::program::Objects {
        &mut self.programs
    }

    /// Each active uniform block of the executable in use, by block index:
    /// its data size and the indexed `GL_UNIFORM_BUFFER` binding at its
    /// binding point (OpenGL ES 3.0.6 §2.12.6.5). Empty without one.
    pub fn uniform_block_buffers(&self) -> Vec<(u32, IndexedBinding)> {
        let Some((linked, bindings)) = self.programs.executable_blocks() else { return Vec::new() };
        let point = |binding: GLuint| self.uniform_buffers.get(binding as usize).copied().unwrap_or_default();
        linked.blocks.iter().zip(bindings).map(|(block, &binding)| (block.data_size, point(binding))).collect()
    }

    /// The executable of the current program, if one is in use: the last
    /// successful link of the program `glUseProgram` installed, which a
    /// failed relink leaves in place (§2.10.3).
    pub fn executable(&self) -> Option<&kandelo_glsl::LinkedProgram> {
        self.programs.executable()
    }

    /// Attribute `index`, or `None` after `GL_INVALID_VALUE` for one at or
    /// past `GL_MAX_VERTEX_ATTRIBS` (§2.7, §2.8, §6.1.8).
    fn attrib_mut(&mut self, index: GLuint) -> Option<&mut Attrib> {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(GL_INVALID_VALUE);
            return None;
        }
        Some(&mut self.attribs[index as usize])
    }

    /// `glEnableVertexAttribArray` (`on`) and `glDisableVertexAttribArray`
    /// (§2.8).
    pub fn enable_vertex_attrib_array(&mut self, index: GLuint, on: bool) {
        if let Some(a) = self.attrib_mut(index) {
            a.enabled = on;
        }
    }

    /// `glVertexAttribPointer` (§2.8). The array's buffer is the
    /// `GL_ARRAY_BUFFER` binding now; with buffer 0, `pointer` is a client
    /// address, kept as state. A vertex array object other than the default
    /// one has no client arrays: a non-NULL pointer with no buffer is
    /// `GL_INVALID_OPERATION` while one is bound (ES 3.0.6 §2.9.6). The
    /// array may have been an orphan's last holder.
    pub fn vertex_attrib_pointer(
        &mut self,
        index: GLuint,
        size: GLint,
        type_: GLenum,
        normalized: bool,
        stride: GLsizei,
        pointer: usize,
    ) {
        self.set_attrib_pointer(index, size, type_, normalized, stride, pointer, false)
    }

    /// `glVertexAttribIPointer` (ES 3.0.6 §2.9): as `vertex_attrib_pointer`,
    /// of `ATTRIB_I_TYPES`, which the shader reads as integers.
    pub fn vertex_attrib_i_pointer(
        &mut self,
        index: GLuint,
        size: GLint,
        type_: GLenum,
        stride: GLsizei,
        pointer: usize,
    ) {
        self.set_attrib_pointer(index, size, type_, false, stride, pointer, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn set_attrib_pointer(
        &mut self,
        index: GLuint,
        size: GLint,
        type_: GLenum,
        normalized: bool,
        stride: GLsizei,
        pointer: usize,
        integer: bool,
    ) {
        if index as usize >= MAX_VERTEX_ATTRIBS || !(1..=4).contains(&size) || stride < 0 {
            return self.set_error(GL_INVALID_VALUE);
        }
        let known = if integer {
            ATTRIB_I_TYPES.contains(&type_)
        } else {
            ATTRIB_TYPES.contains(&type_) || (self.api == Api::Es3 && ATTRIB_ES3_TYPES.contains(&type_))
        };
        if !known {
            return self.set_error(GL_INVALID_ENUM);
        }
        // ES 3.0.6 §2.9: a packed type holds exactly four components.
        let packed = matches!(type_, super::es3::GL_INT_2_10_10_10_REV | super::es3::GL_UNSIGNED_INT_2_10_10_10_REV);
        if packed && size != 4 {
            return self.set_error(GL_INVALID_OPERATION);
        }
        let buffer = self.array_buffer;
        if self.vertex_array != 0 && buffer == 0 && pointer != 0 {
            return self.set_error(GL_INVALID_OPERATION);
        }
        let a = &mut self.attribs[index as usize];
        *a = Attrib { size, type_, normalized, stride, pointer, buffer, integer, ..*a };
        self.release_orphan_buffers();
    }

    /// `glVertexAttrib{1234}f[v]` (§2.7): the value with missing
    /// components already filled with 0, 0, 1.
    pub fn vertex_attrib(&mut self, index: GLuint, value: [f32; 4]) {
        if let Some(a) = self.attrib_mut(index) {
            a.current = Current::float(value);
        }
    }

    /// `glVertexAttribI4{i,ui}[v]` (ES 3.0.6 §2.8): four integers of
    /// `kind` (`ValueKind::Int` or `ValueKind::Uint`), as their bits.
    pub fn vertex_attrib_i(&mut self, index: GLuint, kind: ValueKind, bits: [u32; 4]) {
        if let Some(a) = self.attrib_mut(index) {
            a.current = Current { kind, bits };
        }
    }

    /// `glVertexAttribDivisor` (ES 3.0.6 §2.9.3): vertex array object
    /// state, as the array's pointer is.
    pub fn vertex_attrib_divisor(&mut self, index: GLuint, divisor: GLuint) {
        if let Some(a) = self.attrib_mut(index) {
            a.divisor = divisor;
        }
    }

    /// `glGetVertexAttrib{fi}v` (§6.1.8).
    pub fn vertex_attrib_query(&mut self, index: GLuint, pname: GLenum) -> Option<Value> {
        let a = *self.attrib_mut(index)?;
        let v = match pname {
            GL_VERTEX_ATTRIB_ARRAY_ENABLED => Value::bool(a.enabled),
            GL_VERTEX_ATTRIB_ARRAY_SIZE => Value::int(a.size),
            GL_VERTEX_ATTRIB_ARRAY_STRIDE => Value::int(a.stride),
            GL_VERTEX_ATTRIB_ARRAY_TYPE => Value::enumerant(a.type_),
            GL_VERTEX_ATTRIB_ARRAY_NORMALIZED => Value::bool(a.normalized),
            GL_VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => Value::Uint(self.buffer_name(a.buffer)),
            GL_CURRENT_VERTEX_ATTRIB => Value::float_array(a.current.floats()),
            super::es3::GL_VERTEX_ATTRIB_ARRAY_INTEGER if self.api == Api::Es3 => Value::bool(a.integer),
            super::es3::GL_VERTEX_ATTRIB_ARRAY_DIVISOR if self.api == Api::Es3 => Value::Uint(a.divisor),
            _ => {
                self.set_error(GL_INVALID_ENUM);
                return None;
            }
        };
        Some(v)
    }

    /// `glGetVertexAttribIiv` and `glGetVertexAttribIuiv` (ES 3.0.6
    /// §6.1.12) before conversion to the caller's type: the current value
    /// read as integers (`Current::integers`), any other pname as
    /// `glGetVertexAttribiv` reads it, and the count of values.
    pub fn vertex_attrib_query_i(&mut self, index: GLuint, pname: GLenum) -> Option<([u32; 4], usize)> {
        if pname == GL_CURRENT_VERTEX_ATTRIB {
            return Some((self.attrib_mut(index)?.current.integers(), 4));
        }
        // An unsigned value (a divisor) keeps its full range here, where
        // glGetVertexAttribiv clamps it (§6.1.2).
        Some(match self.vertex_attrib_query(index, pname)? {
            Value::Uint(u) => ([u, 0, 0, 0], 1),
            v => {
                // Every other pname here has one value.
                let (v, n) = v.integers();
                ([v[0] as u32, v[1] as u32, v[2] as u32, v[3] as u32], n.min(4))
            }
        })
    }

    /// `glGetVertexAttribPointerv` (§6.1.8).
    pub fn vertex_attrib_pointer_query(&mut self, index: GLuint, pname: GLenum) -> Option<usize> {
        let a = *self.attrib_mut(index)?;
        if pname != GL_VERTEX_ATTRIB_ARRAY_POINTER {
            self.set_error(GL_INVALID_ENUM);
            return None;
        }
        Some(a.pointer)
    }

    // --- What is encoded. -----------------------------------------------

    /// The default framebuffer is a window surface of `height` (slice 5
    /// ruling G9), or not (`None`).
    pub(crate) fn set_window(&mut self, height: Option<i32>) {
        self.window_height = height;
    }

    /// The height H of the draw target if it is a window surface, which
    /// is drawn y-flipped (slice 5 ruling G9): the default framebuffer
    /// with a window surface current. Framebuffer objects, pbuffers and
    /// EGLImage siblings are never flipped (Open decision 8).
    pub fn flip_height(&self) -> Option<i32> {
        if self.framebuffer == 0 { self.window_height } else { None }
    }

    /// `flip_height` of the read framebuffer, which reads, copies and
    /// blits read from: it is the default one while a framebuffer object
    /// is drawn to, and the reverse.
    pub fn read_flip_height(&self) -> Option<i32> {
        if self.read_framebuffer == 0 { self.window_height } else { None }
    }

    /// A rectangle's y in the draw target's storage: `H - (y + h)` while it
    /// is flipped, else `y`.
    pub fn storage_y(&self, y: i32, h: i32) -> i32 {
        flip_y(self.flip_height(), y, h)
    }

    /// `storage_y` in the read framebuffer.
    pub fn read_storage_y(&self, y: i32, h: i32) -> i32 {
        flip_y(self.read_flip_height(), y, h)
    }

    /// The commands that bring the executor's viewport and clear color to
    /// the GL state, and records them as sent. Nothing is encoded without
    /// a surface or a framebuffer object bound: the executor state waits
    /// for a target.
    pub fn sync(&mut self) -> [Option<kgpu_stream::Command>; 2] {
        let mut out = [None, None];
        if self.surface.is_some() || self.framebuffer != 0 {
            // A window surface takes the viewport at storage y (G9).
            let [x, y, w, h] = self.viewport;
            let want = [x, self.storage_y(y, h), w, h];
            if self.sent_viewport != want {
                let [x, y, w, h] = want;
                out[0] = Some(kgpu_stream::Command::Viewport { x, y, w, h });
                self.sent_viewport = want;
            }
            // Bitwise, so a changed value is never taken for the same.
            if self.sent_clear_color.map(f32::to_bits) != self.clear_color.map(f32::to_bits) {
                let [r, g, b, a] = self.clear_color;
                out[1] = Some(kgpu_stream::Command::ClearColor { r, g, b, a });
                self.sent_clear_color = self.clear_color;
            }
        }
        out
    }

    /// The `SetState` that brings the executor's clear state to the GL
    /// state before a clear, with only the fields that differ, or `None`
    /// if none does; records it as sent. The scissor box matters only
    /// while the scissor test is on, so it is sent only then.
    pub fn sync_clear_state(&mut self) -> Option<kgpu_stream::Command> {
        // A window surface takes the scissor box at storage y (G9).
        let [sx, sy, sw, sh] = self.scissor_box;
        let want = ClearState {
            scissor_box: [sx, self.storage_y(sy, sh), sw, sh],
            scissor_test: self.scissor_test,
            dither: self.dither,
            color_mask: if self.default_draws_none() { [false; 4] } else { self.color_mask },
            depth_mask: self.depth_mask,
            stencil_mask: [self.stencil[0].writemask, self.stencil[1].writemask],
            clear_depth: self.clear_depth,
            clear_stencil: self.clear_stencil,
        };
        let sent = &mut self.sent_clear_state;
        let changed = |differs: bool| differs.then_some(());
        let block = StateBlock {
            scissor_box: changed(want.scissor_test && want.scissor_box != sent.scissor_box).map(|()| want.scissor_box),
            scissor_test: changed(want.scissor_test != sent.scissor_test).map(|()| want.scissor_test),
            dither: changed(want.dither != sent.dither).map(|()| want.dither),
            color_mask: changed(want.color_mask != sent.color_mask).map(|()| want.color_mask),
            depth_mask: changed(want.depth_mask != sent.depth_mask).map(|()| want.depth_mask),
            stencil_mask: changed(want.stencil_mask != sent.stencil_mask).map(|()| want.stencil_mask),
            // Bitwise, so a changed value is never taken for the same.
            clear_depth: changed(want.clear_depth.to_bits() != sent.clear_depth.to_bits()).map(|()| want.clear_depth),
            clear_stencil: changed(want.clear_stencil != sent.clear_stencil).map(|()| want.clear_stencil),
        };
        if block.is_empty() {
            return None;
        }
        let scissor_box = if block.scissor_box.is_some() { want.scissor_box } else { sent.scissor_box };
        *sent = ClearState { scissor_box, ..want };
        Some(kgpu_stream::Command::SetState(block))
    }

    /// The draw-time state as the executor takes it (`kgpu_stream::DrawState`),
    /// lowered where WebGL 2 needs another form of the same draw:
    ///
    /// - the stencil reference is clamped to the stencil bits (§4.1.4).
    ///   WebGL 1.0 §6.10 takes one reference and pair of masks for both
    ///   faces (each face keeps its own function and ops). The front
    ///   face's serve where the back's agree in the stencil bits or the
    ///   test is off (then neither is used: a disabled test passes and
    ///   writes no stencil, §4.1.4), or where only one face's state can be
    ///   used: points and lines use the front state (§4.1.4), and with
    ///   culling on only the faces culling keeps reach the test (§3.5.1;
    ///   `GL_FRONT` culled, the back state is sent). Polygons whose faces
    ///   differ with culling off are drawn in two passes (ruling F10):
    ///   back faces culled with the front face's state, then front faces
    ///   culled with the back face's. Each polygon reaches the test in
    ///   exactly one pass, with its own face's state. The approximation:
    ///   GL processes a draw's primitives in order, and the passes draw
    ///   every front-facing one before every back-facing one, which
    ///   changes the result only where the two overlap and their
    ///   per-fragment operations do not commute;
    /// - a depth range with near past far, which WebGL refuses (WebGL 1.0
    ///   §6.12), is sent ordered (ruling F11). The emitted vertex shader
    ///   multiplies `gl_Position.z` by the driver's depth uniform's sign,
    ///   -1 here (`Context::flush_driver_uniforms`): WebGL's window z,
    ///   (f' - n')/2 * -z + (n' + f')/2 with n' = far and f' = near, is
    ///   GLES's (f - n)/2 * z + (n + f)/2 (§2.12.1), so depth tests, depth
    ///   writes and
    ///   `gl_FragCoord.z` see GLES's value. Clipping (§2.12) is symmetric
    ///   in z, and polygon offset (§3.5.5) depends only on |dz|.
    ///   `gl_DepthRange` reads the uniform's GLES values (§7.5);
    /// - the line width is clamped to the aliased range (§3.4);
    /// - a non-finite polygon offset factor or units, whose offset §3.5.5's
    ///   arithmetic leaves undefined, is sent finite: an infinity as the
    ///   largest float of its sign, NaN as 0 (queries still answer the
    ///   value set);
    /// - a constant source RGB factor against a destination RGB factor of
    ///   the other constant family, which WebGL refuses
    ///   (`draw::constant_blend_conflict`), is sent as `GL_ONE`, and the
    ///   fragment shader multiplies its output by the factor (ruling F12,
    ///   `blend_fold`).
    pub fn draw_state(&self, mode: GLenum) -> DrawPasses {
        let bits = self.snapshot().stencil.clamp(0, 31) as u32;
        let mask = if bits == 0 { 0 } else { (1u32 << bits) - 1 };
        let [front, back] = &self.stencil;
        let reference = |s: &Stencil| i64::from(s.reference).clamp(0, i64::from(mask)) as i32;
        let faces_differ = reference(front) != reference(back)
            || front.value_mask & mask != back.value_mask & mask
            || front.writemask & mask != back.writemask & mask;
        // The face whose reference and masks the draw sends: 0 front, 1
        // back, or both in two passes. Points and lines are front-facing
        // (§4.1.4: their stencil state is the front state); culled
        // polygons never reach the test.
        let polygons = mode >= kgpu_stream::draw::TRIANGLES;
        let (face, split) = match (self.stencil_test && faces_differ, polygons, self.cull_face, self.cull_face_mode) {
            (false, ..) | (true, false, ..) => (0, false),
            (true, true, true, GL_BACK | GL_FRONT_AND_BACK) => (0, false),
            (true, true, true, _) => (1, false),
            (true, true, false, _) => (0, true),
        };
        let (blend_func, _) = self.blend_fold();
        let [near, far] = self.depth_range;
        let flag = |on: bool, bit: u32| if on { bit } else { 0 };
        let [min, max] = limits::ALIASED_LINE_WIDTH_RANGE.map(|v| v as f32);
        let with_face = |s: &Stencil, base: DrawState| DrawState {
            stencil_ref: reference(s),
            stencil_value_mask: s.value_mask,
            stencil_writemask: s.writemask,
            ..base
        };
        let base = DrawState {
            flags: flag(self.blend, draw::FLAG_BLEND)
                | flag(self.depth_test, draw::FLAG_DEPTH_TEST)
                | flag(self.stencil_test, draw::FLAG_STENCIL_TEST)
                | flag(self.cull_face, draw::FLAG_CULL_FACE)
                | flag(self.polygon_offset_fill, draw::FLAG_POLYGON_OFFSET_FILL)
                | flag(self.sample_alpha_to_coverage, draw::FLAG_SAMPLE_ALPHA_TO_COVERAGE)
                | flag(self.sample_coverage, draw::FLAG_SAMPLE_COVERAGE)
                | flag(self.sample_coverage_invert, draw::FLAG_SAMPLE_COVERAGE_INVERT),
            blend_equation: self.blend_equation,
            blend_func,
            // Always clamped to [0, 1]: the executor refuses any other
            // value (`check_draw_state`), and WebGL 2 (ES 3.0 §4.1.7)
            // clamps `blendColor` itself. An unclamped constant factor on
            // a floating-point target reaches the draw only when folded
            // into `_gBlendSrc` (`blend_fold`); otherwise it is clamped
            // (Known gaps).
            blend_color: self.blend_color.map(clampf),
            depth_func: self.depth_func,
            depth_range: if near > far { [far, near] } else { [near, far] },
            stencil_ref: 0,
            stencil_value_mask: 0,
            stencil_writemask: 0,
            stencil_ops: [front, back].map(|s| [s.func, s.fail, s.depth_fail, s.depth_pass]),
            cull_face: self.cull_face_mode,
            // Negating y reverses every primitive's winding, so a flipped
            // target takes the opposite front face: culling and
            // gl_FrontFacing stay as GL defines them (§3.5.1, G9).
            front_face: match (self.flip_height(), self.front_face) {
                (Some(_), GL_CCW) => GL_CW,
                (Some(_), _) => GL_CCW,
                (None, face) => face,
            },
            polygon_offset: self.polygon_offset.map(|v| if v.is_nan() { 0.0 } else { v.clamp(f32::MIN, f32::MAX) }),
            sample_coverage_value: self.sample_coverage_value,
            line_width: self.line_width.clamp(min, max),
        };
        if !split {
            return DrawPasses { first: with_face(&self.stencil[face], base), second: None };
        }
        let culling = |cull_face| DrawState { flags: base.flags | draw::FLAG_CULL_FACE, cull_face, ..base };
        DrawPasses {
            first: with_face(front, culling(GL_BACK)),
            second: Some(with_face(back, culling(GL_FRONT))),
        }
    }

    /// Ruling F12: the blend factors a draw sends (source RGB, destination
    /// RGB, source alpha, destination alpha), and the driver's blend
    /// uniform (`kandelo_glsl::BLEND_UNIFORM`), which the emitted fragment
    /// shader multiplies its clamped color by.
    ///
    /// WebGL 1.0 §6.13, which WebGL 2 keeps, refuses a source and
    /// destination RGB factor where one is of the constant-color family
    /// and the other of the constant-alpha family
    /// (`draw::constant_blend_conflict`); GLES 2.0 allows it (§4.1.8). The
    /// rule names the RGB pair only, so the alpha factors are sent as set.
    /// In a conflict the source RGB factor is a constant (§4.1.8, Table
    /// 4.2): `(R_c, G_c, B_c)`, its complement, `A_c` or `1 - A_c` of the
    /// blend color. The source term GL blends is that factor times the
    /// fragment color, clamped to [0, 1] for a fixed-point color buffer
    /// (§4.1.8, "Blending") and not for a floating-point one
    /// (`GL_EXT_color_buffer_half_float` §3.8.2), as the emitted wrapper
    /// clamps it (`_gFlip.zw`); the blend equations are `FUNC_ADD`,
    /// `FUNC_SUBTRACT` and `FUNC_REVERSE_SUBTRACT`, linear in it. So the
    /// factor is the uniform's RGB, and the source factor sent is
    /// `GL_ONE`. Its alpha, and its RGB elsewhere, are 1. With
    /// blending off the factors are unused: the uniform is 1s, and the
    /// source factor is still sent as `GL_ONE`, so WebGL is never given the
    /// pair. So with ES 3.0's `GL_MIN` and `GL_MAX` RGB equations, which
    /// take no factors (ES 3.0.6 §4.1.7, Table 4.1): nothing is folded.
    pub fn blend_fold(&self) -> ([GLenum; 4], [f32; 4]) {
        let func = [self.blend_src[0], self.blend_dst[0], self.blend_src[1], self.blend_dst[1]];
        if !draw::constant_blend_conflict(func) {
            return (func, [1.0; 4]);
        }
        if matches!(self.blend_equation[0], super::es3::GL_MIN | super::es3::GL_MAX) {
            return ([GL_ONE, func[1], func[2], func[3]], [1.0; 4]);
        }
        // Clamped to [0, 1] for a fixed-point target only (§4.1.6).
        let [r, g, b, a] = self.blend_color_for_target();
        let [fr, fg, fb] = match func[0] {
            GL_CONSTANT_COLOR => [r, g, b],
            GL_ONE_MINUS_CONSTANT_COLOR => [1.0 - r, 1.0 - g, 1.0 - b],
            GL_CONSTANT_ALPHA => [a; 3],
            _ => [1.0 - a; 3],
        };
        let factor = if self.blend { [fr, fg, fb, 1.0] } else { [1.0; 4] };
        ([GL_ONE, func[1], func[2], func[3]], factor)
    }

    /// The `DrawState` that brings the executor's draw-time state to
    /// `want`, if it differs (bitwise), recorded as sent.
    pub fn sync_draw_state(&mut self, want: DrawState) -> Option<Command> {
        if want.to_words() == self.sent_draw_state.to_words() {
            return None;
        }
        self.sent_draw_state = want;
        Some(Command::DrawState(want))
    }

    /// The stencil reference and value mask the executor holds, for tests.
    #[cfg(test)]
    pub(crate) fn sent_draw_state_for_tests(&self) -> (i32, u32) {
        (self.sent_draw_state.stencil_ref, self.sent_draw_state.stencil_value_mask)
    }

    /// Records that a draw was skipped for a feedback loop (a sampled
    /// texture that is the color image drawn to); true the first time in
    /// this context.
    pub fn first_feedback_report(&mut self) -> bool {
        self.report_bit(1 << 31)
    }

    /// Records report `bit` (a `REPORT_*`); true the first time in this
    /// context, so a diagnostic for a skipped call is written once.
    pub fn first_report(&mut self, bit: u32) -> bool {
        self.report_bit(bit)
    }

    fn report_bit(&mut self, bit: u32) -> bool {
        let first = self.reported & bit == 0;
        self.reported |= bit;
        first
    }

    /// The texture unit `unit` gives a sampler of `target` (§3.8): its
    /// binding, or the target's default texture for 0.
    pub fn unit_texture(&self, unit: usize, target: GLenum) -> (GLuint, &Texture) {
        let slot = texture_slot(target);
        let name = self.bindings(slot)[unit];
        (name, if name == 0 { &self.default_textures[slot] } else { &self.textures[&name] })
    }

    /// The executor storage of each image the draw framebuffer object
    /// attaches, with the texture level attached (`None` for a
    /// renderbuffer); empty for the default framebuffer.
    fn attached_storage(&self) -> Vec<(Vec<Storage>, Option<i32>)> {
        if self.framebuffer == 0 {
            return Vec::new();
        }
        let points = self.framebuffers[&self.framebuffer].points;
        points
            .iter()
            .flatten()
            .map(|a| {
                let orphan = (a.orphan != 0).then(|| &self.orphans[&a.orphan].0);
                let storage = match (a.kind, orphan) {
                    (GL_RENDERBUFFER, Some(Orphan::Renderbuffer(rb))) => rb.storage(),
                    (GL_RENDERBUFFER, _) => self.renderbuffers.get(&a.name).map_or_else(Vec::new, |rb| rb.storage()),
                    (_, Some(Orphan::Texture(t))) => t.storage(),
                    _ => self.textures.get(&a.name).map_or_else(Vec::new, |t| t.storage()),
                };
                (storage, (a.kind == GL_TEXTURE).then_some(a.level))
            })
            .collect()
    }

    /// What a draw with the executable would sample that the model does
    /// not cover, for `refuse_unimplemented`: an external texture sampled
    /// through a sampler object. OES_EGL_image_external restricts an
    /// external texture's own sampler state (§3.7.4) and does not say what
    /// a sampler object's other state does to one.
    pub fn unmodeled_sampling(&self, call: &str) -> Option<alloc::string::String> {
        let uniforms = self.programs.executable_uniforms()?;
        uniforms.sampler_units().find_map(|(ty, unit)| {
            let target = sampler_target(ty);
            if target != GL_TEXTURE_EXTERNAL_OES || self.unit_samplers[unit as usize] == 0 {
                return None;
            }
            let (name, _) = self.unit_texture(unit as usize, target);
            Some(alloc::format!("{call}: sampling external texture {name} (unit {unit}) through a sampler object"))
        })
    }

    /// The value of the executable's swizzle uniform for `stage` (0 for
    /// the vertex shader, 1 for the fragment shader), if its emitted
    /// shader declares one (`kandelo_glsl::SWIZZLE_UNIFORMS`): the code of
    /// the swizzle each of its sampler elements reads, from the texture
    /// its unit gives it (OpenGL ES 3.0.6 §3.9.2.1). A texture the
    /// sampler finds incomplete returns (0, 0, 0, 1) unswizzled
    /// (§3.8.13: the lookup's result, not the texture's base color), so
    /// its code is the identity, as it is for a location the executable
    /// has no sampler at. Neither a sampler object nor an EGLImage's
    /// source changes a texture's swizzle: it is the sampled texture
    /// object's own (Table 6.10), a sibling's included.
    pub fn swizzle_words(&self, stage: usize) -> Option<[u32; 4 * kandelo_glsl::SWIZZLE_VECTORS]> {
        let locations = &self.programs.executable()?.swizzle_locations()[stage];
        if locations.is_empty() {
            return None;
        }
        let uniforms = self.programs.executable_uniforms()?;
        let codes = locations.iter().map(|&location| {
            let Some((ty, unit)) = u32::try_from(location).ok().and_then(|l| uniforms.sampler_at(l)) else {
                return kandelo_glsl::SWIZZLE_IDENTITY;
            };
            let (_, texture) = self.unit_texture(unit as usize, sampler_target(ty));
            if !texture.complete_for(&self.unit_sampling(unit as usize, texture)) {
                return kandelo_glsl::SWIZZLE_IDENTITY;
            }
            texture.swizzle_code()
        });
        Some(kandelo_glsl::pack_swizzles(codes))
    }

    /// The first active sampler that would read a complete texture of
    /// another kind than it returns (`uni::SampleKind`; an incomplete
    /// texture samples black of the sampler's own kind): its name, unit
    /// and texture. OpenGL ES 3.0 leaves such a draw's results undefined
    /// (ES 3.0.6 §3.9.2.1, GLSL ES 3.00 §8.8), and WebGL 2 refuses it.
    pub fn sampler_kind_mismatch(&self) -> Option<(alloc::string::String, u32, GLuint)> {
        let uniforms = self.programs.executable_uniforms()?;
        let (location, unit, texture) = uniforms.sampler_elements().find_map(|(ty, unit, location)| {
            let (name, texture) = self.unit_texture(unit as usize, sampler_target(ty));
            let sampling = self.unit_sampling(unit as usize, texture);
            let mismatch = texture.complete_for(&sampling) && texture.sample_kind(&sampling) != sampler_kind(ty);
            mismatch.then_some((location, unit, name))
        })?;
        // The sampler's name, an array's element by its index.
        let program = self.programs.executable()?;
        let name = program.uniforms.iter().find_map(|u| {
            let element = i64::from(location) - i64::from(u.location_base);
            if u.location_base < 0 || !(0..i64::from(u.size.max(1))).contains(&element) {
                return None;
            }
            Some(match u.name.strip_suffix("[0]") {
                Some(base) if u.is_array => alloc::format!("{base}[{element}]"),
                _ => u.name.clone(),
            })
        });
        Some((name.unwrap_or_default(), unit, texture))
    }

    /// Records that a draw was skipped for a sampler reading a texture of
    /// another kind; true the first time in this context.
    pub fn first_kind_report(&mut self) -> bool {
        self.report_bit(1 << 30)
    }

    /// The `TextureBind` records that make each unit the executable's
    /// samplers read hold what the model binds there (§3.8.2): the
    /// texture's executor texture if it is complete for sampling with the
    /// unit's sampler state (the bound sampler object's, else its own),
    /// else 0, a black (0, 0, 0, 1) texture; and the `SamplerBind` records
    /// that make it sample with the bound sampler object's executor
    /// sampler, or with the texture's own state (0) where none is bound or
    /// it samples black, whose own state is what its kind needs. Only what
    /// differs from what the executor holds is encoded. `Err` with the
    /// unit's texture name if an active sampler would read the storage of
    /// an image the draw framebuffer attaches (a feedback loop: undefined
    /// in GLES 2.0 §4.4.3 and ES 3.0.6 §4.4.3.1, refused by WebGL 2, which
    /// the executor would report as a context loss).
    ///
    /// The check is by storage, not by name (slice 7 Task 1 review M1):
    /// an EGLImage sibling, of a GL object or of a dma-buf's BO, shares
    /// one WebGL object with its source and every other sibling, so
    /// sampling one while another is attached is the same loop. An
    /// external texture is always a sibling. A texture level attached is a
    /// loop only while the texture samples that level, as WebGL 2 decides
    /// (rendering to one level while sampling the others is how a program
    /// fills a mipmap chain); a renderbuffer's storage is one image.
    pub fn sync_samplers(&mut self) -> Result<Vec<Command>, GLuint> {
        let Some(uniforms) = self.programs.executable_uniforms() else { return Ok(Vec::new()) };
        let attached = self.attached_storage();
        let mut want: Vec<(usize, GLenum, u32, SampleKind, u32)> = Vec::new();
        for (ty, unit) in uniforms.sampler_units() {
            let target = sampler_target(ty);
            let (name, texture) = self.unit_texture(unit as usize, target);
            let complete = texture.complete_for(&self.unit_sampling(unit as usize, texture));
            let exec = texture.exec().filter(|_| complete).unwrap_or(0);
            // `glBindSampler` gave a bound sampler its executor sampler.
            let bound = self.samplers.get(&self.unit_samplers[unit as usize]).and_then(Sampler::exec);
            let sampler = if exec == 0 { 0 } else { bound.unwrap_or(0) };
            // An incomplete texture samples the executor's black texture
            // of the sampler's kind: (0, 0, 0, 1), or 0 for a shadow
            // sampler (ES 3.0.6 §3.9.2.1).
            let kind = if exec == 0 { sampler_kind(ty) } else { SampleKind::Float };
            // The levels it samples (ES 3.0.6 §3.8.10.4): level_base to
            // level_max with a mipmap filter, else level_base alone.
            let (base, max) = texture.level_range();
            let max = if self.unit_sampling(unit as usize, texture).mipmapping() { max } else { base };
            let storage = texture.storage();
            let looped = attached.iter().any(|(held, level)| {
                held.iter().any(|s| storage.contains(s))
                    && level.is_none_or(|l| (base..=max).contains(&(l as usize)))
            });
            if complete && looped {
                return Err(name);
            }
            // The executor's texture for an external one is a 2D texture
            // (`Texture::exec_target`), sampled through the unit's 2D
            // binding.
            want.push((unit as usize, super::texture::exec_target(target), exec, kind, sampler));
        }
        let mut out = Vec::new();
        for (unit, target, exec, kind, sampler) in want {
            if self.sent_unit_samplers[unit] != sampler {
                out.push(Command::SamplerBind { unit: unit as u32, sampler });
                self.sent_unit_samplers[unit] = sampler;
            }
            if self.sent_units[unit] != Some((target, exec, kind)) {
                // Float black is `TextureBind`'s texture 0, as in GLES 2.0
                // streams; the other kinds have their own record.
                out.push(match kind {
                    SampleKind::Float => Command::TextureBind { unit: unit as u32, target, texture: exec },
                    _ => Command::TextureBindBlack { unit: unit as u32, target, kind: kind as u32 },
                });
                self.sent_units[unit] = Some((target, exec, kind));
            }
        }
        Ok(out)
    }

    // --- Queries (§6.1). ------------------------------------------------

    /// The context was lost with kgpu reset class `reset`
    /// (`KGPU_RESET_*`): remember what `glGetGraphicsResetStatusEXT` will
    /// report. Without `GL_LOSE_CONTEXT_ON_RESET_EXT` it reports nothing
    /// (EXT_robustness: `NO_RESET_NOTIFICATION_EXT` answers `GL_NO_ERROR`),
    /// though the context is lost all the same.
    ///
    /// `GL_KHR_robustness` §2.3.1rob adds that the command that lost the
    /// context generates `GL_CONTEXT_LOST_KHR` (`context_lost`).
    pub fn note_reset(&mut self, reset: u32) {
        self.context_lost();
        if !self.lose_context_on_reset || self.pending_reset != GL_NO_ERROR {
            return;
        }
        self.pending_reset = match reset {
            crate::kgpu::KGPU_RESET_GUILTY => GL_GUILTY_CONTEXT_RESET_EXT,
            crate::kgpu::KGPU_RESET_INNOCENT => GL_INNOCENT_CONTEXT_RESET_EXT,
            _ => GL_UNKNOWN_CONTEXT_RESET_EXT,
        };
    }

    /// A command reached this lost context (`GL_KHR_robustness`
    /// §2.3.1rob): it generates `GL_CONTEXT_LOST_KHR` and has no other
    /// effect. Only a context created with `GL_LOSE_CONTEXT_ON_RESET`
    /// says so: with `NO_RESET_NOTIFICATION` "the implementation will
    /// never deliver notification of reset events", and its commands do
    /// nothing, as they did before (slice 7 Open decision 2).
    pub fn context_lost(&mut self) {
        if self.lose_context_on_reset {
            self.set_error(GL_CONTEXT_LOST_KHR);
        }
    }

    /// `glGetGraphicsResetStatusEXT`: the pending reset, once, then
    /// `GL_NO_ERROR`. A model answer, with no kgpu call.
    pub fn take_reset_status(&mut self) -> GLenum {
        core::mem::replace(&mut self.pending_reset, GL_NO_ERROR)
    }

    /// An error `glGet*` of `pname` records instead of answering, in an
    /// ES 3.0 context: `GL_DRAW_BUFFERi` past `GL_MAX_DRAW_BUFFERS` names
    /// no state (`GL_INVALID_ENUM`), and the implementation's read format
    /// and type need an image to read (ES 3.0.6 §4.3.2:
    /// `GL_INVALID_OPERATION` if the read buffer selects none).
    pub fn query_error(&self, pname: GLenum) -> Option<GLenum> {
        if self.api != Api::Es3 {
            return None;
        }
        match pname {
            p if (super::es3::GL_DRAW_BUFFER0 + DRAW_BUFFERS as GLenum..=super::es3::GL_DRAW_BUFFER15).contains(&p) => {
                Some(GL_INVALID_ENUM)
            }
            GL_IMPLEMENTATION_COLOR_READ_FORMAT | GL_IMPLEMENTATION_COLOR_READ_TYPE
                if self.read_framebuffer_complete() && !self.read_buffer_has_image() =>
            {
                Some(GL_INVALID_OPERATION)
            }
            _ => None,
        }
    }

    /// `glGet*` of `pname`, or `None` if it is not one (`GL_INVALID_ENUM`
    /// for the caller to record).
    pub fn query(&self, pname: GLenum) -> Option<Value> {
        if self.api == Api::Es3
            && let Some(slot) = GENERAL_BUFFER_TARGETS.iter().position(|&(_, binding)| binding == pname)
        {
            return Some(Value::Uint(self.general_buffers[slot]));
        }
        let fbs = self.snapshot();
        let color = fbs.color;
        let stencil_max = (1i64 << fbs.stencil) - 1;
        // §4.1.4: queries of ref clamp it to [0, 2^s - 1].
        let reference = |s: &Stencil| Value::int(i64::from(s.reference).clamp(0, stencil_max) as i32);
        let [front, back] = &self.stencil;
        let unit = self.active_texture;
        Some(match pname {
            // ES 3.0 §6.1.6.
            super::es3::GL_MAJOR_VERSION if self.api == Api::Es3 => Value::int(3),
            super::es3::GL_MINOR_VERSION if self.api == Api::Es3 => Value::int(0),
            super::es3::GL_NUM_EXTENSIONS if self.api == Api::Es3 => {
                Value::int(super::EXTENSION_LIST_ES3.len() as i32)
            }
            GL_RESET_NOTIFICATION_STRATEGY_EXT => Value::enumerant(if self.lose_context_on_reset {
                GL_LOSE_CONTEXT_ON_RESET_EXT
            } else {
                GL_NO_RESET_NOTIFICATION_EXT
            }),
            GL_CONTEXT_ROBUST_ACCESS_EXT => Value::bool(self.robust_access),
            // GL_EXT_unpack_subimage's Table 6.12 rows.
            GL_UNPACK_ROW_LENGTH_EXT => Value::int(self.unpack_row_length),
            GL_UNPACK_SKIP_ROWS_EXT => Value::int(self.unpack_skip_rows),
            GL_UNPACK_SKIP_PIXELS_EXT => Value::int(self.unpack_skip_pixels),
            GL_ARRAY_BUFFER_BINDING => Value::Uint(self.array_buffer),
            GL_ELEMENT_ARRAY_BUFFER_BINDING => Value::Uint(self.buffer_name(self.element_array_buffer)),
            super::es3::GL_VERTEX_ARRAY_BINDING if self.api == Api::Es3 => Value::Uint(self.vertex_array),
            GL_VIEWPORT => Value::ints(self.viewport),
            GL_DEPTH_RANGE => Value::normalized(self.depth_range),
            GL_LINE_WIDTH => Value::float(self.line_width),
            GL_CULL_FACE => Value::bool(self.cull_face),
            GL_CULL_FACE_MODE => Value::enumerant(self.cull_face_mode),
            GL_FRONT_FACE => Value::enumerant(self.front_face),
            GL_POLYGON_OFFSET_FACTOR => Value::float(self.polygon_offset[0]),
            GL_POLYGON_OFFSET_UNITS => Value::float(self.polygon_offset[1]),
            GL_POLYGON_OFFSET_FILL => Value::bool(self.polygon_offset_fill),
            GL_SAMPLE_ALPHA_TO_COVERAGE => Value::bool(self.sample_alpha_to_coverage),
            GL_SAMPLE_COVERAGE => Value::bool(self.sample_coverage),
            GL_SAMPLE_COVERAGE_VALUE => Value::float(self.sample_coverage_value),
            GL_SAMPLE_COVERAGE_INVERT => Value::bool(self.sample_coverage_invert),
            GL_TEXTURE_BINDING_2D => Value::Uint(self.texture_2d[unit]),
            GL_TEXTURE_BINDING_CUBE_MAP => Value::Uint(self.texture_cube_map[unit]),
            // GL_OES_EGL_image_external's Table 6.7 row.
            GL_TEXTURE_BINDING_EXTERNAL_OES => Value::Uint(self.texture_external[unit]),
            super::es3::GL_TEXTURE_BINDING_3D if self.api == Api::Es3 => Value::Uint(self.texture_3d[unit]),
            super::es3::GL_TEXTURE_BINDING_2D_ARRAY if self.api == Api::Es3 => Value::Uint(self.texture_2d_array[unit]),
            GL_ACTIVE_TEXTURE => Value::enumerant(GL_TEXTURE0 + unit as GLenum),
            GL_SCISSOR_TEST => Value::bool(self.scissor_test),
            GL_SCISSOR_BOX => Value::ints(self.scissor_box),
            GL_STENCIL_TEST => Value::bool(self.stencil_test),
            GL_STENCIL_FUNC => Value::enumerant(front.func),
            GL_STENCIL_VALUE_MASK => Value::Uint(front.value_mask),
            GL_STENCIL_REF => reference(front),
            GL_STENCIL_FAIL => Value::enumerant(front.fail),
            GL_STENCIL_PASS_DEPTH_FAIL => Value::enumerant(front.depth_fail),
            GL_STENCIL_PASS_DEPTH_PASS => Value::enumerant(front.depth_pass),
            GL_STENCIL_BACK_FUNC => Value::enumerant(back.func),
            GL_STENCIL_BACK_VALUE_MASK => Value::Uint(back.value_mask),
            GL_STENCIL_BACK_REF => reference(back),
            GL_STENCIL_BACK_FAIL => Value::enumerant(back.fail),
            GL_STENCIL_BACK_PASS_DEPTH_FAIL => Value::enumerant(back.depth_fail),
            GL_STENCIL_BACK_PASS_DEPTH_PASS => Value::enumerant(back.depth_pass),
            GL_DEPTH_TEST => Value::bool(self.depth_test),
            GL_DEPTH_FUNC => Value::enumerant(self.depth_func),
            GL_BLEND => Value::bool(self.blend),
            GL_BLEND_SRC_RGB => Value::enumerant(self.blend_src[0]),
            GL_BLEND_SRC_ALPHA => Value::enumerant(self.blend_src[1]),
            GL_BLEND_DST_RGB => Value::enumerant(self.blend_dst[0]),
            GL_BLEND_DST_ALPHA => Value::enumerant(self.blend_dst[1]),
            GL_BLEND_EQUATION_RGB => Value::enumerant(self.blend_equation[0]),
            GL_BLEND_EQUATION_ALPHA => Value::enumerant(self.blend_equation[1]),
            GL_BLEND_COLOR => Value::normalized(self.blend_color),
            GL_DITHER => Value::bool(self.dither),
            super::es3::GL_PRIMITIVE_RESTART_FIXED_INDEX if self.api == Api::Es3 => Value::bool(self.primitive_restart),
            super::es3::GL_RASTERIZER_DISCARD if self.api == Api::Es3 => Value::bool(self.rasterizer_discard),
            // ES 3.0.6 Table 6.24: the bound object's.
            super::es3::GL_TRANSFORM_FEEDBACK_BINDING if self.api == Api::Es3 => {
                Value::Uint(self.feedback.bound_name())
            }
            super::es3::GL_TRANSFORM_FEEDBACK_ACTIVE if self.api == Api::Es3 => Value::bool(self.feedback.active()),
            super::es3::GL_TRANSFORM_FEEDBACK_PAUSED if self.api == Api::Es3 => Value::bool(self.feedback.paused()),
            // Table 6.10: the active unit's.
            super::es3::GL_SAMPLER_BINDING if self.api == Api::Es3 => {
                Value::Uint(self.unit_samplers[self.active_texture])
            }
            super::es3::GL_MAX_UNIFORM_BUFFER_BINDINGS if self.api == Api::Es3 => {
                Value::int(limits::MAX_UNIFORM_BUFFER_BINDINGS)
            }
            super::es3::GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT if self.api == Api::Es3 => {
                Value::int(limits::UNIFORM_BUFFER_OFFSET_ALIGNMENT)
            }
            // ES 3.0.6 Tables 6.32 and 6.33: the uniform block limits the
            // GLSL ES 3.00 linker checks, which are ES 3.0's minimums and
            // so WebGL 2's (`REQUIRED_LIMITS_ES3`).
            super::es3::GL_MAX_VERTEX_UNIFORM_BLOCKS if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MAX_VERTEX_UNIFORM_BLOCKS)
            }
            super::es3::GL_MAX_FRAGMENT_UNIFORM_BLOCKS if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MAX_FRAGMENT_UNIFORM_BLOCKS)
            }
            super::es3::GL_MAX_COMBINED_UNIFORM_BLOCKS if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MAX_COMBINED_UNIFORM_BLOCKS)
            }
            super::es3::GL_MAX_UNIFORM_BLOCK_SIZE if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MAX_UNIFORM_BLOCK_SIZE)
            }
            // Table 6.32's formula: the components a stage reads in its
            // blocks and its default block.
            super::es3::GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS if self.api == Api::Es3 => {
                Value::int(limits::MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS)
            }
            super::es3::GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS if self.api == Api::Es3 => {
                Value::int(limits::MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS)
            }
            super::es3::GL_MAX_DRAW_BUFFERS if self.api == Api::Es3 => Value::int(limits::MAX_DRAW_BUFFERS),
            super::es3::GL_MAX_COLOR_ATTACHMENTS if self.api == Api::Es3 => Value::int(limits::MAX_COLOR_ATTACHMENTS),
            // ES 3.0.6 §4.2.1, §4.3.1: the bound framebuffer's.
            super::es3::GL_READ_BUFFER if self.api == Api::Es3 => Value::enumerant(self.read_buffers().read),
            super::es3::GL_READ_FRAMEBUFFER_BINDING if self.api == Api::Es3 => Value::Uint(self.read_framebuffer),
            p if self.api == Api::Es3
                && (super::es3::GL_DRAW_BUFFER0..super::es3::GL_DRAW_BUFFER0 + DRAW_BUFFERS as GLenum).contains(&p) =>
            {
                Value::enumerant(self.color_buffers().draw[(p - super::es3::GL_DRAW_BUFFER0) as usize])
            }
            // ES 3.0.6 Table 6.13.
            super::es3::GL_UNPACK_IMAGE_HEIGHT if self.api == Api::Es3 => Value::int(self.unpack_image_height),
            super::es3::GL_UNPACK_SKIP_IMAGES if self.api == Api::Es3 => Value::int(self.unpack_skip_images),
            super::es3::GL_PACK_ROW_LENGTH if self.api == Api::Es3 => Value::int(self.pack_row_length),
            super::es3::GL_PACK_SKIP_ROWS if self.api == Api::Es3 => Value::int(self.pack_skip_rows),
            super::es3::GL_PACK_SKIP_PIXELS if self.api == Api::Es3 => Value::int(self.pack_skip_pixels),
            // The bounds `glTexImage3D` enforces, ES 3.0's minimums, which
            // WebGL 2 guarantees too.
            super::es3::GL_MAX_3D_TEXTURE_SIZE if self.api == Api::Es3 => Value::int(super::texture::MAX_3D_TEXTURE_SIZE),
            super::es3::GL_MAX_ARRAY_TEXTURE_LAYERS if self.api == Api::Es3 => {
                Value::int(super::texture::MAX_ARRAY_TEXTURE_LAYERS)
            }
            super::es3::GL_MAX_ELEMENT_INDEX if self.api == Api::Es3 => Value::Uint(MAX_ELEMENT_INDEX),
            super::es3::GL_MAX_SERVER_WAIT_TIMEOUT if self.api == Api::Es3 => {
                Value::int(super::sync::MAX_SERVER_WAIT_TIMEOUT)
            }
            super::es3::GL_MAX_ELEMENTS_VERTICES if self.api == Api::Es3 => Value::int(MAX_ELEMENTS_VERTICES),
            super::es3::GL_MAX_ELEMENTS_INDICES if self.api == Api::Es3 => Value::int(MAX_ELEMENTS_INDICES),
            GL_COLOR_WRITEMASK => Value::bools(self.color_mask),
            GL_DEPTH_WRITEMASK => Value::bool(self.depth_mask),
            GL_STENCIL_WRITEMASK => Value::Uint(front.writemask),
            GL_STENCIL_BACK_WRITEMASK => Value::Uint(back.writemask),
            GL_COLOR_CLEAR_VALUE => Value::normalized(self.clear_color),
            GL_DEPTH_CLEAR_VALUE => Value::normalized([self.clear_depth]),
            GL_STENCIL_CLEAR_VALUE => Value::int(self.clear_stencil),
            GL_UNPACK_ALIGNMENT => Value::int(self.unpack_alignment),
            GL_PACK_ALIGNMENT => Value::int(self.pack_alignment),
            GL_CURRENT_PROGRAM => Value::Uint(self.programs.current()),
            GL_GENERATE_MIPMAP_HINT => Value::enumerant(self.generate_mipmap_hint),
            GL_FRAGMENT_SHADER_DERIVATIVE_HINT_OES => Value::enumerant(self.derivative_hint),
            GL_SUBPIXEL_BITS => Value::int(limits::SUBPIXEL_BITS),
            GL_MAX_TEXTURE_SIZE => Value::int(limits::MAX_TEXTURE_SIZE),
            GL_MAX_CUBE_MAP_TEXTURE_SIZE => Value::int(limits::MAX_CUBE_MAP_TEXTURE_SIZE),
            GL_MAX_VIEWPORT_DIMS => Value::ints([MAX_VIEWPORT_DIM; 2]),
            GL_ALIASED_POINT_SIZE_RANGE => Value::float_array(limits::ALIASED_POINT_SIZE_RANGE.map(|v| v as f32)),
            GL_ALIASED_LINE_WIDTH_RANGE => Value::float_array(limits::ALIASED_LINE_WIDTH_RANGE.map(|v| v as f32)),
            // The draw framebuffer's (ES 3.0.6 §4.4.4.2, Table 6.34): the
            // default one's are its config's, and an incomplete
            // framebuffer has none.
            GL_SAMPLE_BUFFERS => Value::int(i32::from(self.samples_of(self.framebuffer).unwrap_or(0) > 0)),
            GL_SAMPLES => Value::int(self.samples_of(self.framebuffer).unwrap_or(0)),
            super::es3::GL_MAX_SAMPLES if self.api == Api::Es3 => Value::int(limits::MAX_SAMPLES),
            // ES 3.0's ETC2 and EAC formats, which the driver decodes
            // (`etc`); GLES 2.0 requires none and an ES 2.0 context has
            // none. No shader binary formats in either.
            GL_COMPRESSED_TEXTURE_FORMATS if self.api == Api::Es3 => {
                Value::ints(super::etc::FORMATS.map(|f| f.internalformat as i32))
            }
            GL_NUM_COMPRESSED_TEXTURE_FORMATS if self.api == Api::Es3 => Value::int(super::etc::FORMATS.len() as i32),
            // No program binary formats either: WebGL 2 has no program
            // binaries (`program::get_program_binary`).
            super::es3::GL_PROGRAM_BINARY_FORMATS if self.api == Api::Es3 => Value::ints([]),
            super::es3::GL_NUM_PROGRAM_BINARY_FORMATS if self.api == Api::Es3 => Value::int(0),
            super::es3::GL_MAX_TEXTURE_LOD_BIAS if self.api == Api::Es3 => {
                Value::float(kandelo_glsl::check::MAX_TEXTURE_LOD_BIAS)
            }
            GL_COMPRESSED_TEXTURE_FORMATS | GL_SHADER_BINARY_FORMATS => Value::ints([]),
            GL_NUM_COMPRESSED_TEXTURE_FORMATS | GL_NUM_SHADER_BINARY_FORMATS => Value::int(0),
            GL_SHADER_COMPILER => Value::bool(true),
            GL_MAX_VERTEX_ATTRIBS => Value::int(limits::MAX_VERTEX_ATTRIBS),
            // Each API's own: ES 3.0 reports its minimums, which only a
            // renderer meeting `REQUIRED_LIMITS_ES3` makes contexts for.
            GL_MAX_VERTEX_UNIFORM_VECTORS => Value::int(match self.api() {
                Api::Es2 => limits::MAX_VERTEX_UNIFORM_VECTORS,
                Api::Es3 => limits::MAX_VERTEX_UNIFORM_VECTORS_ES3,
            }),
            GL_MAX_VARYING_VECTORS => Value::int(limits::MAX_VARYING_VECTORS),
            // ES 3.0.6 Table 6.32: the component counts of what the GLSL ES
            // 3.00 linker allows (`gl_MaxVaryingVectors`,
            // `gl_MaxVertexOutputVectors`, `gl_MaxFragmentInputVectors`),
            // which are ES 3.0's minimums and so WebGL 2's.
            super::es3::GL_MAX_VARYING_COMPONENTS if self.api == Api::Es3 => {
                Value::int(4 * limits::MAX_VARYING_VECTORS)
            }
            super::es3::GL_MAX_VERTEX_OUTPUT_COMPONENTS if self.api == Api::Es3 => {
                Value::int(4 * kandelo_glsl::check::MAX_VERTEX_OUTPUT_VECTORS)
            }
            super::es3::GL_MAX_FRAGMENT_INPUT_COMPONENTS if self.api == Api::Es3 => {
                Value::int(4 * kandelo_glsl::check::MAX_FRAGMENT_INPUT_VECTORS)
            }
            // ES 3.0.6 Table 6.32: each stage's default-block uniform
            // vectors in components, as the vectors are reported.
            super::es3::GL_MAX_VERTEX_UNIFORM_COMPONENTS if self.api == Api::Es3 => {
                Value::int(4 * limits::MAX_VERTEX_UNIFORM_VECTORS_ES3)
            }
            super::es3::GL_MAX_FRAGMENT_UNIFORM_COMPONENTS if self.api == Api::Es3 => {
                Value::int(4 * limits::MAX_FRAGMENT_UNIFORM_VECTORS_ES3)
            }
            // ES 3.0.6 Table 6.32: the texel offsets the GLSL ES 3.00 front
            // end accepts (`gl_MinProgramTexelOffset`,
            // `gl_MaxProgramTexelOffset`), ES 3.0's minimums.
            super::es3::GL_MIN_PROGRAM_TEXEL_OFFSET if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MIN_PROGRAM_TEXEL_OFFSET)
            }
            super::es3::GL_MAX_PROGRAM_TEXEL_OFFSET if self.api == Api::Es3 => {
                Value::int(kandelo_glsl::check::MAX_PROGRAM_TEXEL_OFFSET)
            }
            // ES 3.0.6 Table 6.36: ES 3.0's minimums, which the linker
            // checks captured varyings against.
            super::es3::GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS if self.api == Api::Es3 => {
                Value::int(limits::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS)
            }
            super::es3::GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS if self.api == Api::Es3 => {
                Value::int(limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS)
            }
            super::es3::GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS if self.api == Api::Es3 => {
                Value::int(limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS)
            }
            GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS => Value::int(limits::MAX_COMBINED_TEXTURE_IMAGE_UNITS),
            GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS => Value::int(limits::MAX_VERTEX_TEXTURE_IMAGE_UNITS),
            GL_MAX_TEXTURE_IMAGE_UNITS => Value::int(limits::MAX_TEXTURE_IMAGE_UNITS),
            GL_MAX_FRAGMENT_UNIFORM_VECTORS => Value::int(match self.api() {
                Api::Es2 => limits::MAX_FRAGMENT_UNIFORM_VECTORS,
                Api::Es3 => limits::MAX_FRAGMENT_UNIFORM_VECTORS_ES3,
            }),
            GL_MAX_RENDERBUFFER_SIZE => Value::int(limits::MAX_RENDERBUFFER_SIZE),
            // §4.4.6: the default framebuffer's are the config's (RGBA8888
            // and its depth and stencil), surfaceless there is no color
            // buffer, and a complete framebuffer object's are its images'.
            GL_RED_BITS => Value::int(color[0]),
            GL_GREEN_BITS => Value::int(color[1]),
            GL_BLUE_BITS => Value::int(color[2]),
            GL_ALPHA_BITS => Value::int(color[3]),
            GL_DEPTH_BITS => Value::int(fbs.depth),
            GL_STENCIL_BITS => Value::int(fbs.stencil),
            // §4.3.1: the second pair ReadPixels takes is the color buffer's
            // own; with none (or an incomplete framebuffer) it is the first.
            GL_IMPLEMENTATION_COLOR_READ_FORMAT => Value::enumerant(fbs.read.map_or(GL_RGBA, |c| c.0)),
            GL_IMPLEMENTATION_COLOR_READ_TYPE => Value::enumerant(fbs.read.map_or(GL_UNSIGNED_BYTE, |c| c.1)),
            GL_RENDERBUFFER_BINDING => Value::Uint(self.renderbuffer),
            GL_FRAMEBUFFER_BINDING => Value::Uint(self.framebuffer),
            _ => return None,
        })
    }
}

/// The texture target a sampler of GL type `ty` reads (ES 3.0.6 Table
/// 2.10, and `GL_TEXTURE_EXTERNAL_OES` for a `samplerExternalOES`).
fn sampler_target(ty: GLenum) -> GLenum {
    if ty == GL_SAMPLER_EXTERNAL_OES {
        return GL_TEXTURE_EXTERNAL_OES;
    }
    uni::sampler(ty).map_or(GL_TEXTURE_2D, |(target, _)| target)
}

/// What a sampler of GL type `ty` returns; a `samplerExternalOES`, floats.
fn sampler_kind(ty: GLenum) -> SampleKind {
    uni::sampler(ty).map_or(SampleKind::Float, |(_, kind)| kind)
}

/// The index of `target`'s bindings and default texture: 0 for
/// `GL_TEXTURE_2D`, 1 for `GL_TEXTURE_CUBE_MAP`, 2 for
/// `GL_TEXTURE_EXTERNAL_OES`, 3 for `GL_TEXTURE_3D`, 4 for
/// `GL_TEXTURE_2D_ARRAY`.
pub(crate) fn texture_slot(target: GLenum) -> usize {
    match target {
        GL_TEXTURE_CUBE_MAP => 1,
        GL_TEXTURE_EXTERNAL_OES => 2,
        super::es3::GL_TEXTURE_3D => 3,
        super::es3::GL_TEXTURE_2D_ARRAY => 4,
        _ => 0,
    }
}

/// A buffer a blit reads or writes: its format, and the image it is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlitBuffer {
    pub renderable: Renderable,
    pub image: BlitImage,
}

/// The image a blit buffer is: the surface's at a point, or an object's
/// storage (`Storage`) at (face, level, layer).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BlitImage {
    Surface(usize),
    Object(Vec<Storage>, (GLenum, i32, i32)),
}

impl BlitImage {
    /// Whether `self` and `other` are one image: the same surface buffer,
    /// or objects sharing storage, at the same face, level and layer.
    pub fn same(&self, other: &BlitImage) -> bool {
        match (self, other) {
            (BlitImage::Surface(a), BlitImage::Surface(b)) => a == b,
            (BlitImage::Object(a, at), BlitImage::Object(b, bt)) => at == bt && a.iter().any(|s| b.contains(s)),
            _ => false,
        }
    }
}

/// Executor storage an object's images live in (slice 7 Task 1 review
/// M1): an object's own executor texture or renderbuffer, a dma-buf's BO
/// by GEM handle, or a GL-object EGLImage by its EGL handle. Objects that
/// share one share a WebGL object in the executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Storage {
    Texture(u32),
    Renderbuffer(u32),
    Bo(u32),
    Image(usize),
}

/// A rectangle's y in storage `flip` flips (a window's, of that height):
/// `H - (y + h)`, else `y`.
pub fn flip_y(flip: Option<i32>, y: i32, h: i32) -> i32 {
    match flip {
        Some(height) => height.saturating_sub(y.saturating_add(h)),
        None => y,
    }
}
