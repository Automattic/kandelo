//! kgpu kernel contracts: the guest-facing `kandelo.kgpu.v1` extension ops
//! and the kernel-to-host submission and completion records.
//!
//! Ownership: this module is the single definition of (a) the ops and
//! argument structs a guest GL driver passes to the
//! `__kandelo_kgpu_v1(arg, size, op)` import and (b) the byte records the
//! kernel exchanges with the GPU host adapter. The guest interface is a
//! program extension, not ioctls, because the base program surface (and so
//! its digest) is frozen; see `docs/program-extensions.md`. Both sides read
//! the same definitions (the C header is generated from them by
//! `cargo xtask dump-abi`), so the guest, kernel and host cannot drift.
//!
//! Why records carry `Extent`s instead of addresses: the GPU worker can only
//! see the memory group's shared backing, never a process's address space.
//! The kernel resolves guest virtual ranges to byte ranges of that backing
//! and the host reads exactly those ranges; a guest address is never a
//! backing offset.
//!
//! Wire layout, protocol version 2 (little-endian):
//!
//! ```text
//! submission  header { kind u32, context u32, seqno u64,
//!                      stream_extent_count u32, buffer_count u32,
//!                      payload_len u32, pad u32 }                      32
//!             stream_extent_count * Extent                           16 each
//!             per buffer { access u32, extent_count u32, bo u32,
//!                          pad u32 } + Extents                         16 + 16 each
//!             payload_len bytes, zero-padded to a multiple of 4
//! completion  { kind u32, context u32, seqno u64, status i32,
//!               aux u32, time_us u64 }                                 32
//! ```
//!
//! Which parts a record carries depends on its kind: a `Submit` has a
//! stream and buffers; `BoCreate` and `BoDestroy` a payload
//! (`BoCreatePayload`, `BoDestroyPayload`); `Display` buffers and a
//! payload; `ContextCreate` and `ContextDestroy` nothing beyond the
//! header. BO records belong to no context: their `context` and `seqno`
//! are 0. A buffer entry is guest memory (`bo` 0, READ/WRITE
//! extents), a CPU-tier BO (READ/WRITE extents and its `bo`), or a kgpu BO
//! (`KGPU_ACCESS_BO`, no extents, its `bo`).
//!
//! Protocol 2 defines every record of Rust GPU slice 5 at once
//! (docs/plans/2026-11-29-rust-gpu-slice5-plan.md, ruling G7); a host or
//! executor that does not yet implement a kind refuses it as malformed.
//!
//! Decoding treats input as hostile: every count is bounded, all arithmetic
//! is checked, and malformed input yields a `RecordError`, never a panic.

pub const KGPU_PROTOCOL_VERSION: u32 = 2;

pub const KGPU_ACCESS_READ: u32 = 1;
pub const KGPU_ACCESS_WRITE: u32 = 2;
/// Marks a kgpu BO entry: device storage named by `bo`, with no extents.
pub const KGPU_ACCESS_BO: u32 = 4;
pub const KGPU_MAX_BUFFERS: u32 = 64;
pub const KGPU_MAX_STREAM: u32 = 1 << 20;
/// Upper bound on extents in one range. A maximal stream over 4 KiB pages
/// needs 256; the headroom lets the kernel report fragmentation as an error
/// of its own instead of the decoder rejecting a legitimate record.
pub const KGPU_MAX_EXTENTS: u32 = 4096;
/// Upper bound on a record's inline payload. The largest planned payload
/// is a display gamma update (768 16-bit entries and a small header).
pub const KGPU_MAX_PAYLOAD: u32 = 4096;

pub const KGPU_OP_CONTEXT_CREATE: i32 = 1;
pub const KGPU_OP_CONTEXT_DESTROY: i32 = 2;
pub const KGPU_OP_SUBMIT: i32 = 3;
pub const KGPU_OP_WAIT: i32 = 4;

/// The exact argument size an op requires; the import returns `-EINVAL`
/// (-22) for any other `size`, so a short or long buffer never reaches a
/// handler. `None` for an unknown op.
pub fn op_arg_size(op: i32) -> Option<usize> {
    use core::mem::size_of;
    match op {
        KGPU_OP_CONTEXT_CREATE => Some(size_of::<KgpuContextCreate>()),
        KGPU_OP_CONTEXT_DESTROY => Some(size_of::<KgpuContextDestroy>()),
        KGPU_OP_SUBMIT => Some(size_of::<KgpuSubmit>()),
        KGPU_OP_WAIT => Some(size_of::<KgpuWait>()),
        _ => None,
    }
}

/// `kandelo.kgpu.v2` (`__kandelo_kgpu_v2(arg, size, op)`): the version the
/// Rust GL driver uses from Rust GPU slice 5 (ruling G7). Ops 1-4 are v1's,
/// with v1's structs, except that a submit's `buffers_addr` names
/// `KgpuBufferV2` entries. v2 is frozen when the slice's batch merges: a
/// later change is a v3, never a new meaning under this name.
pub const KGPU2_OP_CONTEXT_CREATE: i32 = 1;
pub const KGPU2_OP_CONTEXT_DESTROY: i32 = 2;
pub const KGPU2_OP_SUBMIT: i32 = 3;
pub const KGPU2_OP_WAIT: i32 = 4;
/// A context's loss status: the executor's errno and a reset class.
pub const KGPU2_OP_CONTEXT_STATUS: i32 = 5;
/// A `sync_file` for a submission (slice 5 Task 5; `-EOPNOTSUPP` until then).
pub const KGPU2_OP_FENCE_EXPORT: i32 = 6;

/// `KgpuContextStatus::reset`: why a context is lost (ruling G6), the
/// classes of `GL_EXT_robustness`. No reset.
pub const KGPU_RESET_NONE: u32 = 0;
/// The context's own work faulted it.
pub const KGPU_RESET_GUILTY: u32 = 1;
/// Defined for the robustness classes but never produced: one context's
/// fault changes no other context (isolation, ruling G4).
pub const KGPU_RESET_INNOCENT: u32 = 2;
/// A device reset or a lost renderer, attributable to no context.
pub const KGPU_RESET_UNKNOWN: u32 = 3;

