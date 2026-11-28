//! The kgpu command-stream wire format.
//!
//! Ownership: this crate is the single definition of the bytes a guest GL
//! driver writes and the GPU executor reads. Keeping it `no_std`,
//! dependency-free and allocation-free lets the same code run inside a guest
//! process, inside the kernel module, and in host tests, and lets
//! `cargo xtask dump-abi` derive the C header from these definitions instead
//! of a hand-kept copy.
//!
//! Layout (all fields little-endian, every record 4-byte aligned):
//!
//! ```text
//! stream header  { magic: u32, version: u16, reserved: u16,
//!                  context: u32, record_bytes: u32 }          16 bytes
//! record         { op: u16, flags: u16, len: u32 } + payload   8 + len
//! ```
//!
//! `record_bytes` counts every record byte after the stream header, so a
//! reader can bound its single copy of the stream before interpreting it.
//!
//! Version 3 gives a surface depth and stencil buffers (`SurfaceCreate`
//! carries their bit counts) and adds `SetState`, the rasterization state
//! a clear obeys (see `StateBlock`). Version 2 streams are refused: their
//! `SurfaceCreate` payload is 4 bytes shorter.
//!
//! Version 2 added named, sized surfaces: a context starts with none, and
//! `SurfaceCreate`, `SurfaceBind` and `SurfaceDestroy` manage them by a
//! nonzero name the guest driver chooses within its context. Name 0 is
//! never a surface; binding 0 leaves the context with no draw surface.
//! Version 1 streams are refused, since they assume the fixed 4x4 surface
//! version 1 gave every context.
//! Decoding treats the input as hostile: all arithmetic is checked and every
//! malformed input yields a `StreamError`, never a panic.
#![cfg_attr(not(test), no_std)]

pub const KGPU_STREAM_VERSION: u16 = 3;
/// "KKGU" read as little-endian bytes.
pub const KGPU_STREAM_MAGIC: u32 = 0x5547_4B4B;
pub const STREAM_HEADER_SIZE: usize = 16;
pub const RECORD_HEADER_SIZE: usize = 8;

/// Clear mask bits use the WebGL values so the driver passes GL masks through.
pub const CLEAR_COLOR_BIT: u32 = 0x4000;
pub const CLEAR_DEPTH_BIT: u32 = 0x100;
pub const CLEAR_STENCIL_BIT: u32 = 0x400;

pub const VIEWPORT_PAYLOAD_SIZE: u32 = 16;
pub const CLEAR_COLOR_PAYLOAD_SIZE: u32 = 16;
pub const CLEAR_PAYLOAD_SIZE: u32 = 4;
pub const READ_PIXELS_PAYLOAD_SIZE: u32 = 20;
pub const SURFACE_CREATE_PAYLOAD_SIZE: u32 = 16;
pub const SURFACE_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const SURFACE_BIND_PAYLOAD_SIZE: u32 = 4;
pub const SET_STATE_PAYLOAD_SIZE: u32 = 40;

/// `SetState` presence bits: which fields of the block the record sets.
pub const STATE_SCISSOR_BOX: u32 = 1 << 0;
pub const STATE_SCISSOR_TEST: u32 = 1 << 1;
pub const STATE_DITHER: u32 = 1 << 2;
pub const STATE_COLOR_MASK: u32 = 1 << 3;
pub const STATE_DEPTH_MASK: u32 = 1 << 4;
pub const STATE_STENCIL_MASK: u32 = 1 << 5;
pub const STATE_CLEAR_DEPTH: u32 = 1 << 6;
pub const STATE_CLEAR_STENCIL: u32 = 1 << 7;
const STATE_KNOWN: u32 = (1 << 8) - 1;

/// `SetState` flag bits, each meaningful only with its presence bit.
pub const FLAG_SCISSOR_TEST: u32 = 1 << 0;
pub const FLAG_DITHER: u32 = 1 << 1;
/// Four bits, red at the lowest.
pub const FLAG_COLOR_MASK_SHIFT: u32 = 2;
pub const FLAG_DEPTH_MASK: u32 = 1 << 6;

/// The largest surface width or height a stream may create. It matches the
/// `GL_MAX_VIEWPORT_DIMS` the guest driver reports, and every WebGL 2
/// implementation supports renderbuffers this large.
pub const MAX_SURFACE_DIM: u32 = 4096;

/// The depth and stencil bit counts a surface may have, as (depth,
/// stencil): the guest driver's three EGL configs.
pub const SURFACE_DEPTH_STENCIL: [(u8, u8); 3] = [(0, 0), (24, 0), (24, 8)];

/// The rasterization state a clear obeys, as one `SetState` record sets
/// it: each `Some` field changes that state of the context, and each
/// `None` leaves it as it is.
///
/// A new context starts with OpenGL ES 2.0's initial values (scissor test
/// and dither as GL leaves them: off and on; every write mask all ones;
/// clear depth 1.0 and clear stencil 0) except the scissor box, which
/// starts at 0,0,0,0 as the viewport does: GL gives both the first draw
/// surface's size, which the guest driver encodes when it binds one.
///
/// Wire layout (40 bytes, little-endian):
///
/// ```text
///  0 present: u32        STATE_* bits; no other bit may be set
///  4 scissor_box: [i32; 4]
/// 20 flags: u32          FLAG_* bits
/// 24 stencil_mask: [u32; 2]  front, back
/// 32 clear_depth: f32
/// 36 clear_stencil: i32
/// ```
///
/// Every byte of a field that is not present, and every flag bit of one,
/// must be zero, so a reader never silently ignores a value.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StateBlock {
    pub scissor_box: Option<[i32; 4]>,
    pub scissor_test: Option<bool>,
    pub dither: Option<bool>,
    /// Red, green, blue, alpha.
    pub color_mask: Option<[bool; 4]>,
    pub depth_mask: Option<bool>,
    /// Front, back.
    pub stencil_mask: Option<[u32; 2]>,
    pub clear_depth: Option<f32>,
    pub clear_stencil: Option<i32>,
}

impl StateBlock {
    pub fn is_empty(&self) -> bool {
        *self == StateBlock::default()
    }

    fn encode(&self) -> [u8; SET_STATE_PAYLOAD_SIZE as usize] {
        let mut b = [0u8; SET_STATE_PAYLOAD_SIZE as usize];
        let mut present = 0;
        let mut flags = 0;
        if let Some(r) = self.scissor_box {
            present |= STATE_SCISSOR_BOX;
            for (i, v) in r.iter().enumerate() {
                b[4 + 4 * i..8 + 4 * i].copy_from_slice(&v.to_le_bytes());
            }
        }
        if let Some(on) = self.scissor_test {
            present |= STATE_SCISSOR_TEST;
            flags |= if on { FLAG_SCISSOR_TEST } else { 0 };
        }
        if let Some(on) = self.dither {
            present |= STATE_DITHER;
            flags |= if on { FLAG_DITHER } else { 0 };
        }
        if let Some(mask) = self.color_mask {
            present |= STATE_COLOR_MASK;
            for (i, &on) in mask.iter().enumerate() {
                flags |= u32::from(on) << (FLAG_COLOR_MASK_SHIFT + i as u32);
            }
        }
        if let Some(on) = self.depth_mask {
            present |= STATE_DEPTH_MASK;
            flags |= if on { FLAG_DEPTH_MASK } else { 0 };
        }
        if let Some([front, back]) = self.stencil_mask {
            present |= STATE_STENCIL_MASK;
            b[24..28].copy_from_slice(&front.to_le_bytes());
            b[28..32].copy_from_slice(&back.to_le_bytes());
        }
        if let Some(d) = self.clear_depth {
            present |= STATE_CLEAR_DEPTH;
            b[32..36].copy_from_slice(&d.to_le_bytes());
        }
        if let Some(s) = self.clear_stencil {
            present |= STATE_CLEAR_STENCIL;
            b[36..40].copy_from_slice(&s.to_le_bytes());
        }
        b[0..4].copy_from_slice(&present.to_le_bytes());
        b[20..24].copy_from_slice(&flags.to_le_bytes());
        b
    }