/// The exact argument size a v2 op requires; as `op_arg_size`.
pub fn op_arg_size_v2(op: i32) -> Option<usize> {
    use core::mem::size_of;
    match op {
        KGPU2_OP_CONTEXT_CREATE => Some(size_of::<KgpuContextCreate>()),
        KGPU2_OP_CONTEXT_DESTROY => Some(size_of::<KgpuContextDestroy>()),
        KGPU2_OP_SUBMIT => Some(size_of::<KgpuSubmit>()),
        KGPU2_OP_WAIT => Some(size_of::<KgpuWait>()),
        KGPU2_OP_CONTEXT_STATUS => Some(size_of::<KgpuContextStatus>()),
        KGPU2_OP_FENCE_EXPORT => Some(size_of::<KgpuFenceExport>()),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuContextCreate {
    pub flags: u32,
    /// Out.
    pub context: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuContextDestroy {
    pub context: u32,
    pub pad: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuSubmit {
    pub context: u32,
    pub flags: u32,
    pub stream_addr: u64,
    pub stream_len: u32,
    pub buffer_count: u32,
    pub buffers_addr: u64,
    /// Out.
    pub seqno: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuBuffer {
    pub addr: u64,
    pub len: u32,
    pub access: u32,
}

/// One v2 submission buffer-table entry. A memory entry is guest memory:
/// `fd` -1 and `handle` 0. A BO entry has `access & KGPU_ACCESS_BO`, with
/// READ and/or WRITE, `addr` 0 and `len` 0, and names the BO by a DRM fd
/// with `handle` its GEM handle, or by a PRIME fd with `handle` 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuBufferV2 {
    pub addr: u64,
    pub len: u32,
    pub access: u32,
    pub fd: i32,
    pub handle: u32,
}

impl KgpuBufferV2 {
    /// A guest memory range.
    pub const fn memory(addr: u64, len: u32, access: u32) -> Self {
        Self { addr, len, access, fd: -1, handle: 0 }
    }
}

/// The payload of a `BoCreate` record: a kgpu BO the executor must give
/// device storage (slice 5 ruling G9). `bo` is the kernel `BoId`, never 0;
/// `fourcc` is one of the four formats `kgpu_bo_rgb_only` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct BoCreatePayload {
    pub bo: u32,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
}

/// The payload of a `BoDestroy` record: the kernel's last reference to
/// kgpu BO `bo` is gone, and no queued record names it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct BoDestroyPayload {
    pub bo: u32,
    pub pad: u32,
}

pub const BO_CREATE_PAYLOAD_SIZE: usize = 16;
pub const BO_DESTROY_PAYLOAD_SIZE: usize = 8;

const _: () = {
    assert!(core::mem::size_of::<BoCreatePayload>() == BO_CREATE_PAYLOAD_SIZE);
    assert!(core::mem::size_of::<BoDestroyPayload>() == BO_DESTROY_PAYLOAD_SIZE);
};

impl BoCreatePayload {
    pub fn encode(&self) -> [u8; BO_CREATE_PAYLOAD_SIZE] {
        let mut out = [0u8; BO_CREATE_PAYLOAD_SIZE];
        for (i, v) in [self.bo, self.width, self.height, self.fourcc].into_iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// The payload, if `bytes` is exactly one with a nonzero BO, a nonzero
    /// size and a kgpu BO format.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != BO_CREATE_PAYLOAD_SIZE {
            return None;
        }
        let w = |i: usize| u32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]]);
        let p = Self { bo: w(0), width: w(1), height: w(2), fourcc: w(3) };
        (p.bo != 0 && p.width != 0 && p.height != 0 && kgpu_bo_rgb_only(p.fourcc).is_some()).then_some(p)
    }
}

impl BoDestroyPayload {
    pub fn encode(&self) -> [u8; BO_DESTROY_PAYLOAD_SIZE] {
        let mut out = [0u8; BO_DESTROY_PAYLOAD_SIZE];
        out[..4].copy_from_slice(&self.bo.to_le_bytes());
        out
    }

    /// The payload, if `bytes` is exactly one with a nonzero BO and zero
    /// padding.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != BO_DESTROY_PAYLOAD_SIZE || bytes[4..] != [0; 4] {
            return None;
        }
        let bo = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        (bo != 0).then_some(Self { bo, pad: 0 })
    }
}

/// The device storage every live kgpu bo may take together, machine-wide,
/// at 4 bytes a pixel: 256 MiB. A request past it is `ENOMEM`, as a
/// Linux driver answers when VRAM and GTT are exhausted.
///
/// WHY this value: it is four bos of the largest size the executor
/// accepts (`runtime_core::dri::bo::KGPU_BO_MAX_DIM` squared, 64 MiB each), which covers a 4K
/// display's three scanout buffers (about 32 MiB each) with room for a
/// compositor's client windows, while staying well inside the WebGL
/// texture memory a browser grants one context. Device storage is WebGL
/// texture memory, not executor or Wasm memory (architecture.md, kgpu
/// "Memory"), so the executor's own memory ceilings do not bound it: the
/// kernel must, so that one process cannot make the renderer refuse an
/// allocation, which would fault the device for every process.
pub const KGPU_BO_BUDGET_BYTES: u64 = 256 << 20;

/// What a kgpu bo counts against `KGPU_BO_BUDGET_BYTES`: 4 bytes a pixel,
/// rounded up to a 4 KiB page as a Linux BO is. The rounding also bounds
/// how many bos can live (65,536), and so the executor's device table
/// (`PERSISTENT_CEILING` accounts each entry; Task 6 review M3). The
/// executor counts a window's depth and stencil storage at the same rate
/// against the same budget (Task 7 review M5).
pub const fn kgpu_accounted_bytes(width: u32, height: u32) -> u64 {
    let bytes = width as u64 * height as u64 * 4;
    (bytes + 4095) & !4095
}

/// A `DisplayOp` buffer index that names no buffer: a cursor plane that is
/// hidden, or a CPU scanout whose BO has no memory-group storage the GPU
/// worker could read (it scans out black).
pub const DISPLAY_BUFFER_NONE: u32 = u32::MAX;

/// The gamma LUT a `DisplayOp::Gamma` carries: `GAMMA_SIZE` red entries,
/// then as many green and blue (the KMS color stage, `kms::GAMMA_SIZE`).
pub const DISPLAY_GAMMA_ENTRIES: usize = 256;

/// The largest `DisplayOp` payload: a gamma update.
pub const DISPLAY_OP_MAX_SIZE: usize = 12 + DISPLAY_GAMMA_ENTRIES * 3 * 2;

const DISPLAY_SCANOUT: u32 = 1;
const DISPLAY_DARK: u32 = 2;
const DISPLAY_GAMMA: u32 = 3;
const DISPLAY_CURSOR: u32 = 4;
const DISPLAY_CLOCK: u32 = 5;
const SCANOUT_KGPU: u32 = 1;
const SCANOUT_CPU: u32 = 2;

/// What a CRTC's primary plane scans out (slice 5 Task 8a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanoutSource {
    /// A kgpu BO: `buffer` indexes the record's buffer table, a BO entry.
    Kgpu { buffer: u32 },
    /// A CPU BO, read by the presenter from the record's buffer `buffer`
    /// (its READ extents), laid out as ADDFB2 gave it.
    Cpu { buffer: u32, fourcc: u32, pitch: u32, offset: u32 },
}

/// One KMS display effect, the payload of a `SubmissionKind::Display`
/// record (slice 5 Task 8a). The kernel's commit engine queues these on a
/// kgpu display machine (ruling G1) where it otherwise calls the
/// `host_kms_*` imports; the executor applies them to its device CRTC
/// state at its next vblank. The record's header names no context, and
/// its `seqno` is the kernel's display sequence, from 1.
///
/// Wire layout (little-endian u32 words; `i32` fields as two's
/// complement):
///
/// ```text
/// Scanout  { op 1, crtc, kind (1 kgpu, 2 cpu), buffer, fourcc, pitch,
///            offset, src_x, src_y, src_w, src_h, mode_w, mode_h }     52
/// Dark     { op 2, crtc }                                              8
/// Gamma    { op 3, crtc, entries (0 | 256), lut [u16; 768] }        1548
/// Cursor   { op 4, crtc, buffer, width, height, x, y, hot_x, hot_y }  36
/// Clock    { op 5, crtc, on (0 | 1) }                                  12
/// ```
///
/// A kgpu scanout's `fourcc`, `pitch` and `offset` are 0: device storage
/// has no byte layout. A gamma update with no LUT (`entries` 0) carries a
/// zero LUT, so every payload of a kind has one size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayOp {
    Scanout {
        crtc: u32,
        source: ScanoutSource,
        /// The viewport of the framebuffer the CRTC shows: x, y, w, h.
        src: [u32; 4],
        /// The CRTC's mode: hdisplay, vdisplay.
        mode: [u32; 2],
    },
    /// The CRTC is off: nothing is scanned out.
    Dark { crtc: u32 },
    /// The color stage's LUT, or none (colors pass through).
    Gamma { crtc: u32, lut: Option<[u16; DISPLAY_GAMMA_ENTRIES * 3]> },
    /// The cursor plane: its image (`buffer`, or `DISPLAY_BUFFER_NONE`
    /// when hidden), size, position and hotspot.
    Cursor { crtc: u32, buffer: u32, width: u32, height: u32, x: i32, y: i32, hot_x: i32, hot_y: i32 },
    /// Whether the kernel needs the GPU worker's vblanks (Task 8a review
    /// M4): while the CRTC is lit (Linux's vblank counter runs only then)
    /// or a commit is pending. The worker's clock runs while this is on
    /// or a record is still to be applied.
    Clock { crtc: u32, on: bool },
}