    /// `None` if a bit or byte the layout reserves is set.
    fn decode(p: &[u8]) -> Option<StateBlock> {
        let present = u32_at(p, 0);
        let flags = u32_at(p, 20);
        if present & !STATE_KNOWN != 0 {
            return None;
        }
        let has = |bit: u32| present & bit != 0;
        // The flag bits each presence bit owns, and the bytes each owns.
        let mut owned_flags = 0;
        let mut owned = [false; 40];
        let mut own = |range: core::ops::Range<usize>| owned[range].iter_mut().for_each(|o| *o = true);
        for (bit, flag) in [
            (STATE_SCISSOR_TEST, FLAG_SCISSOR_TEST),
            (STATE_DITHER, FLAG_DITHER),
            (STATE_COLOR_MASK, 0xF << FLAG_COLOR_MASK_SHIFT),
            (STATE_DEPTH_MASK, FLAG_DEPTH_MASK),
        ] {
            if has(bit) {
                owned_flags |= flag;
            }
        }
        own(0..4);
        own(20..24);
        if has(STATE_SCISSOR_BOX) {
            own(4..20);
        }
        if has(STATE_STENCIL_MASK) {
            own(24..32);
        }
        if has(STATE_CLEAR_DEPTH) {
            own(32..36);
        }
        if has(STATE_CLEAR_STENCIL) {
            own(36..40);
        }
        if flags & !owned_flags != 0 || p.iter().zip(owned).any(|(&byte, owned)| !owned && byte != 0) {
            return None;
        }
        let flag = |f: u32| flags & f != 0;
        Some(StateBlock {
            scissor_box: has(STATE_SCISSOR_BOX)
                .then(|| [i32_at(p, 4), i32_at(p, 8), i32_at(p, 12), i32_at(p, 16)]),
            scissor_test: has(STATE_SCISSOR_TEST).then(|| flag(FLAG_SCISSOR_TEST)),
            dither: has(STATE_DITHER).then(|| flag(FLAG_DITHER)),
            color_mask: has(STATE_COLOR_MASK)
                .then(|| [0, 1, 2, 3].map(|i| flag(1 << (FLAG_COLOR_MASK_SHIFT + i)))),
            depth_mask: has(STATE_DEPTH_MASK).then(|| flag(FLAG_DEPTH_MASK)),
            stencil_mask: has(STATE_STENCIL_MASK).then(|| [u32_at(p, 24), u32_at(p, 28)]),
            clear_depth: has(STATE_CLEAR_DEPTH).then(|| f32_at(p, 32)),
            clear_stencil: has(STATE_CLEAR_STENCIL).then(|| i32_at(p, 36)),
        })
    }
}

/// The fixed implementation-dependent values the guest driver reports
/// (GLES 2.0.25 tables 6.18-6.20), as WebGL 2 `getParameter` pnames, and
/// the renderer limits the executor requires before it accepts a context.
///
/// WHY here: the driver answers these queries in process and the executor
/// checks them against the real renderer, so both read one definition.
/// Each value is at or below what Firefox 155, WebKit 26.6 and Chromium
/// 153 report on this project's test machines; a renderer that cannot
/// meet one would make the driver's answer untrue, so the executor
/// refuses its contexts (`ENOTSUP`) instead.
pub mod limits {
    pub const GL_SUBPIXEL_BITS: u32 = 0x0D50;
    pub const GL_MAX_TEXTURE_SIZE: u32 = 0x0D33;
    pub const GL_MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 0x851C;
    pub const GL_MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
    pub const GL_ALIASED_POINT_SIZE_RANGE: u32 = 0x846D;
    pub const GL_ALIASED_LINE_WIDTH_RANGE: u32 = 0x846E;
    pub const GL_MAX_VERTEX_ATTRIBS: u32 = 0x8869;
    pub const GL_MAX_VERTEX_UNIFORM_VECTORS: u32 = 0x8DFB;
    pub const GL_MAX_VARYING_VECTORS: u32 = 0x8DFC;
    pub const GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS: u32 = 0x8B4D;
    pub const GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4C;
    pub const GL_MAX_TEXTURE_IMAGE_UNITS: u32 = 0x8872;
    pub const GL_MAX_FRAGMENT_UNIFORM_VECTORS: u32 = 0x8DFD;
    pub const GL_MAX_RENDERBUFFER_SIZE: u32 = 0x84E8;

    pub const SUBPIXEL_BITS: i32 = 4;
    pub const MAX_TEXTURE_SIZE: i32 = 4096;
    pub const MAX_CUBE_MAP_TEXTURE_SIZE: i32 = 4096;
    pub const MAX_RENDERBUFFER_SIZE: i32 = 4096;
    /// Also the largest surface (`MAX_SURFACE_DIM`).
    pub const MAX_VIEWPORT_DIM: i32 = super::MAX_SURFACE_DIM as i32;
    pub const MAX_VERTEX_ATTRIBS: i32 = 16;
    pub const MAX_TEXTURE_IMAGE_UNITS: i32 = 16;
    pub const MAX_VERTEX_TEXTURE_IMAGE_UNITS: i32 = 16;
    pub const MAX_COMBINED_TEXTURE_IMAGE_UNITS: i32 = 32;
    pub const MAX_VERTEX_UNIFORM_VECTORS: i32 = 256;
    pub const MAX_FRAGMENT_UNIFORM_VECTORS: i32 = 224;
    pub const MAX_VARYING_VECTORS: i32 = 15;
    /// The aliased point size range. Its top is the lowest the three
    /// engines report (Firefox 155 on Apple GPUs: 1..64; WebKit: 1..511;
    /// Chromium's SwiftShader: 1..1023). GLES 2.0 requires only 1.
    pub const ALIASED_POINT_SIZE_RANGE: [i32; 2] = [1, 64];
    pub const ALIASED_LINE_WIDTH_RANGE: [i32; 2] = [1, 1];
}

/// How a renderer value must compare with the driver's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    /// The renderer supports at least `value` (a maximum).
    AtLeast,
    /// The renderer's value is at most `value` (the low end of a range).
    AtMost,
}

/// One renderer limit: component `index` of `getParameter(pname)`.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub pname: u32,
    pub index: u32,
    pub bound: Bound,
    pub value: i32,
}

impl Limit {
    /// Whether a renderer reporting `have` meets this limit. NaN (no
    /// answer) meets none.
    pub fn met_by(&self, have: f64) -> bool {
        match self.bound {
            Bound::AtLeast => have >= f64::from(self.value),
            Bound::AtMost => have <= f64::from(self.value),
        }
    }
}

const fn at_least(pname: u32, index: u32, value: i32) -> Limit {
    Limit { pname, index, bound: Bound::AtLeast, value }
}

/// Every renderer limit behind a fixed value in `limits`.
pub const REQUIRED_LIMITS: &[Limit] = {
    use limits::*;
    &[
        at_least(GL_SUBPIXEL_BITS, 0, SUBPIXEL_BITS),
        at_least(GL_MAX_TEXTURE_SIZE, 0, MAX_TEXTURE_SIZE),
        at_least(GL_MAX_CUBE_MAP_TEXTURE_SIZE, 0, MAX_CUBE_MAP_TEXTURE_SIZE),
        at_least(GL_MAX_RENDERBUFFER_SIZE, 0, MAX_RENDERBUFFER_SIZE),
        at_least(GL_MAX_VIEWPORT_DIMS, 0, MAX_VIEWPORT_DIM),
        at_least(GL_MAX_VIEWPORT_DIMS, 1, MAX_VIEWPORT_DIM),
        Limit { pname: GL_ALIASED_POINT_SIZE_RANGE, index: 0, bound: Bound::AtMost, value: ALIASED_POINT_SIZE_RANGE[0] },
        at_least(GL_ALIASED_POINT_SIZE_RANGE, 1, ALIASED_POINT_SIZE_RANGE[1]),
        Limit { pname: GL_ALIASED_LINE_WIDTH_RANGE, index: 0, bound: Bound::AtMost, value: ALIASED_LINE_WIDTH_RANGE[0] },
        at_least(GL_ALIASED_LINE_WIDTH_RANGE, 1, ALIASED_LINE_WIDTH_RANGE[1]),
        at_least(GL_MAX_VERTEX_ATTRIBS, 0, MAX_VERTEX_ATTRIBS),
        at_least(GL_MAX_VERTEX_UNIFORM_VECTORS, 0, MAX_VERTEX_UNIFORM_VECTORS),
        at_least(GL_MAX_VARYING_VECTORS, 0, MAX_VARYING_VECTORS),
        at_least(GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS, 0, MAX_COMBINED_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS, 0, MAX_VERTEX_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_TEXTURE_IMAGE_UNITS, 0, MAX_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_FRAGMENT_UNIFORM_VECTORS, 0, MAX_FRAGMENT_UNIFORM_VECTORS),
    ]
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Op {
    Viewport = 1,
    ClearColor = 2,
    Clear = 3,
    /// RGBA8 into entry `buffer` of the submission's buffer table.
    ReadPixels = 4,
    /// Create surface `surface` of `width`x`height` RGBA8, with
    /// `depth_bits` and `stencil_bits` of depth and stencil buffer (one of
    /// `SURFACE_DEPTH_STENCIL`), in the context.
    SurfaceCreate = 5,
    SurfaceDestroy = 6,
    /// Make `surface` the context's draw and read surface; 0 = none.
    SurfaceBind = 7,
    /// Set the context's clear-time rasterization state (`StateBlock`).
    SetState = 8,
}

impl Op {
    pub fn from_u16(v: u16) -> Option<Op> {
        match v {
            1 => Some(Op::Viewport),
            2 => Some(Op::ClearColor),
            3 => Some(Op::Clear),
            4 => Some(Op::ReadPixels),
            5 => Some(Op::SurfaceCreate),
            6 => Some(Op::SurfaceDestroy),
            7 => Some(Op::SurfaceBind),
            8 => Some(Op::SetState),
            _ => None,
        }
    }

    pub fn payload_size(self) -> u32 {
        match self {
            Op::Viewport => VIEWPORT_PAYLOAD_SIZE,
            Op::ClearColor => CLEAR_COLOR_PAYLOAD_SIZE,
            Op::Clear => CLEAR_PAYLOAD_SIZE,
            Op::ReadPixels => READ_PIXELS_PAYLOAD_SIZE,
            Op::SurfaceCreate => SURFACE_CREATE_PAYLOAD_SIZE,
            Op::SurfaceDestroy => SURFACE_DESTROY_PAYLOAD_SIZE,
            Op::SurfaceBind => SURFACE_BIND_PAYLOAD_SIZE,
            Op::SetState => SET_STATE_PAYLOAD_SIZE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Viewport { x: i32, y: i32, w: i32, h: i32 },
    ClearColor { r: f32, g: f32, b: f32, a: f32 },
    Clear { mask: u32 },
    ReadPixels { x: i32, y: i32, w: i32, h: i32, buffer: u32 },
    SurfaceCreate { surface: u32, width: u32, height: u32, depth_bits: u8, stencil_bits: u8 },
    SurfaceDestroy { surface: u32 },
    SurfaceBind { surface: u32 },
    SetState(StateBlock),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    BadMagic,
    BadVersion,
    Truncated,
    Misaligned,
    UnknownOp(u16),
    BadLength { op: u16, len: u32 },
    /// A payload sets a bit or byte its layout reserves.
    BadField { op: u16 },
    Overflow,
}

/// Writes records into a caller-owned buffer. The stream header is
/// reserved up front and finalized by `finish`, so the encoder never
/// allocates and a too-small buffer is reported rather than truncated.
pub struct Encoder<'a> {
    out: &'a mut [u8],
    context: u32,
    pos: usize,
    overflowed: bool,
}

impl<'a> Encoder<'a> {
    pub fn new(out: &'a mut [u8], context: u32) -> Self {
        let overflowed = out.len() < STREAM_HEADER_SIZE;
        Encoder { out, context, pos: STREAM_HEADER_SIZE, overflowed }
    }

    fn record(&mut self, op: Op, payload: &[u8]) -> Result<(), StreamError> {
        if self.overflowed {
            return Err(StreamError::Overflow);
        }
        let end = self
            .pos
            .checked_add(RECORD_HEADER_SIZE)
            .and_then(|e| e.checked_add(payload.len()))
            .ok_or(StreamError::Overflow)?;
        if end > self.out.len() {
            // Later records must not follow a dropped one.
            self.overflowed = true;
            return Err(StreamError::Overflow);
        }
        let p = self.pos;
        self.out[p..p + 2].copy_from_slice(&(op as u16).to_le_bytes());
        self.out[p + 2..p + 4].copy_from_slice(&0u16.to_le_bytes());
        self.out[p + 4..p + 8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        self.out[p + 8..end].copy_from_slice(payload);
        self.pos = end;
        Ok(())
    }

    pub fn viewport(&mut self, x: i32, y: i32, w: i32, h: i32) -> Result<(), StreamError> {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&x.to_le_bytes());
        b[4..8].copy_from_slice(&y.to_le_bytes());
        b[8..12].copy_from_slice(&w.to_le_bytes());
        b[12..16].copy_from_slice(&h.to_le_bytes());
        self.record(Op::Viewport, &b)
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b_: f32, a: f32) -> Result<(), StreamError> {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&r.to_le_bytes());
        b[4..8].copy_from_slice(&g.to_le_bytes());
        b[8..12].copy_from_slice(&b_.to_le_bytes());
        b[12..16].copy_from_slice(&a.to_le_bytes());
        self.record(Op::ClearColor, &b)
    }

    pub fn clear(&mut self, mask: u32) -> Result<(), StreamError> {
        self.record(Op::Clear, &mask.to_le_bytes())
    }

    pub fn read_pixels(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        buffer: u32,
    ) -> Result<(), StreamError> {
        let mut b = [0u8; 20];
        b[0..4].copy_from_slice(&x.to_le_bytes());
        b[4..8].copy_from_slice(&y.to_le_bytes());
        b[8..12].copy_from_slice(&w.to_le_bytes());
        b[12..16].copy_from_slice(&h.to_le_bytes());
        b[16..20].copy_from_slice(&buffer.to_le_bytes());
        self.record(Op::ReadPixels, &b)
    }

    pub fn surface_create(
        &mut self,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
    ) -> Result<(), StreamError> {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&surface.to_le_bytes());
        b[4..8].copy_from_slice(&width.to_le_bytes());
        b[8..12].copy_from_slice(&height.to_le_bytes());
        b[12] = depth_bits;
        b[13] = stencil_bits;
        self.record(Op::SurfaceCreate, &b)
    }

    pub fn set_state(&mut self, block: &StateBlock) -> Result<(), StreamError> {
        self.record(Op::SetState, &block.encode())
    }

    pub fn surface_destroy(&mut self, surface: u32) -> Result<(), StreamError> {
        self.record(Op::SurfaceDestroy, &surface.to_le_bytes())
    }

    pub fn surface_bind(&mut self, surface: u32) -> Result<(), StreamError> {
        self.record(Op::SurfaceBind, &surface.to_le_bytes())
    }

    /// Writes the stream header and returns the total stream length.
    pub fn finish(self) -> Result<usize, StreamError> {
        if self.overflowed {
            return Err(StreamError::Overflow);
        }
        let record_bytes = (self.pos - STREAM_HEADER_SIZE) as u32;
        let o = self.out;
        o[0..4].copy_from_slice(&KGPU_STREAM_MAGIC.to_le_bytes());
        o[4..6].copy_from_slice(&KGPU_STREAM_VERSION.to_le_bytes());
        o[6..8].copy_from_slice(&0u16.to_le_bytes());
        o[8..12].copy_from_slice(&self.context.to_le_bytes());
        o[12..16].copy_from_slice(&record_bytes.to_le_bytes());
        Ok(self.pos)
    }
}