impl DisplayOp {
    pub fn crtc(&self) -> u32 {
        match *self {
            Self::Scanout { crtc, .. }
            | Self::Dark { crtc }
            | Self::Gamma { crtc, .. }
            | Self::Cursor { crtc, .. }
            | Self::Clock { crtc, .. } => crtc,
        }
    }

    /// Encode into `out` (at least `DISPLAY_OP_MAX_SIZE` bytes); returns
    /// the bytes written.
    pub fn encode(&self, out: &mut [u8; DISPLAY_OP_MAX_SIZE]) -> usize {
        let mut words = [0u32; 13];
        let n = match *self {
            Self::Scanout { crtc, source, src, mode } => {
                let (kind, buffer, fourcc, pitch, offset) = match source {
                    ScanoutSource::Kgpu { buffer } => (SCANOUT_KGPU, buffer, 0, 0, 0),
                    ScanoutSource::Cpu { buffer, fourcc, pitch, offset } => (SCANOUT_CPU, buffer, fourcc, pitch, offset),
                };
                words = [DISPLAY_SCANOUT, crtc, kind, buffer, fourcc, pitch, offset, src[0], src[1], src[2], src[3], mode[0], mode[1]];
                13
            }
            Self::Dark { crtc } => {
                words[..2].copy_from_slice(&[DISPLAY_DARK, crtc]);
                2
            }
            Self::Gamma { crtc, lut } => {
                words[..3].copy_from_slice(&[DISPLAY_GAMMA, crtc, if lut.is_some() { DISPLAY_GAMMA_ENTRIES as u32 } else { 0 }]);
                for (at, v) in lut.unwrap_or([0; DISPLAY_GAMMA_ENTRIES * 3]).iter().enumerate() {
                    out[12 + at * 2..14 + at * 2].copy_from_slice(&v.to_le_bytes());
                }
                3
            }
            Self::Cursor { crtc, buffer, width, height, x, y, hot_x, hot_y } => {
                words[..9].copy_from_slice(&[DISPLAY_CURSOR, crtc, buffer, width, height, x as u32, y as u32, hot_x as u32, hot_y as u32]);
                9
            }
            Self::Clock { crtc, on } => {
                words[..3].copy_from_slice(&[DISPLAY_CLOCK, crtc, u32::from(on)]);
                3
            }
        };
        for (i, w) in words[..n].iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        if matches!(self, Self::Gamma { .. }) { DISPLAY_OP_MAX_SIZE } else { n * 4 }
    }

    /// The op, if `bytes` is exactly one the kernel could have sent: a
    /// known op at its size, a nonzero CRTC, a known scanout kind, and a
    /// gamma size of 0 (with a zero LUT) or 256.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let w = |i: usize| -> Option<u32> {
            Some(u32::from_le_bytes(bytes.get(i * 4..i * 4 + 4)?.try_into().ok()?))
        };
        let (op, crtc) = (w(0)?, w(1)?);
        if crtc == 0 {
            return None;
        }
        let size = match op {
            DISPLAY_SCANOUT => 52,
            DISPLAY_DARK => 8,
            DISPLAY_GAMMA => DISPLAY_OP_MAX_SIZE,
            DISPLAY_CURSOR => 36,
            DISPLAY_CLOCK => 12,
            _ => return None,
        };
        if bytes.len() != size {
            return None;
        }
        Some(match op {
            DISPLAY_SCANOUT => {
                let buffer = w(3)?;
                let source = match w(2)? {
                    SCANOUT_KGPU if w(4)? == 0 && w(5)? == 0 && w(6)? == 0 => ScanoutSource::Kgpu { buffer },
                    SCANOUT_CPU => ScanoutSource::Cpu { buffer, fourcc: w(4)?, pitch: w(5)?, offset: w(6)? },
                    _ => return None,
                };
                Self::Scanout { crtc, source, src: [w(7)?, w(8)?, w(9)?, w(10)?], mode: [w(11)?, w(12)?] }
            }
            DISPLAY_DARK => Self::Dark { crtc },
            DISPLAY_GAMMA => {
                let mut lut = [0u16; DISPLAY_GAMMA_ENTRIES * 3];
                for (at, v) in lut.iter_mut().enumerate() {
                    *v = u16::from_le_bytes([bytes[12 + at * 2], bytes[13 + at * 2]]);
                }
                match w(2)? {
                    0 if lut.iter().all(|&v| v == 0) => Self::Gamma { crtc, lut: None },
                    n if n as usize == DISPLAY_GAMMA_ENTRIES => Self::Gamma { crtc, lut: Some(lut) },
                    _ => return None,
                }
            }
            DISPLAY_CLOCK => match w(2)? {
                0 => Self::Clock { crtc, on: false },
                1 => Self::Clock { crtc, on: true },
                _ => return None,
            },
            _ => Self::Cursor {
                crtc,
                buffer: w(2)?,
                width: w(3)?,
                height: w(4)?,
                x: w(5)? as i32,
                y: w(6)? as i32,
                hot_x: w(7)? as i32,
                hot_y: w(8)? as i32,
            },
        })
    }
}

/// The device storage a kgpu BO of DRM `fourcc` has (slice 5 ruling G9):
/// `Some(false)` for `ARGB8888` and `ABGR8888` (WebGL `RGBA8`),
/// `Some(true)` for `XRGB8888` and `XBGR8888` (`RGB8`, so sampling reads
/// alpha 1), `None` for every other format, which has no kgpu BO.
pub const fn kgpu_bo_rgb_only(fourcc: u32) -> Option<bool> {
    // DRM fourccs: 'AR24', 'AB24', 'XR24', 'XB24'.
    match fourcc {
        0x3432_5241 | 0x3432_4241 => Some(false),
        0x3432_5258 | 0x3432_4258 => Some(true),
        _ => None,
    }
}

/// `KGPU2_OP_CONTEXT_STATUS`. `status` is 0 for a live context, else the
/// negative errno the context was lost with; `reset` its `KGPU_RESET_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuContextStatus {
    pub context: u32,
    pub flags: u32,
    /// Out.
    pub status: i32,
    /// Out.
    pub reset: u32,
}

/// `KGPU2_OP_FENCE_EXPORT`: a `sync_file` fd that signals when `seqno` of
/// `context` retires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuFenceExport {
    pub context: u32,
    pub flags: u32,
    pub seqno: u64,
    /// Out.
    pub fd: i32,
    pub pad: u32,
}

/// A negative `timeout_ns` waits forever; zero polls and returns `ETIME`
/// while the sequence number is still pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct KgpuWait {
    pub context: u32,
    pub flags: u32,
    pub seqno: u64,
    pub timeout_ns: i64,
}

/// A byte range of the memory group's shared backing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Extent {
    pub offset: u64,
    pub len: u32,
    pub pad: u32,
}

pub const SUBMISSION_HEADER_SIZE: usize = 32;
pub const BUFFER_HEADER_SIZE: usize = 16;
pub const EXTENT_SIZE: usize = 16;
pub const COMPLETION_SIZE: usize = 32;

/// The submission record header's wire layout. The codec reads every field
/// at its `offset_of!` here, and `cargo xtask dump-abi` generates the host's
/// field offsets from the same struct, so a host that parses records (the
/// GPU worker) cannot drift from the kernel that writes them.
#[repr(C)]
pub struct SubmissionHeaderWire {
    pub kind: u32,
    pub context: u32,
    pub seqno: u64,
    pub stream_extent_count: u32,
    pub buffer_count: u32,
    /// Inline payload bytes after the buffers (padding excluded).
    pub payload_len: u32,
    pub pad: u32,
}