pub struct Decoded<'a> {
    pub context: u32,
    pub records: RecordIter<'a>,
}

#[derive(Clone)]
pub struct RecordIter<'a> {
    rest: &'a [u8],
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    u32_at(b, i) as i32
}
fn f32_at(b: &[u8], i: usize) -> f32 {
    f32::from_bits(u32_at(b, i))
}

/// Validates the stream header and bounds the record region to the
/// header's `record_bytes`; records themselves are validated lazily.
pub fn decode(bytes: &[u8]) -> Result<Decoded<'_>, StreamError> {
    if bytes.len() < STREAM_HEADER_SIZE {
        return Err(StreamError::Truncated);
    }
    if u32_at(bytes, 0) != KGPU_STREAM_MAGIC {
        return Err(StreamError::BadMagic);
    }
    if u16::from_le_bytes([bytes[4], bytes[5]]) != KGPU_STREAM_VERSION {
        return Err(StreamError::BadVersion);
    }
    let context = u32_at(bytes, 8);
    let record_bytes = u32_at(bytes, 12) as usize;
    let end = STREAM_HEADER_SIZE
        .checked_add(record_bytes)
        .ok_or(StreamError::Truncated)?;
    if end > bytes.len() {
        return Err(StreamError::Truncated);
    }
    Ok(Decoded { context, records: RecordIter { rest: &bytes[STREAM_HEADER_SIZE..end] } })
}

impl<'a> Iterator for RecordIter<'a> {
    type Item = Result<Command, StreamError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let r = self.parse();
        if r.is_err() {
            // A malformed record leaves no trustworthy boundary to resume at.
            self.rest = &[];
        }
        Some(r)
    }
}

impl<'a> RecordIter<'a> {
    fn parse(&mut self) -> Result<Command, StreamError> {
        let b = self.rest;
        if b.len() < RECORD_HEADER_SIZE {
            return Err(StreamError::Truncated);
        }
        let op = u16::from_le_bytes([b[0], b[1]]);
        let len = u32_at(b, 4);
        if len % 4 != 0 {
            return Err(StreamError::Misaligned);
        }
        let total = (len as usize)
            .checked_add(RECORD_HEADER_SIZE)
            .ok_or(StreamError::Truncated)?;
        if total > b.len() {
            return Err(StreamError::Truncated);
        }
        let known = Op::from_u16(op).ok_or(StreamError::UnknownOp(op))?;
        if known.payload_size() != len {
            return Err(StreamError::BadLength { op, len });
        }
        let p = &b[RECORD_HEADER_SIZE..total];
        let cmd = match known {
            Op::Viewport => Command::Viewport {
                x: i32_at(p, 0),
                y: i32_at(p, 4),
                w: i32_at(p, 8),
                h: i32_at(p, 12),
            },
            Op::ClearColor => Command::ClearColor {
                r: f32_at(p, 0),
                g: f32_at(p, 4),
                b: f32_at(p, 8),
                a: f32_at(p, 12),
            },
            Op::Clear => Command::Clear { mask: u32_at(p, 0) },
            Op::ReadPixels => Command::ReadPixels {
                x: i32_at(p, 0),
                y: i32_at(p, 4),
                w: i32_at(p, 8),
                h: i32_at(p, 12),
                buffer: u32_at(p, 16),
            },
            Op::SurfaceCreate => {
                if p[14] != 0 || p[15] != 0 {
                    return Err(StreamError::BadField { op });
                }
                Command::SurfaceCreate {
                    surface: u32_at(p, 0),
                    width: u32_at(p, 4),
                    height: u32_at(p, 8),
                    depth_bits: p[12],
                    stencil_bits: p[13],
                }
            }
            Op::SurfaceDestroy => Command::SurfaceDestroy { surface: u32_at(p, 0) },
            Op::SurfaceBind => Command::SurfaceBind { surface: u32_at(p, 0) },
            Op::SetState => Command::SetState(StateBlock::decode(p).ok_or(StreamError::BadField { op })?),
        };
        self.rest = &b[total..];
        Ok(cmd)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(buf: &mut [u8]) -> usize {
        let mut e = Encoder::new(buf, 7);
        e.viewport(0, 0, 4, 4).unwrap();
        e.clear_color(0.25, 0.5, 0.75, 1.0).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        e.read_pixels(0, 0, 4, 4, 0).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn encode_decode_roundtrip() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let d = decode(&buf[..n]).unwrap();
        assert_eq!(d.context, 7);
        let cmds: Vec<_> = d.records.collect::<Result<_, _>>().unwrap();
        assert_eq!(
            cmds,
            vec![
                Command::Viewport { x: 0, y: 0, w: 4, h: 4 },
                Command::ClearColor { r: 0.25, g: 0.5, b: 0.75, a: 1.0 },
                Command::Clear { mask: 0x4000 },
                Command::ReadPixels { x: 0, y: 0, w: 4, h: 4, buffer: 0 },
            ]
        );
    }

    #[test]
    fn rejects_bad_magic_version_truncation() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let good = buf[..n].to_vec();

        let mut m = good.clone();
        m[0] ^= 0xff;
        assert_eq!(decode(&m).err(), Some(StreamError::BadMagic));

        let mut v = good.clone();
        v[4] = KGPU_STREAM_VERSION as u8 + 1;
        assert_eq!(decode(&v).err(), Some(StreamError::BadVersion));

        assert_eq!(decode(&good[..8]).err(), Some(StreamError::Truncated));
        assert_eq!(decode(&good[..n - 1]).err(), Some(StreamError::Truncated));
    }