/// One buffer-table entry's header on the wire; its extents follow.
#[repr(C)]
pub struct BufferHeaderWire {
    pub access: u32,
    pub extent_count: u32,
    /// The kernel `BoId` of a BO entry; 0 for guest memory.
    pub bo: u32,
    pub pad: u32,
}

/// A completion record's wire layout (see `SubmissionHeaderWire`).
#[repr(C)]
pub struct CompletionWire {
    pub kind: u32,
    pub context: u32,
    pub seqno: u64,
    pub status: i32,
    /// Host transport: every completion the GPU worker pushes carries how
    /// many readbacks it had posted on its session port before it (mod
    /// 2^32), and the kernel worker holds the completion until it has
    /// written that many (ruling G5). The kernel ignores it.
    pub aux: u32,
    /// Kind-specific: a `Vblank` carries its time, in microseconds.
    pub time_us: u64,
}

const _: () = {
    assert!(core::mem::size_of::<SubmissionHeaderWire>() == SUBMISSION_HEADER_SIZE);
    assert!(core::mem::size_of::<BufferHeaderWire>() == BUFFER_HEADER_SIZE);
    assert!(core::mem::size_of::<Extent>() == EXTENT_SIZE);
    assert!(core::mem::size_of::<CompletionWire>() == COMPLETION_SIZE);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum SubmissionKind {
    Submit = 1,
    ContextCreate = 2,
    ContextDestroy = 3,
    BoCreate = 4,
    BoDestroy = 5,
    Display = 6,
}

impl SubmissionKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Submit),
            2 => Some(Self::ContextCreate),
            3 => Some(Self::ContextDestroy),
            4 => Some(Self::BoCreate),
            5 => Some(Self::BoDestroy),
            6 => Some(Self::Display),
            _ => None,
        }
    }

    fn carries_stream(self) -> bool {
        self == Self::Submit
    }

    fn carries_buffers(self) -> bool {
        matches!(self, Self::Submit | Self::Display)
    }

    fn carries_payload(self) -> bool {
        matches!(self, Self::BoCreate | Self::BoDestroy | Self::Display)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum CompletionKind {
    Retired = 1,
    ContextLost = 2,
    ContextReady = 3,
    Vblank = 4,
}

impl CompletionKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Retired),
            2 => Some(Self::ContextLost),
            3 => Some(Self::ContextReady),
            4 => Some(Self::Vblank),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    Truncated,
    UnknownKind(u32),
    /// A count exceeds `KGPU_MAX_BUFFERS`, `KGPU_MAX_EXTENTS` or
    /// `KGPU_MAX_PAYLOAD`.
    TooMany,
    /// The record carries a part its kind has none of, or a nonzero pad.
    UnexpectedPayload,
    BadAccess(u32),
    /// The caller's output buffer is too small.
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubmissionHeader {
    pub kind: SubmissionKind,
    pub context: u32,
    pub seqno: u64,
}

/// One buffer-table entry on the encode side.
#[derive(Clone, Copy, Debug)]
pub struct BufferSpec<'a> {
    pub access: u32,
    /// The kernel `BoId` for a BO entry; 0 for guest memory.
    pub bo: u32,
    pub extents: &'a [Extent],
}

struct Writer<'a> {
    out: &'a mut [u8],
    pos: usize,
}

impl Writer<'_> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), RecordError> {
        let end = self
            .pos
            .checked_add(bytes.len())
            .ok_or(RecordError::Overflow)?;
        self.out
            .get_mut(self.pos..end)
            .ok_or(RecordError::Overflow)?
            .copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }
    fn u32(&mut self, v: u32) -> Result<(), RecordError> {
        self.put(&v.to_le_bytes())
    }
    fn u64(&mut self, v: u64) -> Result<(), RecordError> {
        self.put(&v.to_le_bytes())
    }
    fn extent(&mut self, e: &Extent) -> Result<(), RecordError> {
        self.u64(e.offset)?;
        self.u32(e.len)?;
        self.u32(e.pad)
    }
}

/// Encodes a submission record; returns the bytes written.
pub fn encode_submission(
    out: &mut [u8],
    header: &SubmissionHeader,
    stream: &[Extent],
    buffers: &[BufferSpec<'_>],
    payload: &[u8],
) -> Result<usize, RecordError> {
    if stream.len() > KGPU_MAX_EXTENTS as usize
        || buffers.len() > KGPU_MAX_BUFFERS as usize
        || payload.len() > KGPU_MAX_PAYLOAD as usize
    {
        return Err(RecordError::TooMany);
    }
    let kind = header.kind;
    if (!kind.carries_stream() && !stream.is_empty())
        || (!kind.carries_buffers() && !buffers.is_empty())
        || (!kind.carries_payload() && !payload.is_empty())
    {
        return Err(RecordError::UnexpectedPayload);
    }
    let mut w = Writer { out, pos: 0 };
    w.u32(kind as u32)?;
    w.u32(header.context)?;
    w.u64(header.seqno)?;
    w.u32(stream.len() as u32)?;
    w.u32(buffers.len() as u32)?;
    w.u32(payload.len() as u32)?;
    w.u32(0)?;
    for e in stream {
        w.extent(e)?;
    }
    for b in buffers {
        if b.extents.len() > KGPU_MAX_EXTENTS as usize {
            return Err(RecordError::TooMany);
        }
        if !valid_entry(b.access, b.bo, b.extents.len() as u32) {
            return Err(RecordError::BadAccess(b.access));
        }
        w.u32(b.access)?;
        w.u32(b.extents.len() as u32)?;
        w.u32(b.bo)?;
        w.u32(0)?;
        for e in b.extents {
            w.extent(e)?;
        }
    }
    w.put(payload)?;
    w.put(&[0u8; 3][..padding(payload.len())])?;
    Ok(w.pos)
}

/// The zero bytes that round a payload of `len` up to a multiple of 4.
fn padding(len: usize) -> usize {
    (4 - len % 4) % 4
}

/// A buffer entry is READ and/or WRITE guest memory or CPU-BO extents, or
/// a kgpu BO entry (`KGPU_ACCESS_BO`, optionally with READ/WRITE) that
/// names a BO and has no extents.
fn valid_entry(access: u32, bo: u32, extent_count: u32) -> bool {
    const RW: u32 = KGPU_ACCESS_READ | KGPU_ACCESS_WRITE;
    if access & KGPU_ACCESS_BO != 0 {
        access & !(RW | KGPU_ACCESS_BO) == 0 && bo != 0 && extent_count == 0
    } else {
        access != 0 && access & !RW == 0
    }
}

fn rd_u32(b: &[u8], at: usize) -> Result<u32, RecordError> {
    let end = at.checked_add(4).ok_or(RecordError::Truncated)?;
    let s = b.get(at..end).ok_or(RecordError::Truncated)?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rd_u64(b: &[u8], at: usize) -> Result<u64, RecordError> {
    let end = at.checked_add(8).ok_or(RecordError::Truncated)?;
    let s = b.get(at..end).ok_or(RecordError::Truncated)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Ok(u64::from_le_bytes(a))
}

fn rd_extent(b: &[u8], at: usize) -> Result<Extent, RecordError> {
    Ok(Extent {
        offset: rd_u64(b, at)?,
        len: rd_u32(b, at + 8)?,
        pad: rd_u32(b, at + 12)?,
    })
}

/// A validated submission record. Decoding walks the whole layout once, so
/// the accessors below can only fail on an out-of-range index.
#[derive(Clone, Copy, Debug)]
pub struct SubmissionView<'a> {
    pub header: SubmissionHeader,
    bytes: &'a [u8],
    stream_extents: u32,
    buffer_count: u32,
    payload_at: usize,
    payload_len: usize,
    /// Total bytes the record occupies; trailing input is ignored.
    pub encoded_len: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct BufferView<'a> {
    pub access: u32,
    pub bo: u32,
    bytes: &'a [u8],
    extents_at: usize,
    extent_count: u32,
}

impl SubmissionView<'_> {
    pub fn stream_extent_count(&self) -> u32 {
        self.stream_extents
    }
    pub fn buffer_count(&self) -> u32 {
        self.buffer_count
    }
    /// The inline payload, without its padding.
    pub fn payload(&self) -> &[u8] {
        &self.bytes[self.payload_at..self.payload_at + self.payload_len]
    }
    pub fn stream_extent(&self, i: u32) -> Option<Extent> {
        if i >= self.stream_extents {
            return None;
        }
        rd_extent(
            self.bytes,
            SUBMISSION_HEADER_SIZE + i as usize * EXTENT_SIZE,
        )
        .ok()
    }
    /// Buffers are variable-length, so lookup walks from the start; counts
    /// are bounded by `KGPU_MAX_BUFFERS`.
    pub fn buffer(&self, index: u32) -> Option<BufferView<'_>> {
        use core::mem::offset_of;
        if index >= self.buffer_count {
            return None;
        }
        let mut at = SUBMISSION_HEADER_SIZE + self.stream_extents as usize * EXTENT_SIZE;
        let mut i = 0;
        loop {
            let access = rd_u32(self.bytes, at + offset_of!(BufferHeaderWire, access)).ok()?;
            let n = rd_u32(self.bytes, at + offset_of!(BufferHeaderWire, extent_count)).ok()?;
            let extents_at = at + BUFFER_HEADER_SIZE;
            if i == index {
                return Some(BufferView {
                    access,
                    bo: rd_u32(self.bytes, at + offset_of!(BufferHeaderWire, bo)).ok()?,
                    bytes: self.bytes,
                    extents_at,
                    extent_count: n,
                });
            }
            at = extents_at + n as usize * EXTENT_SIZE;
            i += 1;
        }
    }
}