    #[test]
    fn rejects_unknown_op_and_wrong_length() {
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 1);
        e.clear(0).unwrap();
        let n = e.finish().unwrap();

        let mut unk = buf[..n].to_vec();
        unk[16] = 99;
        let d = decode(&unk).unwrap();
        let r: Vec<_> = d.records.collect();
        assert_eq!(r, vec![Err(StreamError::UnknownOp(99))]);

        // ClearColor needs 16 payload bytes; give it 12.
        let mut bad = Vec::new();
        bad.extend_from_slice(&KGPU_STREAM_MAGIC.to_le_bytes());
        bad.extend_from_slice(&KGPU_STREAM_VERSION.to_le_bytes());
        bad.extend_from_slice(&0u16.to_le_bytes());
        bad.extend_from_slice(&1u32.to_le_bytes());
        bad.extend_from_slice(&20u32.to_le_bytes());
        bad.extend_from_slice(&2u16.to_le_bytes());
        bad.extend_from_slice(&0u16.to_le_bytes());
        bad.extend_from_slice(&12u32.to_le_bytes());
        bad.extend_from_slice(&[0u8; 12]);
        let r: Vec<_> = decode(&bad).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::BadLength { op: 2, len: 12 })]);
    }

    #[test]
    fn rejects_misaligned_and_oversized_lengths() {
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 1);
        e.clear(0).unwrap();
        let n = e.finish().unwrap();
        let mut m = buf[..n].to_vec();
        m[20] = 3;
        let r: Vec<_> = decode(&m).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::Misaligned)]);
        let mut m = buf[..n].to_vec();
        m[20..24].copy_from_slice(&u32::MAX.wrapping_sub(3).to_le_bytes());
        let r: Vec<_> = decode(&m).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::Truncated)]);
    }

    #[test]
    fn surface_ops_round_trip() {
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 3);
        e.surface_create(5, 16, 8, 0, 0).unwrap();
        e.surface_bind(5).unwrap();
        e.surface_bind(0).unwrap();
        e.surface_destroy(5).unwrap();
        let n = e.finish().unwrap();
        let d = decode(&buf[..n]).unwrap();
        assert_eq!(d.context, 3);
        let cmds: Vec<_> = d.records.collect::<Result<_, _>>().unwrap();
        assert_eq!(
            cmds,
            vec![
                Command::SurfaceCreate { surface: 5, width: 16, height: 8, depth_bits: 0, stencil_bits: 0 },
                Command::SurfaceBind { surface: 5 },
                Command::SurfaceBind { surface: 0 },
                Command::SurfaceDestroy { surface: 5 },
            ]
        );
        // Each op's payload is exactly its declared size.
        assert_eq!(n, STREAM_HEADER_SIZE + 4 * RECORD_HEADER_SIZE + 16 + 4 + 4 + 4);
    }

    #[test]
    fn rejects_version_1_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v1 = buf[..n].to_vec();
        v1[4..6].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(decode(&v1).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn surface_create_carries_depth_and_stencil_bits() {
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.surface_create(5, 16, 8, 24, 8).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 16);
        let cmds: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(cmds, vec![Command::SurfaceCreate { surface: 5, width: 16, height: 8, depth_bits: 24, stencil_bits: 8 }]);
        // The two bytes after the bit counts are reserved and must be zero.
        let mut bad = buf[..n].to_vec();
        bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 14] = 1;
        let r: Vec<_> = decode(&bad).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::BadField { op: Op::SurfaceCreate as u16 })]);
    }

    #[test]
    fn set_state_round_trips_only_present_fields() {
        let full = StateBlock {
            scissor_box: Some([1, -2, 3, 4]),
            scissor_test: Some(true),
            dither: Some(false),
            color_mask: Some([true, false, true, false]),
            depth_mask: Some(false),
            stencil_mask: Some([0xFF, 0x0F]),
            clear_depth: Some(0.25),
            clear_stencil: Some(-7),
        };
        for block in [StateBlock::default(), full, StateBlock { dither: Some(true), ..StateBlock::default() }] {
            let mut buf = [0u8; 128];
            let mut e = Encoder::new(&mut buf, 3);
            e.set_state(&block).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + SET_STATE_PAYLOAD_SIZE as usize);
            let cmds: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
            assert_eq!(cmds, vec![Command::SetState(block)]);
        }
    }

    #[test]
    fn set_state_refuses_unknown_bits_and_stray_fields() {
        let mut buf = [0u8; 128];
        let mut e = Encoder::new(&mut buf, 3);
        e.set_state(&StateBlock { scissor_test: Some(true), ..StateBlock::default() }).unwrap();
        let n = e.finish().unwrap();
        let at = STREAM_HEADER_SIZE + RECORD_HEADER_SIZE;
        let refused = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut bad = buf[..n].to_vec();
            edit(&mut bad);
            decode(&bad).unwrap().records.collect::<Vec<_>>()
        };
        let err = vec![Err(StreamError::BadField { op: Op::SetState as u16 })];
        // An unknown presence bit.
        assert_eq!(refused(&|b| b[at + 3] = 0x80), err);
        // An unknown flag bit.
        assert_eq!(refused(&|b| b[at + 23] = 0x80), err);
        // A flag of a field that is not present (dither is bit 1).
        assert_eq!(refused(&|b| b[at + 20] |= 0x2), err);
        // A value of a field that is not present (the scissor box).
        assert_eq!(refused(&|b| b[at + 4] = 1), err);
        assert_eq!(refused(&|b| b[at + 36] = 1), err);
    }

    #[test]
    fn rejects_version_2_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v2 = buf[..n].to_vec();
        v2[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(decode(&v2).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn required_limits_cover_every_fixed_value() {
        // Each fixed implementation value the driver reports is checked
        // against the renderer once; the table names each exactly once.
        let mut seen: Vec<(u32, u32)> = REQUIRED_LIMITS.iter().map(|l| (l.pname, l.index)).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), REQUIRED_LIMITS.len());
        assert_eq!(REQUIRED_LIMITS.len(), 17);
        assert!(REQUIRED_LIMITS.iter().all(|l| l.met_by(f64::from(l.value))));
        let max_texture = REQUIRED_LIMITS.iter().find(|l| l.pname == limits::GL_MAX_TEXTURE_SIZE).unwrap();
        assert!(!max_texture.met_by(4095.0) && max_texture.met_by(16384.0));
        let point_low = REQUIRED_LIMITS.iter().find(|l| (l.pname, l.index) == (limits::GL_ALIASED_POINT_SIZE_RANGE, 0)).unwrap();
        assert!(point_low.met_by(0.5) && !point_low.met_by(1.5));
        // A renderer that answers nothing usable meets no limit.
        assert!(!max_texture.met_by(f64::NAN) && !point_low.met_by(f64::NAN));
    }

    #[test]
    fn encoder_reports_overflow() {
        let mut buf = [0u8; 16];
        let mut e = Encoder::new(&mut buf, 7);
        assert_eq!(e.viewport(0, 0, 1, 1), Err(StreamError::Overflow));
        assert_eq!(e.finish(), Err(StreamError::Overflow));
    }
}