impl BufferView<'_> {
    pub fn extent_count(&self) -> u32 {
        self.extent_count
    }
    pub fn extent(&self, i: u32) -> Option<Extent> {
        if i >= self.extent_count {
            return None;
        }
        rd_extent(self.bytes, self.extents_at + i as usize * EXTENT_SIZE).ok()
    }
}

pub fn decode_submission(bytes: &[u8]) -> Result<SubmissionView<'_>, RecordError> {
    use core::mem::offset_of;
    type H = SubmissionHeaderWire;
    type B = BufferHeaderWire;
    let kind_raw = rd_u32(bytes, offset_of!(H, kind))?;
    let kind = SubmissionKind::from_u32(kind_raw).ok_or(RecordError::UnknownKind(kind_raw))?;
    let context = rd_u32(bytes, offset_of!(H, context))?;
    let seqno = rd_u64(bytes, offset_of!(H, seqno))?;
    let stream_extents = rd_u32(bytes, offset_of!(H, stream_extent_count))?;
    let buffer_count = rd_u32(bytes, offset_of!(H, buffer_count))?;
    let payload_len = rd_u32(bytes, offset_of!(H, payload_len))?;
    let pad = rd_u32(bytes, offset_of!(H, pad))?;
    if stream_extents > KGPU_MAX_EXTENTS
        || buffer_count > KGPU_MAX_BUFFERS
        || payload_len > KGPU_MAX_PAYLOAD
    {
        return Err(RecordError::TooMany);
    }
    if pad != 0
        || (!kind.carries_stream() && stream_extents != 0)
        || (!kind.carries_buffers() && buffer_count != 0)
        || (!kind.carries_payload() && payload_len != 0)
    {
        return Err(RecordError::UnexpectedPayload);
    }
    let mut at = SUBMISSION_HEADER_SIZE
        .checked_add(stream_extents as usize * EXTENT_SIZE)
        .ok_or(RecordError::Truncated)?;
    if at > bytes.len() {
        return Err(RecordError::Truncated);
    }
    for _ in 0..buffer_count {
        let access = rd_u32(bytes, at + offset_of!(B, access))?;
        let n = rd_u32(bytes, at + offset_of!(B, extent_count))?;
        let bo = rd_u32(bytes, at + offset_of!(B, bo))?;
        if n > KGPU_MAX_EXTENTS {
            return Err(RecordError::TooMany);
        }
        if rd_u32(bytes, at + offset_of!(B, pad))? != 0 {
            return Err(RecordError::UnexpectedPayload);
        }
        if !valid_entry(access, bo, n) {
            return Err(RecordError::BadAccess(access));
        }
        at = at
            .checked_add(BUFFER_HEADER_SIZE + n as usize * EXTENT_SIZE)
            .ok_or(RecordError::Truncated)?;
        if at > bytes.len() {
            return Err(RecordError::Truncated);
        }
    }
    let payload_at = at;
    at += payload_len as usize + padding(payload_len as usize);
    if at > bytes.len() {
        return Err(RecordError::Truncated);
    }
    // The payload's padding is zero, as every pad field is.
    if bytes[payload_at + payload_len as usize..at].iter().any(|&b| b != 0) {
        return Err(RecordError::UnexpectedPayload);
    }
    Ok(SubmissionView {
        header: SubmissionHeader {
            kind,
            context,
            seqno,
        },
        bytes,
        stream_extents,
        buffer_count,
        payload_at,
        payload_len: payload_len as usize,
        encoded_len: at,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub kind: CompletionKind,
    pub context: u32,
    pub seqno: u64,
    /// 0 or a negative errno.
    pub status: i32,
    /// `CompletionWire::aux`.
    pub aux: u32,
    /// `CompletionWire::time_us`.
    pub time_us: u64,
}

pub fn encode_completion(out: &mut [u8], c: &Completion) -> Result<usize, RecordError> {
    let mut w = Writer { out, pos: 0 };
    w.u32(c.kind as u32)?;
    w.u32(c.context)?;
    w.u64(c.seqno)?;
    w.put(&c.status.to_le_bytes())?;
    w.u32(c.aux)?;
    w.u64(c.time_us)?;
    Ok(w.pos)
}

pub fn decode_completion(bytes: &[u8]) -> Result<Completion, RecordError> {
    use core::mem::offset_of;
    type C = CompletionWire;
    let kind_raw = rd_u32(bytes, offset_of!(C, kind))?;
    let kind = CompletionKind::from_u32(kind_raw).ok_or(RecordError::UnknownKind(kind_raw))?;
    let status = rd_u32(bytes, offset_of!(C, status))? as i32;
    let time_us = rd_u64(bytes, offset_of!(C, time_us))?;
    Ok(Completion {
        kind,
        context: rd_u32(bytes, offset_of!(C, context))?,
        seqno: rd_u64(bytes, offset_of!(C, seqno))?,
        status,
        aux: rd_u32(bytes, offset_of!(C, aux))?,
        time_us,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    /// The encoders write sequentially; the wire structs hosts are generated
    /// from must name the bytes they actually write.
    #[test]
    fn encoders_write_fields_at_the_wire_struct_offsets() {
        let extent = Extent {
            offset: 0x1122_3344_5566_7788,
            len: 0x99aa_bbcc,
            pad: 0,
        };
        let mut out = [0u8; 128];
        let n = encode_submission(
            &mut out,
            &SubmissionHeader {
                kind: SubmissionKind::Submit,
                context: 0x0102_0304,
                seqno: 0x0a0b_0c0d_0e0f_1011,
            },
            &[extent],
            &[BufferSpec {
                access: KGPU_ACCESS_WRITE,
                bo: 0x5151_5151,
                extents: &[extent, extent],
            }],
            &[],
        )
        .unwrap();
        assert_eq!(
            n,
            SUBMISSION_HEADER_SIZE + EXTENT_SIZE + BUFFER_HEADER_SIZE + 2 * EXTENT_SIZE
        );
        let u32_at = |at: usize| u32::from_le_bytes(out[at..at + 4].try_into().unwrap());
        let u64_at = |at: usize| u64::from_le_bytes(out[at..at + 8].try_into().unwrap());
        type H = SubmissionHeaderWire;
        assert_eq!(u32_at(offset_of!(H, kind)), SubmissionKind::Submit as u32);
        assert_eq!(u32_at(offset_of!(H, context)), 0x0102_0304);
        assert_eq!(u64_at(offset_of!(H, seqno)), 0x0a0b_0c0d_0e0f_1011);
        assert_eq!(u32_at(offset_of!(H, stream_extent_count)), 1);
        assert_eq!(u32_at(offset_of!(H, buffer_count)), 1);
        assert_eq!(u32_at(offset_of!(H, payload_len)), 0);
        assert_eq!(u32_at(offset_of!(H, pad)), 0);
        let at = SUBMISSION_HEADER_SIZE;
        assert_eq!(u64_at(at + offset_of!(Extent, offset)), extent.offset);
        assert_eq!(u32_at(at + offset_of!(Extent, len)), extent.len);
        let buffer = at + EXTENT_SIZE;
        assert_eq!(
            u32_at(buffer + offset_of!(BufferHeaderWire, access)),
            KGPU_ACCESS_WRITE
        );
        assert_eq!(
            u32_at(buffer + offset_of!(BufferHeaderWire, extent_count)),
            2
        );
        assert_eq!(
            u32_at(buffer + offset_of!(BufferHeaderWire, bo)),
            0x5151_5151
        );
        assert_eq!(u32_at(buffer + offset_of!(BufferHeaderWire, pad)), 0);

        let mut done = [0xffu8; COMPLETION_SIZE];
        encode_completion(
            &mut done,
            &Completion {
                kind: CompletionKind::ContextLost,
                context: 7,
                seqno: 9,
                status: -5,
                aux: 0xa1b2_c3d4,
                time_us: 0x0102_0304_0506_0708,
            },
        )
        .unwrap();
        type C = CompletionWire;
        let c32 = |at: usize| u32::from_le_bytes(done[at..at + 4].try_into().unwrap());
        assert_eq!(c32(offset_of!(C, kind)), CompletionKind::ContextLost as u32);
        assert_eq!(c32(offset_of!(C, context)), 7);
        assert_eq!(u64::from_le_bytes(done[8..16].try_into().unwrap()), 9);
        assert_eq!(offset_of!(C, seqno), 8);
        assert_eq!(c32(offset_of!(C, status)) as i32, -5);
        assert_eq!(c32(offset_of!(C, aux)), 0xa1b2_c3d4);
        let at = offset_of!(C, time_us);
        assert_eq!(
            u64::from_le_bytes(done[at..at + 8].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
    }

    #[test]
    fn struct_sizes_match_contract() {
        assert_eq!(size_of::<KgpuContextCreate>(), 8);
        assert_eq!(size_of::<KgpuContextDestroy>(), 8);
        assert_eq!(size_of::<KgpuSubmit>(), 40);
        assert_eq!(size_of::<KgpuBuffer>(), 16);
        assert_eq!(size_of::<KgpuWait>(), 24);
        assert_eq!(size_of::<Extent>(), 16);
        assert_eq!(SUBMISSION_HEADER_SIZE, 32);
        assert_eq!(BUFFER_HEADER_SIZE, 16);
        assert_eq!(COMPLETION_SIZE, 32);
    }

    #[test]
    fn v2_ops_structs_and_descriptor() {
        assert_eq!(size_of::<KgpuBufferV2>(), 24);
        assert_eq!(size_of::<KgpuContextStatus>(), 16);
        assert_eq!(size_of::<KgpuFenceExport>(), 24);
        assert_eq!(core::mem::offset_of!(KgpuBufferV2, fd), 16);
        assert_eq!(core::mem::offset_of!(KgpuBufferV2, handle), 20);
        assert_eq!(core::mem::offset_of!(KgpuContextStatus, status), 8);
        assert_eq!(core::mem::offset_of!(KgpuContextStatus, reset), 12);
        assert_eq!(core::mem::offset_of!(KgpuFenceExport, seqno), 8);
        assert_eq!(core::mem::offset_of!(KgpuFenceExport, fd), 16);
        let sizes: [Option<usize>; 8] = core::array::from_fn(|op| op_arg_size_v2(op as i32));
        assert_eq!(sizes, [None, Some(8), Some(8), Some(40), Some(24), Some(16), Some(24), None]);
        // v1 keeps its four ops.
        assert_eq!(op_arg_size(5), None);
        assert_eq!(op_arg_size(6), None);
        assert_eq!(KgpuBufferV2::memory(4, 8, KGPU_ACCESS_READ),
            KgpuBufferV2 { addr: 4, len: 8, access: KGPU_ACCESS_READ, fd: -1, handle: 0 });
        assert_eq!((KGPU_RESET_NONE, KGPU_RESET_GUILTY, KGPU_RESET_INNOCENT, KGPU_RESET_UNKNOWN), (0, 1, 2, 3));
        assert_eq!(crate::extension_requests::KGPU_V2, 603);
        let d = crate::host_abi::request_arg_descriptor(crate::extension_requests::KGPU_V2)
            .expect("descriptor for KGPU_V2");
        assert_eq!(d.args.len(), 1);
        assert_eq!(d.args[0].direction, crate::host_abi::SyscallArgDirection::InOut);
        assert!(matches!(d.args[0].size, crate::host_abi::SyscallArgSize::Arg { arg_index: 1, .. }));
    }

    #[test]
    fn op_numbers_and_descriptor() {
        assert_eq!(KGPU_OP_CONTEXT_CREATE, 1);
        assert_eq!(KGPU_OP_CONTEXT_DESTROY, 2);
        assert_eq!(KGPU_OP_SUBMIT, 3);
        assert_eq!(KGPU_OP_WAIT, 4);
        assert_eq!(crate::extension_requests::KGPU_V1, 602);
        // The kernel stages the guest argument itself: one InOut buffer
        // sized by the import's `size` argument, which the kernel then
        // requires to equal the op's struct size (at most KgpuSubmit).
        let d = crate::host_abi::request_arg_descriptor(crate::extension_requests::KGPU_V1)
            .expect("descriptor for KGPU_V1");
        assert_eq!(d.args.len(), 1);
        assert_eq!(d.args[0].arg_index, 0);
        assert_eq!(
            d.args[0].direction,
            crate::host_abi::SyscallArgDirection::InOut
        );
        assert!(matches!(
            d.args[0].size,
            crate::host_abi::SyscallArgSize::Arg { arg_index: 1, .. }
        ));
        for op in [
            KGPU_OP_CONTEXT_CREATE,
            KGPU_OP_CONTEXT_DESTROY,
            KGPU_OP_SUBMIT,
            KGPU_OP_WAIT,
        ] {
            assert!(op_arg_size(op).unwrap() <= size_of::<KgpuSubmit>());
        }
        assert_eq!(op_arg_size(0), None);
        assert_eq!(op_arg_size(5), None);
    }

    fn ext(offset: u64, len: u32) -> Extent {
        Extent {
            offset,
            len,
            pad: 0,
        }
    }

    #[test]
    fn submission_roundtrip_multi_extent() {
        let stream = [ext(0x1000, 64), ext(0x9000, 32)];
        let bufext = [ext(0x2000, 100), ext(0x5000, 200), ext(0x7000, 4)];
        let header = SubmissionHeader {
            kind: SubmissionKind::Submit,
            context: 7,
            seqno: 99,
        };
        let mut buf = [0u8; 512];
        let n = encode_submission(
            &mut buf,
            &header,
            &stream,
            &[BufferSpec {
                access: KGPU_ACCESS_WRITE,
                bo: 0,
                extents: &bufext,
            }],
            &[],
        )
        .unwrap();
        assert_eq!(n, 32 + 2 * 16 + 16 + 3 * 16);
        let v = decode_submission(&buf[..n]).unwrap();
        assert_eq!(v.header, header);
        assert_eq!(v.encoded_len, n);
        assert_eq!(v.stream_extent_count(), 2);
        assert_eq!(v.stream_extent(0), Some(stream[0]));
        assert_eq!(v.stream_extent(1), Some(stream[1]));
        assert_eq!(v.stream_extent(2), None);
        assert_eq!(v.buffer_count(), 1);
        let b = v.buffer(0).unwrap();
        assert_eq!(b.access, KGPU_ACCESS_WRITE);
        assert_eq!(b.bo, 0);
        assert_eq!(b.extent_count(), 3);
        for (i, e) in bufext.iter().enumerate() {
            assert_eq!(b.extent(i as u32), Some(*e));
        }
        assert!(v.buffer(1).is_none());
        assert_eq!(v.payload(), &[] as &[u8]);
    }

    #[test]
    fn completion_v2_round_trips() {
        for kind in [
            CompletionKind::Retired,
            CompletionKind::ContextLost,
            CompletionKind::ContextReady,
            CompletionKind::Vblank,
        ] {
            let c = Completion {
                kind,
                context: 3,
                seqno: 1 << 40,
                status: -19,
                aux: 7,
                time_us: 1 << 50,
            };
            let mut buf = [0u8; 32];
            assert_eq!(encode_completion(&mut buf, &c), Ok(32));
            assert_eq!(decode_completion(&buf), Ok(c));
            assert_eq!(
                encode_completion(&mut buf[..31], &c),
                Err(RecordError::Overflow)
            );
            assert_eq!(decode_completion(&buf[..31]), Err(RecordError::Truncated));
            buf[0] = 9;
            assert_eq!(decode_completion(&buf), Err(RecordError::UnknownKind(9)));
        }
        assert_eq!(CompletionKind::Vblank as u32, 4);
    }

    #[test]
    fn v2_kinds_and_constants() {
        assert_eq!(KGPU_PROTOCOL_VERSION, 2);
        assert_eq!(KGPU_ACCESS_BO, 4);
        for (kind, raw) in [
            (SubmissionKind::Submit, 1),
            (SubmissionKind::ContextCreate, 2),
            (SubmissionKind::ContextDestroy, 3),
            (SubmissionKind::BoCreate, 4),
            (SubmissionKind::BoDestroy, 5),
            (SubmissionKind::Display, 6),
        ] {
            assert_eq!(kind as u32, raw);
            assert_eq!(SubmissionKind::from_u32(raw), Some(kind));
        }
        assert_eq!(SubmissionKind::from_u32(7), None);
    }

    fn header(kind: SubmissionKind) -> SubmissionHeader {
        SubmissionHeader {
            kind,
            context: 2,
            seqno: 5,
        }
    }

    /// BO record payloads (slice 5 ruling G9) round-trip, and decode only
    /// what the kernel could have sent.
    #[test]
    fn bo_payloads_round_trip_and_refuse_what_the_kernel_never_sends() {
        let create = BoCreatePayload { bo: 7, width: 64, height: 32, fourcc: 0x3432_4258 };
        assert_eq!(BoCreatePayload::decode(&create.encode()), Some(create));
        for bad in [
            BoCreatePayload { bo: 0, ..create },
            BoCreatePayload { width: 0, ..create },
            BoCreatePayload { height: 0, ..create },
            BoCreatePayload { fourcc: 0x3631_4752, ..create },
        ] {
            assert_eq!(BoCreatePayload::decode(&bad.encode()), None, "{bad:?}");
        }
        assert_eq!(BoCreatePayload::decode(&create.encode()[..12]), None);
        let destroy = BoDestroyPayload { bo: 7, pad: 0 };
        assert_eq!(BoDestroyPayload::decode(&destroy.encode()), Some(destroy));
        assert_eq!(BoDestroyPayload::decode(&[7, 0, 0, 0, 1, 0, 0, 0]), None, "nonzero padding");
        assert_eq!(BoDestroyPayload::decode(&[0; 8]), None);
        assert_eq!(kgpu_bo_rgb_only(0x3432_5241), Some(false)); // ARGB8888
        assert_eq!(kgpu_bo_rgb_only(0x3432_4241), Some(false)); // ABGR8888
        assert_eq!(kgpu_bo_rgb_only(0x3432_5258), Some(true)); // XRGB8888
        assert_eq!(kgpu_bo_rgb_only(0x3432_4258), Some(true)); // XBGR8888
        assert_eq!(kgpu_bo_rgb_only(0x3631_4752), None); // RGB565
    }

    /// Display payloads (slice 5 Task 8a) round-trip, each at its exact
    /// size, and decode only what the kernel could have sent.
    #[test]
    fn display_ops_round_trip_and_refuse_what_the_kernel_never_sends() {
        let mut lut = [0u16; 768];
        for (i, v) in lut.iter_mut().enumerate() {
            *v = (i as u16).wrapping_mul(85);
        }
        let ops = [
            DisplayOp::Scanout {
                crtc: 1,
                source: ScanoutSource::Kgpu { buffer: 0 },
                src: [0, 0, 640, 480],
                mode: [640, 480],
            },
            DisplayOp::Scanout {
                crtc: 1,
                source: ScanoutSource::Cpu { buffer: 2, fourcc: 0x3432_5258, pitch: 2560, offset: 64 },
                src: [8, 4, 320, 200],
                mode: [320, 200],
            },
            DisplayOp::Scanout {
                crtc: 1,
                source: ScanoutSource::Cpu { buffer: DISPLAY_BUFFER_NONE, fourcc: 0x3432_5258, pitch: 2560, offset: 0 },
                src: [0, 0, 640, 480],
                mode: [640, 480],
            },
            DisplayOp::Dark { crtc: 1 },
            DisplayOp::Gamma { crtc: 1, lut: Some(lut) },
            DisplayOp::Gamma { crtc: 1, lut: None },
            DisplayOp::Cursor { crtc: 1, buffer: 1, width: 64, height: 64, x: -3, y: 7, hot_x: 2, hot_y: 5 },
            DisplayOp::Cursor { crtc: 1, buffer: DISPLAY_BUFFER_NONE, width: 0, height: 0, x: 10, y: 20, hot_x: 0, hot_y: 0 },
            DisplayOp::Clock { crtc: 1, on: true },
            DisplayOp::Clock { crtc: 1, on: false },
        ];
        for op in ops {
            let mut out = [0u8; DISPLAY_OP_MAX_SIZE];
            let n = op.encode(&mut out);
            assert!(n <= KGPU_MAX_PAYLOAD as usize && n % 4 == 0, "{op:?}");
            assert_eq!(DisplayOp::decode(&out[..n]), Some(op));
            // Exact sizes only: a short or long payload is refused.
            assert_eq!(DisplayOp::decode(&out[..n - 4]), None, "{op:?} short");
            let mut long = [0u8; DISPLAY_OP_MAX_SIZE + 4];
            long[..n].copy_from_slice(&out[..n]);
            assert_eq!(DisplayOp::decode(&long[..n + 4]), None, "{op:?} long");
            // It travels as a Display record's payload.
            let mut record = [0u8; 2048];
            let len = encode_submission(&mut record, &header(SubmissionKind::Display), &[], &[], &out[..n]).unwrap();
            assert_eq!(DisplayOp::decode(decode_submission(&record[..len]).unwrap().payload()), Some(op));
        }
        // An unknown op, a CRTC 0, a bad source kind, a gamma size other
        // than 0 or 256, and nonzero LUT entries with size 0 are refused.
        let mut out = [0u8; DISPLAY_OP_MAX_SIZE];
        let n = DisplayOp::Dark { crtc: 1 }.encode(&mut out);
        let mut bad = out;
        bad[0] = 9;
        assert_eq!(DisplayOp::decode(&bad[..n]), None);
        let mut bad = out;
        bad[4] = 0;
        assert_eq!(DisplayOp::decode(&bad[..n]), None);
        let n = ops[0].encode(&mut out);
        let mut bad = out;
        bad[8] = 3;
        assert_eq!(DisplayOp::decode(&bad[..n]), None, "source kind");
        let n = DisplayOp::Gamma { crtc: 1, lut: None }.encode(&mut out);
        let mut bad = out;
        bad[8] = 255;
        assert_eq!(DisplayOp::decode(&bad[..n]), None, "gamma size");
        let mut bad = out;
        bad[20] = 1;
        assert_eq!(DisplayOp::decode(&bad[..n]), None, "an entry with size 0");
        let n = DisplayOp::Clock { crtc: 1, on: true }.encode(&mut out);
        let mut bad = out;
        bad[8] = 2;
        assert_eq!(DisplayOp::decode(&bad[..n]), None, "clock state");
    }

    /// A payload follows the buffers, padded to 4 bytes, and only the
    /// kinds that carry one may (BoCreate, BoDestroy and Display).
    #[test]
    fn payload_round_trips_after_the_buffers() {
        let mut buf = [0xaau8; 256];
        let payload = [1u8, 2, 3, 4, 5, 6];
        let n = encode_submission(
            &mut buf,
            &header(SubmissionKind::Display),
            &[],
            &[BufferSpec {
                access: KGPU_ACCESS_BO | KGPU_ACCESS_READ,
                bo: 9,
                extents: &[],
            }],
            &payload,
        )
        .unwrap();
        assert_eq!(n, SUBMISSION_HEADER_SIZE + BUFFER_HEADER_SIZE + 8);
        assert_eq!(&buf[n - 2..n], &[0, 0], "padding is zero");
        // Nonzero padding is refused, as nonzero pad fields are.
        for at in [n - 2, n - 1] {
            let mut bad = buf;
            bad[at] = 1;
            assert_eq!(decode_submission(&bad[..n]).unwrap_err(), RecordError::UnexpectedPayload, "byte {at}");
        }
        let v = decode_submission(&buf[..n]).unwrap();
        assert_eq!(v.encoded_len, n);
        assert_eq!(v.payload(), &payload);
        let b = v.buffer(0).unwrap();
        assert_eq!((b.access, b.bo, b.extent_count()), (KGPU_ACCESS_BO | KGPU_ACCESS_READ, 9, 0));
        for cut in 0..n {
            assert!(decode_submission(&buf[..cut]).is_err(), "cut {cut}");
        }
        let n = encode_submission(&mut buf, &header(SubmissionKind::BoCreate), &[], &[], &[0; 16])
            .unwrap();
        assert_eq!(decode_submission(&buf[..n]).unwrap().payload(), &[0; 16]);
        let n = encode_submission(&mut buf, &header(SubmissionKind::BoDestroy), &[], &[], &[0; 8])
            .unwrap();
        assert_eq!(decode_submission(&buf[..n]).unwrap().payload(), &[0; 8]);
        // Kinds that carry no payload.
        for kind in [
            SubmissionKind::Submit,
            SubmissionKind::ContextCreate,
            SubmissionKind::ContextDestroy,
        ] {
            assert_eq!(
                encode_submission(&mut buf, &header(kind), &[], &[], &[1, 2, 3, 4]),
                Err(RecordError::UnexpectedPayload),
                "{kind:?}"
            );
        }
        assert_eq!(
            encode_submission(
                &mut buf,
                &header(SubmissionKind::Display),
                &[],
                &[],
                &[0; KGPU_MAX_PAYLOAD as usize + 4]
            ),
            Err(RecordError::TooMany)
        );
    }

    /// A BO entry names a BO and no extents; a memory entry names no BO.
    #[test]
    fn bo_entries_are_checked() {
        let mut buf = [0u8; 256];
        let enc = |buf: &mut [u8], access, bo, extents: &[Extent]| {
            encode_submission(
                buf,
                &header(SubmissionKind::Submit),
                &[ext(0, 16)],
                &[BufferSpec { access, bo, extents }],
                &[],
            )
        };
        assert!(enc(&mut buf, KGPU_ACCESS_BO, 3, &[]).is_ok());
        assert!(enc(&mut buf, KGPU_ACCESS_BO | KGPU_ACCESS_WRITE, 3, &[]).is_ok());
        // A CPU BO entry: extents and its BO.
        assert!(enc(&mut buf, KGPU_ACCESS_READ, 3, &[ext(0, 4)]).is_ok());
        assert_eq!(enc(&mut buf, KGPU_ACCESS_BO, 0, &[]), Err(RecordError::BadAccess(KGPU_ACCESS_BO)));
        assert_eq!(enc(&mut buf, KGPU_ACCESS_BO, 3, &[ext(0, 4)]), Err(RecordError::BadAccess(KGPU_ACCESS_BO)));
        assert_eq!(enc(&mut buf, 8, 0, &[]), Err(RecordError::BadAccess(8)));
        // The decoder applies the same rules to hostile bytes.
        let n = enc(&mut buf, KGPU_ACCESS_BO, 3, &[]).unwrap();
        let at = SUBMISSION_HEADER_SIZE + EXTENT_SIZE + offset_of!(BufferHeaderWire, bo);
        buf[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_submission(&buf[..n]).unwrap_err(), RecordError::BadAccess(KGPU_ACCESS_BO));
        let n = enc(&mut buf, KGPU_ACCESS_READ, 0, &[ext(0, 4)]).unwrap();
        let at = SUBMISSION_HEADER_SIZE + EXTENT_SIZE + offset_of!(BufferHeaderWire, pad);
        buf[at] = 1;
        assert_eq!(decode_submission(&buf[..n]).unwrap_err(), RecordError::UnexpectedPayload);
    }

    #[test]
    fn decode_rejects_truncated_and_oversized_counts() {
        let header = SubmissionHeader {
            kind: SubmissionKind::Submit,
            context: 1,
            seqno: 1,
        };
        let mut buf = [0u8; 256];
        let n = encode_submission(
            &mut buf,
            &header,
            &[ext(0, 8)],
            &[BufferSpec {
                access: KGPU_ACCESS_READ,
                bo: 0,
                extents: &[ext(8, 8)],
            }],
            &[],
        )
        .unwrap();
        for cut in 0..n {
            assert!(decode_submission(&buf[..cut]).is_err(), "cut {cut}");
        }
        // Oversized stream extent count.
        let mut bad = buf;
        bad[16..20].copy_from_slice(&(KGPU_MAX_EXTENTS + 1).to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::TooMany
        );
        // Count that would overflow a naive size computation.
        bad[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::TooMany
        );
        // Oversized buffer count.
        let mut bad = buf;
        bad[20..24].copy_from_slice(&(KGPU_MAX_BUFFERS + 1).to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::TooMany
        );
        // Oversized per-buffer extent count.
        let mut bad = buf;
        let at = 32 + 16 + 4;
        bad[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::TooMany
        );
        // Count claims more extents than bytes present.
        let mut bad = buf;
        bad[at..at + 4].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::Truncated
        );
        // Bad access and unknown kind.
        let mut bad = buf;
        bad[32 + 16..32 + 20].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::BadAccess(0)
        );
        let mut bad = buf;
        bad[0] = 0;
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::UnknownKind(0)
        );
        // A context-create record must not carry extents.
        let mut bad = buf;
        bad[0] = 2;
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::UnexpectedPayload
        );
        // A nonzero header pad, or a payload length on a kind with none.
        let mut bad = buf;
        bad[28] = 1;
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::UnexpectedPayload
        );
        let mut bad = buf;
        bad[24..28].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            decode_submission(&bad[..n]).unwrap_err(),
            RecordError::UnexpectedPayload
        );
    }
}
