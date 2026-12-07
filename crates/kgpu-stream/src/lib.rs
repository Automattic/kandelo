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
//! Version 23 makes red, red-green and half-float images EGLImages (Rust
//! GPU slice 6 Task 8): `ImageCreate`, `ImageImport` and `TextureKeep`
//! take every texture pair and renderbuffer format the executor stores,
//! and `img::texture_pair` and `img::renderbuffer_format` map the
//! `R8`, `RG8`, `R16F`, `RG16F` and `RGBA16F` renderbuffers to and from
//! their texture pairs. Version 22 streams are refused, since their
//! executor refused those images.
//!
//! Version 22 adds `GL_EXT_texture_rg` (Rust GPU slice 6 Task 4): the
//! `tex::RED` and `tex::RG` formats in `tex::PIXEL_FORMATS`, of bytes and
//! of half floats, which the executor stores as `R8`, `RG8`, `R16F` and
//! `RG16F` (`tex::internal_format`), and those four in
//! `fb::RENDERBUFFER_FORMATS`. Version 21 streams are refused, since their
//! executor refused those formats.
//!
//! Version 21 adds half-float images (Rust GPU slice 6, for
//! `GL_OES_texture_half_float`, `GL_OES_texture_half_float_linear` and
//! `GL_EXT_color_buffer_half_float`): `tex::HALF_FLOAT_OES` pairs in
//! `tex::PIXEL_FORMATS` for all five formats (the guest driver's tables;
//! the executor takes RGBA half-float images only, `tex::executor_pair`),
//! the `fb::RGBA16F` renderbuffer format, and a `type_` word in `ReadPixels` (after `h`):
//! `tex::UNSIGNED_BYTE` reads a fixed-point color buffer as RGBA bytes and
//! `tex::FLOAT` a floating-point one as RGBA floats. The renderer must
//! expose `REQUIRED_EXTENSIONS`. Version 20 streams are refused: their
//! `ReadPixels` payload is 4 bytes shorter, and their executor refused the
//! new pairs and format.
//!
//! Version 20 gives each upload source an offset into its buffer table
//! entry (Rust GPU slice 5 slice-review S1): `BufferData`,
//! `BufferSubData`, `UniformData` (`src_offset`), `TextureImage` and
//! `TextureSubImage` (`buffer_offset`) each gain a last payload word, the
//! byte offset of their data in the entry they name. So one entry can
//! carry every staging copy of a submission, and a draw from client
//! arrays no longer spends two of the table's `KGPU_MAX_BUFFERS` entries.
//! The offset of a record with no source (`buf::NO_SOURCE`,
//! `tex::NO_BUFFER`, `uni::INLINE`) is 0. A stream holds at most
//! `MAX_RECORDS` records, so the executor's plan of a maximal stream fits
//! its memory (each decoded `Command` is 128 bytes); with one entry per
//! submission a stream of small records can reach that count before
//! `KGPU_MAX_STREAM`. Version 19 streams are refused.
//!
//! Version 19 adds EGLImages of GL objects (Rust GPU slice 5 Task 12).
//! Each context has an image table of nonzero names it chooses, as for
//! textures. `ImageCreate` makes a texture's image (a 2D level or a cube
//! face's) or a renderbuffer the storage of a new image; `ImageRelease`
//! drops a table entry; `ImageExport` offers an image to one other
//! context, and `ImageImport` in that context takes the offer into its
//! own table, so two contexts alias only when both of their owners ask;
//! `TextureFromImage` and `RenderbufferFromImage` make an object a sibling
//! of an image; `TextureOrphan` gives an image's source texture fresh
//! storage, and each `TextureKeep` that follows copies one of its other
//! images into it. Version 18 streams are refused.
//!
//! Version 18 completes window surfaces (Rust GPU slice 5 Task 9).
//! `SurfaceCreate` carries a color format in its byte 14, formerly
//! reserved: `SURFACE_RGBA8` (0) or `SURFACE_RGB8` (1), so pbuffers of the
//! RGB8 EGL configs have RGB8 storage (alpha reads 1); any other value is
//! refused. `TextureCopy` and `TextureCopySub` may carry the record flag
//! `COPY_FLIP_Y`: the source is a window surface, stored top row first, so
//! the rectangle is copied with its rows reversed. Every other record's
//! flags, and every other flag, must be 0. `SurfaceColor` with buffer
//! `SURFACE_COLOR_NONE` detaches the window's color buffer: after a swap
//! hands a frame's BO over, the driver detaches it in the same stream, so
//! no later bind of the window names the BO the display shows (ruling
//! F19). Version 17 streams are refused.
//!
//! Version 17 adds kgpu BO surfaces and EGLImage siblings (Rust GPU slice
//! 5 ruling G9). Each names a BO by its index in the submission's buffer
//! table, which must be a BO entry (`KGPU_ACCESS_BO`): `SurfaceBo` makes a
//! window surface name whose depth and stencil are keyed by its anchor BO
//! (the window's idle back buffer, listed READ); `SurfaceColor` makes a
//! listed WRITE BO that surface's color buffer until the next
//! `SurfaceColor`; `TextureFromBo` and `RenderbufferFromBo` make an object
//! a sibling of a listed BO, sharing its storage (`GL_OES_EGL_image`).
//! Version 16 streams are refused, since their executor knew none of them.
//!
//! Version 16 refuses a `DrawState` whose RGB blend factors mix the
//! constant-color and constant-alpha families, which WebGL 2 refuses
//! (`draw::constant_blend_conflict`), whatever the blend color; the guest
//! driver folds such a source factor into the fragment shader instead
//! (slice 4b ruling F12). Version 15 streams are refused: their executor
//! lowered the mix under a grey blend color, and their driver sent it.
//!
//! Version 14 adds what a draw needs beyond the vertex arrays and the
//! program (`draw`): `DrawState`, the rasterization and per-fragment state
//! a draw obeys that a clear does not (blending, the depth and stencil
//! tests, culling, polygon offset, multisample coverage, line width and
//! the depth range), as one block; and `TextureBind`, the texture each
//! texture unit samples; and the draws, `Draw` (`count` vertices from
//! `first`) and `DrawIndexed` (`count` indices of `type_` at `offset` of
//! buffer `buffer`), of the context's program, vertex arrays, uniforms and
//! textures into its bound target. Version 13 streams are refused, since
//! their executor knew none of them.
//!
//! Version 13 gives each uniform of a program's interface table its GL
//! type (`prog::Interface`), so the executor refuses an upload of another
//! type before anything runs. Version 12 streams are refused: their
//! interface tables are laid out without the type.
//!
//! Version 12 adds uniform uploads (`uni`): `UniformData` sets `count`
//! consecutive elements of one uniform of a program, from the guest
//! driver's location, with the values inline in the record when there are
//! at most `uni::MAX_INLINE` 32-bit words of them and from a READ entry of
//! the buffer table otherwise. Version 11 streams are refused, since their
//! executor knew no uniforms.
//!
//! Version 11 adds GLSL programs (`prog`): `ProgramCreate` compiles and
//! links a program the guest driver emitted as GLSL ES 3.00, from three
//! READ entries of the buffer table (the vertex and fragment sources and
//! the program's interface table, `prog::Interface`), under a nonzero name
//! the driver chooses within its context; `ProgramDestroy` frees one and
//! `ProgramUse` makes one the program later draws run (0: none). Version
//! 10 streams are refused, since their executor knew no programs.
//!
//! Version 10 lets the guest driver read a buffer's store back and hint a
//! store's first use. `BufferRead` copies a region of a buffer's store
//! into a WRITE entry of the buffer table: the guest driver keeps a copy
//! of a store only where it scans indices, and reads the GPU's copy once
//! when a draw first needs one it lacks (slice 4b Ruling F8b).
//! `BufferData` gains `target`, `buf::ELEMENT_ARRAY_BUFFER` for a store
//! specified while bound as indices and `buf::ARRAY_BUFFER` otherwise, so
//! the executor creates the platform buffer of that type first (Ruling
//! S15's twins). Version 9 streams are refused: their `BufferData` payload
//! is 4 bytes shorter.
//!
//! Version 9 added vertex attribute arrays (`vtx`): `AttribPointer`,
//! `AttribEnable` and `AttribCurrent` set one generic attribute of the
//! context's vertex array state, the source of a later draw's vertices. An
//! array is always in a buffer of the context: the guest driver stages
//! client-memory and `GL_FIXED` arrays into buffers first, since WebGL 2
//! has neither. Version 8 streams are refused, since their executor knew no
//! vertex arrays.
//!
//! Version 8 gives `TextureCopySub` the destination image's pixel pair and
//! the bound color buffer's (`format`, `type_`, `source_format`,
//! `source_type`), so the executor can make a copy between component sizes
//! in steps WebGL 2 accepts (`tex::copy_converts`). Version 7 streams are
//! refused: their `TextureCopySub` payload is 16 bytes shorter.
//!
//! Version 7 added the `GL_OES_rgb8_rgba8` renderbuffer formats `fb::RGB8`
//! and `fb::RGBA8` to `fb::RENDERBUFFER_FORMATS`. Version 6 streams are
//! refused, since their executor refused those formats.
//!
//! Version 6 added renderbuffer and framebuffer objects (`fb`):
//! `RenderbufferCreate`, `RenderbufferDestroy`, `RenderbufferStorage`,
//! `FramebufferCreate`, `FramebufferDestroy`, `FramebufferAttach` and
//! `FramebufferBind`, each naming its object by a nonzero name the guest
//! driver chooses within its context. `FramebufferBind` with 0 makes the
//! bound surface the target of clears, reads and copies again. Version 5
//! streams are refused, since their executor knew no framebuffers.
//!
//! Version 5 added buffer objects (`buf`): `BufferCreate`, `BufferDestroy`,
//! `BufferData` and `BufferSubData`, each naming a buffer by a nonzero
//! name the guest driver chooses within its context. Data comes from an
//! entry of the submission's buffer table; a `BufferData` with no source
//! (`buf::NO_SOURCE`) gives a zero-filled store. Version 4 streams are
//! refused, since their executor knew no buffers.
//!
//! Version 4 added texture objects (`tex`): `TextureCreate`,
//! `TextureDestroy`, `TextureImage`, `TextureSubImage`, `TextureCopy`,
//! `TextureCopySub`, `TextureParam` and `GenerateMipmap`, each naming a
//! texture by a nonzero name the guest driver chooses within its context.
//! Upload data is an entry of the submission's buffer table, in tight rows
//! (no row padding), bottom row first. Version 3 streams are refused, since
//! their executor knew no textures.
//!
//! Version 3 gave a surface depth and stencil buffers (`SurfaceCreate`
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

pub const KGPU_STREAM_VERSION: u16 = 23;

/// `SurfaceCreate`'s color formats (stream version 18).
pub const SURFACE_RGBA8: u8 = 0;
pub const SURFACE_RGB8: u8 = 1;
/// `TextureCopy`'s and `TextureCopySub`'s record flag: copy the rows of
/// the source rectangle reversed (a window surface's, stored top row
/// first; stream version 18).
pub const COPY_FLIP_Y: u16 = 1;
/// `SurfaceColor`'s buffer index that detaches the window's color buffer
/// (stream version 18).
pub const SURFACE_COLOR_NONE: u32 = u32::MAX;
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
pub const READ_PIXELS_PAYLOAD_SIZE: u32 = 24;
pub const SURFACE_CREATE_PAYLOAD_SIZE: u32 = 16;
pub const SURFACE_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const SURFACE_BIND_PAYLOAD_SIZE: u32 = 4;
pub const SET_STATE_PAYLOAD_SIZE: u32 = 40;
pub const TEXTURE_CREATE_PAYLOAD_SIZE: u32 = 8;
pub const TEXTURE_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const TEXTURE_IMAGE_PAYLOAD_SIZE: u32 = 40;
pub const TEXTURE_SUB_IMAGE_PAYLOAD_SIZE: u32 = 44;
pub const TEXTURE_COPY_PAYLOAD_SIZE: u32 = 32;
pub const TEXTURE_COPY_SUB_PAYLOAD_SIZE: u32 = 52;
pub const TEXTURE_PARAM_PAYLOAD_SIZE: u32 = 12;
pub const GENERATE_MIPMAP_PAYLOAD_SIZE: u32 = 4;
pub const BUFFER_CREATE_PAYLOAD_SIZE: u32 = 4;
pub const BUFFER_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const BUFFER_DATA_PAYLOAD_SIZE: u32 = 24;
pub const BUFFER_SUB_DATA_PAYLOAD_SIZE: u32 = 20;
pub const BUFFER_READ_PAYLOAD_SIZE: u32 = 16;
pub const PROGRAM_CREATE_PAYLOAD_SIZE: u32 = 24;
pub const PROGRAM_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const PROGRAM_USE_PAYLOAD_SIZE: u32 = 4;
pub const RENDERBUFFER_CREATE_PAYLOAD_SIZE: u32 = 4;
pub const RENDERBUFFER_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const RENDERBUFFER_STORAGE_PAYLOAD_SIZE: u32 = 16;
pub const FRAMEBUFFER_CREATE_PAYLOAD_SIZE: u32 = 4;
pub const FRAMEBUFFER_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const FRAMEBUFFER_ATTACH_PAYLOAD_SIZE: u32 = 24;
pub const FRAMEBUFFER_BIND_PAYLOAD_SIZE: u32 = 4;
pub const ATTRIB_POINTER_PAYLOAD_SIZE: u32 = 28;
pub const ATTRIB_ENABLE_PAYLOAD_SIZE: u32 = 8;
pub const ATTRIB_CURRENT_PAYLOAD_SIZE: u32 = 20;
/// Five words, then `uni::MAX_INLINE` words of inline values.
pub const UNIFORM_DATA_PAYLOAD_SIZE: u32 = 24 + 4 * uni::MAX_INLINE;
pub const DRAW_STATE_PAYLOAD_SIZE: u32 = 4 * draw::STATE_WORDS as u32;
pub const TEXTURE_BIND_PAYLOAD_SIZE: u32 = 12;
pub const DRAW_PAYLOAD_SIZE: u32 = 12;
pub const DRAW_INDEXED_PAYLOAD_SIZE: u32 = 20;
pub const SURFACE_BO_PAYLOAD_SIZE: u32 = 12;
pub const SURFACE_COLOR_PAYLOAD_SIZE: u32 = 8;
pub const TEXTURE_FROM_BO_PAYLOAD_SIZE: u32 = 8;
pub const RENDERBUFFER_FROM_BO_PAYLOAD_SIZE: u32 = 8;
pub const IMAGE_CREATE_PAYLOAD_SIZE: u32 = 36;
pub const IMAGE_RELEASE_PAYLOAD_SIZE: u32 = 4;
pub const IMAGE_EXPORT_PAYLOAD_SIZE: u32 = 8;
pub const IMAGE_IMPORT_PAYLOAD_SIZE: u32 = 28;
pub const TEXTURE_FROM_IMAGE_PAYLOAD_SIZE: u32 = 8;
pub const RENDERBUFFER_FROM_IMAGE_PAYLOAD_SIZE: u32 = 8;
pub const TEXTURE_ORPHAN_PAYLOAD_SIZE: u32 = 4;
pub const TEXTURE_KEEP_PAYLOAD_SIZE: u32 = 28;
/// The largest payload of any op (`DrawState`).
pub const MAX_PAYLOAD_SIZE: u32 = DRAW_STATE_PAYLOAD_SIZE;

/// The most records one stream holds (stream version 20). The executor
/// decodes a whole stream before running it, at `size_of::<Command>()`
/// (128) bytes a record, and its memory is 16 MiB
/// (`host/src/kgpu/protocol.ts`): a maximal stream of the smallest,
/// 12-byte, records would be 87,381 of them, an 11 MiB plan. 16,384
/// records plan in 2 MiB. The executor refuses a stream with more
/// (`EPROTO`); the guest driver submits before queuing one more.
pub const MAX_RECORDS: u32 = 16384;
const _: () = assert!(UNIFORM_DATA_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);
const _: () = assert!(SET_STATE_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);
const _: () = assert!(TEXTURE_COPY_SUB_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);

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
    /// What the driver reports: one vector below what it requires of the
    /// renderer (`RESERVED_VERTEX_UNIFORM_VECTORS`).
    pub const MAX_VERTEX_UNIFORM_VECTORS: i32 = 254;
    /// The vertex uniform vectors every emitted vertex shader takes beside
    /// the program's own: the driver's depth uniform (slice 4b ruling
    /// F11, `kandelo_glsl::DEPTH_UNIFORM`) and its flip uniform (slice 5
    /// ruling G9, `kandelo_glsl::FLIP_UNIFORM`).
    pub const RESERVED_VERTEX_UNIFORM_VECTORS: i32 = 2;
    /// What the driver reports: one vector below what it requires of the
    /// renderer (`RESERVED_FRAGMENT_UNIFORM_VECTORS`).
    pub const MAX_FRAGMENT_UNIFORM_VECTORS: i32 = 222;
    /// The fragment uniform vectors an emitted fragment shader takes
    /// beside the program's own: the driver's blend uniform (slice 4b
    /// ruling F12, `kandelo_glsl::BLEND_UNIFORM`) and its flip uniform
    /// (slice 5 ruling G9, `kandelo_glsl::FLIP_UNIFORM`). The driver's depth
    /// uniform, where a fragment shader reads `gl_DepthRange`, counts
    /// against the program's own as one vector, as the linker packs it.
    pub const RESERVED_FRAGMENT_UNIFORM_VECTORS: i32 = 2;
    pub const MAX_VARYING_VECTORS: i32 = 15;
    /// The aliased point size range. Its top is the lowest the three
    /// engines report (Firefox 155 on Apple GPUs: 1..64; WebKit: 1..511;
    /// Chromium's SwiftShader: 1..1023). GLES 2.0 requires only 1.
    pub const ALIASED_POINT_SIZE_RANGE: [i32; 2] = [1, 64];
    pub const ALIASED_LINE_WIDTH_RANGE: [i32; 2] = [1, 1];
}

/// Texture objects as the stream carries them: targets, faces, the pixel
/// formats and types an upload may use, and the parameters a texture has.
/// Every value is the OpenGL ES 2.0 enumerant, which WebGL 2 shares.
///
/// WHY here: the guest driver validates every GL call against GLES 2.0 and
/// the executor checks every record against the same tables before a
/// backend sees it, so both read one definition.
pub mod tex {
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    /// The six cube faces are consecutive: +X, -X, +Y, -Y, +Z, -Z.
    pub const CUBE_MAP_POSITIVE_X: u32 = 0x8515;
    pub const CUBE_MAP_NEGATIVE_Z: u32 = 0x851A;

    pub const ALPHA: u32 = 0x1906;
    pub const RGB: u32 = 0x1907;
    pub const RGBA: u32 = 0x1908;
    pub const LUMINANCE: u32 = 0x1909;
    pub const LUMINANCE_ALPHA: u32 = 0x190A;
    /// `GL_RED_EXT` and `GL_RG_EXT` (`GL_EXT_texture_rg`, stream version
    /// 22): one and two components, sampled as (R, 0, 0, 1) and
    /// (R, G, 0, 1).
    pub const RED: u32 = 0x1903;
    pub const RG: u32 = 0x8227;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const UNSIGNED_SHORT_4_4_4_4: u32 = 0x8033;
    pub const UNSIGNED_SHORT_5_5_5_1: u32 = 0x8034;
    pub const UNSIGNED_SHORT_5_6_5: u32 = 0x8363;
    /// `GL_HALF_FLOAT_OES` (`GL_OES_texture_half_float`, stream version
    /// 21): IEEE binary16 components, two bytes each. WebGL 2 names the
    /// type `HALF_FLOAT`; the executor lowers it (`webgl_type`).
    pub const HALF_FLOAT_OES: u32 = 0x8D61;
    /// WebGL 2's `HALF_FLOAT`.
    pub const HALF_FLOAT: u32 = 0x140B;
    /// `GL_FLOAT`: `ReadPixels` of a floating-point color buffer only.
    pub const FLOAT: u32 = 0x1406;

    /// GLES 2.0.25 Table 3.4: every valid (format, type) pair and its bytes
    /// per pixel. A texture's internal format is its format (§3.7.1); WebGL
    /// 2 accepts these unsized formats with the same pairs.
    /// `GL_OES_texture_half_float` adds `HALF_FLOAT_OES` for all five
    /// formats, two bytes per component (stream version 21), and
    /// `GL_EXT_texture_rg` adds `RED` and `RG` of bytes and of half floats
    /// (stream version 22).
    pub const PIXEL_FORMATS: [(u32, u32, u32); 17] = [
        (RGBA, UNSIGNED_BYTE, 4),
        (RGB, UNSIGNED_BYTE, 3),
        (RGBA, UNSIGNED_SHORT_4_4_4_4, 2),
        (RGBA, UNSIGNED_SHORT_5_5_5_1, 2),
        (RGB, UNSIGNED_SHORT_5_6_5, 2),
        (LUMINANCE_ALPHA, UNSIGNED_BYTE, 2),
        (LUMINANCE, UNSIGNED_BYTE, 1),
        (ALPHA, UNSIGNED_BYTE, 1),
        (RGBA, HALF_FLOAT_OES, 8),
        (RGB, HALF_FLOAT_OES, 6),
        (LUMINANCE_ALPHA, HALF_FLOAT_OES, 4),
        (LUMINANCE, HALF_FLOAT_OES, 2),
        (ALPHA, HALF_FLOAT_OES, 2),
        (RED, UNSIGNED_BYTE, 1),
        (RG, UNSIGNED_BYTE, 2),
        (RED, HALF_FLOAT_OES, 2),
        (RG, HALF_FLOAT_OES, 4),
    ];
    /// The five base internal formats (Table 3.8), and `GL_EXT_texture_rg`'s
    /// two.
    pub const FORMATS: [u32; 7] = [ALPHA, LUMINANCE, LUMINANCE_ALPHA, RGB, RGBA, RED, RG];
    /// The four types (Table 3.2) and `HALF_FLOAT_OES`.
    pub const TYPES: [u32; 5] =
        [UNSIGNED_BYTE, UNSIGNED_SHORT_5_6_5, UNSIGNED_SHORT_4_4_4_4, UNSIGNED_SHORT_5_5_5_1, HALF_FLOAT_OES];

    /// Bytes per pixel of a valid pair, `None` for any other.
    pub fn bytes_per_pixel(format: u32, type_: u32) -> Option<u32> {
        PIXEL_FORMATS.iter().find(|&&(f, t, _)| (f, t) == (format, type_)).map(|&(_, _, b)| b)
    }

    /// The red, green, blue and alpha bits of a valid pair's image, as
    /// WebGL 2 stores it: ES 3.0.6 Table 3.12's effective internal format
    /// of the unsized pair, with luminance counted as red (ES 3.0.6 §3.8.5:
    /// "a luminance component is considered to match with a red
    /// component"). `None` for any other pair.
    pub fn component_bits(format: u32, type_: u32) -> Option<[u8; 4]> {
        Some(match (format, type_) {
            (RGBA, UNSIGNED_BYTE) => [8, 8, 8, 8],
            (RGB, UNSIGNED_BYTE) => [8, 8, 8, 0],
            (RGBA, UNSIGNED_SHORT_4_4_4_4) => [4, 4, 4, 4],
            (RGBA, UNSIGNED_SHORT_5_5_5_1) => [5, 5, 5, 1],
            (RGB, UNSIGNED_SHORT_5_6_5) => [5, 6, 5, 0],
            (LUMINANCE_ALPHA, UNSIGNED_BYTE) => [8, 0, 0, 8],
            (LUMINANCE, UNSIGNED_BYTE) => [8, 0, 0, 0],
            (ALPHA, UNSIGNED_BYTE) => [0, 0, 0, 8],
            (RGBA, HALF_FLOAT_OES) => [16, 16, 16, 16],
            (RGB, HALF_FLOAT_OES) => [16, 16, 16, 0],
            (LUMINANCE_ALPHA, HALF_FLOAT_OES) => [16, 0, 0, 16],
            (LUMINANCE, HALF_FLOAT_OES) => [16, 0, 0, 0],
            (ALPHA, HALF_FLOAT_OES) => [0, 0, 0, 16],
            (RED, UNSIGNED_BYTE) => [8, 0, 0, 0],
            (RG, UNSIGNED_BYTE) => [8, 8, 0, 0],
            (RED, HALF_FLOAT_OES) => [16, 0, 0, 0],
            (RG, HALF_FLOAT_OES) => [16, 16, 0, 0],
            _ => return None,
        })
    }

    /// The WebGL 2 type of a pair's type: `HALF_FLOAT` for
    /// `HALF_FLOAT_OES`, which WebGL 2 does not accept, and the type itself
    /// for every other.
    pub const fn webgl_type(type_: u32) -> u32 {
        if type_ == HALF_FLOAT_OES { HALF_FLOAT } else { type_ }
    }

    /// The internal format the executor gives a texture image of a pair
    /// it takes (`executor_pair`). GLES 2.0 has no sized formats, and
    /// WebGL 2 accepts the byte and packed pairs unsized, but half floats
    /// only sized (ES 3.0.6 Table 3.2 has no unsized half-float row): RGBA
    /// of `HALF_FLOAT_OES` is `RGBA16F` (0x881A), which
    /// `EXT_color_buffer_float` also makes color-renderable. WebGL 2 has
    /// no unsized red or red-green formats at all (ES 3.0.6 Table 3.2), so
    /// `GL_EXT_texture_rg`'s images are sized: `R8` (0x8229), `RG8`
    /// (0x822B), `R16F` (0x822D) and `RG16F` (0x822F), each sampled and
    /// rendered as GLES 2.0 says.
    pub const fn internal_format(format: u32, type_: u32) -> u32 {
        match (format, type_) {
            (RGBA, HALF_FLOAT_OES) => 0x881A,
            (RED, UNSIGNED_BYTE) => 0x8229,
            (RG, UNSIGNED_BYTE) => 0x822B,
            (RED, HALF_FLOAT_OES) => 0x822D,
            (RG, HALF_FLOAT_OES) => 0x822F,
            _ => format,
        }
    }

    /// Whether the executor takes a texture image of a valid pair: every
    /// one but half floats of RGB, luminance or alpha. WebGL 2 has no such
    /// half-float format it renders and samples as GLES 2.0 does, so the
    /// guest driver expands those images to RGBA half floats (alpha 1,
    /// luminance in red, green and blue) and keeps their own format in its
    /// model. RED and RG half floats have WebGL 2 formats of their own.
    pub const fn executor_pair(format: u32, type_: u32) -> bool {
        type_ != HALF_FLOAT_OES || matches!(format, RGBA | RED | RG)
    }

    /// The format the executor stores a valid pair's image as: its own,
    /// or RGBA for the half-float images `executor_pair` refuses, which
    /// the guest driver sends expanded (stream version 23: an EGLImage's
    /// description keeps the image's own pair, and the executor gives its
    /// zero storage and kept copies this format).
    pub const fn executor_format(format: u32, type_: u32) -> u32 {
        if executor_pair(format, type_) { format } else { RGBA }
    }

    /// IEEE binary16 bits of `v`, rounded to nearest even, with overflow to
    /// infinity and NaN kept a NaN (`GL_OES_texture_half_float` §2.1.2).
    pub fn f32_to_half(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let mant = bits & 0x7f_ffff;
        if exp == 0xff {
            return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
        }
        let e = exp - 127 + 15;
        if e >= 0x1f {
            return sign | 0x7c00;
        }
        if e <= 0 {
            // Subnormal half (or zero): shift the implicit-one mantissa.
            if e < -10 {
                return sign;
            }
            let m = mant | 0x80_0000;
            let shift = (14 - e) as u32;
            let half = m >> shift;
            let rest = m & ((1 << shift) - 1);
            let mid = 1 << (shift - 1);
            let round = rest > mid || (rest == mid && half & 1 == 1);
            return sign | (half as u16 + round as u16);
        }
        let half = ((e as u32) << 10) | (mant >> 13);
        let rest = mant & 0x1fff;
        let round = rest > 0x1000 || (rest == 0x1000 && half & 1 == 1);
        // A carry out of the mantissa raises the exponent, to infinity at
        // most, which is the right rounding.
        sign | (half + round as u32) as u16
    }

    /// The value of IEEE binary16 bits.
    pub fn half_to_f32(h: u16) -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = u32::from((h >> 10) & 0x1f);
        let mant = u32::from(h & 0x3ff);
        let bits = match (exp, mant) {
            (0, 0) => sign,
            (0, _) => {
                // Subnormal: normalize.
                let mut e = 127 - 15 + 1;
                let mut m = mant;
                while m & 0x400 == 0 {
                    m <<= 1;
                    e -= 1;
                }
                sign | ((e as u32) << 23) | ((m & 0x3ff) << 13)
            }
            (0x1f, _) => sign | 0x7f80_0000 | (mant << 13),
            _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
        };
        f32::from_bits(bits)
    }

    /// Whether a copy from a color buffer of the `source` pair into an
    /// image of the `dest` pair changes a component's size. GLES 2.0 allows
    /// any such copy that Table 3.9 allows (§3.7.2); WebGL 2 refuses one as
    /// a single CopyTexSubImage2D, since ES 3.0.6 §3.8.5 makes a sized
    /// destination's component sizes "exactly match the corresponding
    /// component sizes of the source buffer's effective internal format",
    /// and WebGL 2 holds every GLES 2.0 image at its sized effective
    /// format. The executor then copies in steps WebGL 2 accepts. A
    /// component the destination lacks is not compared; invalid pairs
    /// compare as converting.
    pub fn copy_converts(source: (u32, u32), dest: (u32, u32)) -> bool {
        let (Some(from), Some(to)) = (component_bits(source.0, source.1), component_bits(dest.0, dest.1)) else {
            return true;
        };
        from.iter().zip(&to).any(|(&f, &t)| t != 0 && f != t)
    }

    /// Writes one RGBA8 pixel into `out` as one pixel of a valid pair: each
    /// component converted to the type's bits by round to nearest (ES 2.0
    /// Table 4.4, `c = (2^N - 1) f`), and the image's components taken as
    /// ES 2.0 §3.7.2's Table 3.9 conversion takes them (luminance from red).
    /// A packed type's first component is in its most significant bits
    /// (Table 3.6), stored little-endian. `out` holds `bytes_per_pixel`
    /// bytes; an invalid pair writes nothing.
    pub fn pack_rgba8(rgba: &[u8; 4], format: u32, type_: u32, out: &mut [u8]) {
        let fields: &[u32] = match type_ {
            UNSIGNED_SHORT_5_6_5 => &[5, 6, 5],
            UNSIGNED_SHORT_4_4_4_4 => &[4, 4, 4, 4],
            UNSIGNED_SHORT_5_5_5_1 => &[5, 5, 5, 1],
            _ => {
                let [r, g, b, a] = *rgba;
                match format {
                    RGBA => out[..4].copy_from_slice(&[r, g, b, a]),
                    RGB => out[..3].copy_from_slice(&[r, g, b]),
                    LUMINANCE_ALPHA => out[..2].copy_from_slice(&[r, a]),
                    LUMINANCE | RED => out[0] = r,
                    RG => out[..2].copy_from_slice(&[r, g]),
                    ALPHA => out[0] = a,
                    _ => {}
                }
                return;
            }
        };
        let mut packed = 0u32;
        let mut shift = 16;
        for (&v, &bits) in rgba.iter().zip(fields) {
            shift -= bits;
            let max = (1u32 << bits) - 1;
            packed |= ((u32::from(v) * max * 2 + 255) / 510) << shift;
        }
        out[..2].copy_from_slice(&(packed as u16).to_le_bytes());
    }

    /// The bytes of a `width`x`height` image of a valid pair in tight rows,
    /// as the stream carries uploads. `None` for a negative size or an
    /// invalid pair.
    pub fn tight_bytes(width: i32, height: i32, format: u32, type_: u32) -> Option<u64> {
        if width < 0 || height < 0 {
            return None;
        }
        Some(u64::from(bytes_per_pixel(format, type_)?) * width as u64 * height as u64)
    }

    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const NEAREST: u32 = 0x2600;
    pub const LINEAR: u32 = 0x2601;
    pub const NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
    pub const LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
    pub const NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
    pub const LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
    pub const REPEAT: u32 = 0x2901;
    pub const CLAMP_TO_EDGE: u32 = 0x812F;
    pub const MIRRORED_REPEAT: u32 = 0x8370;

    /// The texture parameters (Table 3.10), in `TextureParam` order, with
    /// their initial values (§3.7.12), which are also a new WebGL 2
    /// texture's.
    pub const PARAMS: [(u32, u32); 4] = [
        (TEXTURE_MIN_FILTER, NEAREST_MIPMAP_LINEAR),
        (TEXTURE_MAG_FILTER, LINEAR),
        (TEXTURE_WRAP_S, REPEAT),
        (TEXTURE_WRAP_T, REPEAT),
    ];

    /// Whether `value` is a legal value of parameter `pname` (Table 3.10).
    pub fn param_valid(pname: u32, value: u32) -> bool {
        match pname {
            TEXTURE_MIN_FILTER => matches!(
                value,
                NEAREST | LINEAR | NEAREST_MIPMAP_NEAREST | LINEAR_MIPMAP_NEAREST | NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR
            ),
            TEXTURE_MAG_FILTER => matches!(value, NEAREST | LINEAR),
            TEXTURE_WRAP_S | TEXTURE_WRAP_T => matches!(value, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT),
            _ => false,
        }
    }

    /// The largest level a 2D texture may have: log2 of `MAX_TEXTURE_SIZE`.
    pub const MAX_LEVEL_2D: i32 = super::limits::MAX_TEXTURE_SIZE.trailing_zeros() as i32;
    /// The largest level a cube map may have.
    pub const MAX_LEVEL_CUBE: i32 = super::limits::MAX_CUBE_MAP_TEXTURE_SIZE.trailing_zeros() as i32;
    const _: () = assert!((super::limits::MAX_TEXTURE_SIZE as u32).is_power_of_two());
    const _: () = assert!((super::limits::MAX_CUBE_MAP_TEXTURE_SIZE as u32).is_power_of_two());

    /// The largest width and height an image of `target`'s level `level`
    /// may have, `None` past the last level (§3.7.1).
    pub fn max_size(target: u32, level: i32) -> Option<i32> {
        let (max, last) = if target == TEXTURE_CUBE_MAP {
            (super::limits::MAX_CUBE_MAP_TEXTURE_SIZE, MAX_LEVEL_CUBE)
        } else {
            (super::limits::MAX_TEXTURE_SIZE, MAX_LEVEL_2D)
        };
        (0..=last).contains(&level).then(|| max >> level)
    }

    /// The texture target a face names: `TEXTURE_2D` for itself, the cube
    /// map for its six faces.
    pub fn face_target(face: u32) -> Option<u32> {
        match face {
            TEXTURE_2D => Some(TEXTURE_2D),
            CUBE_MAP_POSITIVE_X..=CUBE_MAP_NEGATIVE_Z => Some(TEXTURE_CUBE_MAP),
            _ => None,
        }
    }

    /// `TextureImage.buffer` when the image has no data: its storage is
    /// allocated with unspecified contents.
    pub const NO_BUFFER: u32 = u32::MAX;

    /// The most textures one context may hold in the executor at once:
    /// far above what GLES 2 programs use, and a bound on the objects one
    /// context can make the backend create. The executor faults a stream
    /// that exceeds it; the guest driver answers `GL_OUT_OF_MEMORY` first.
    pub const MAX_TEXTURES: usize = 16384;
}

/// Buffer objects as the stream carries them (GLES 2.0.25 §2.9). Every
/// value is the OpenGL ES 2.0 enumerant, which WebGL 2 shares.
///
/// WHY here: the guest driver answers every buffer error and query and the
/// executor checks every record against the same limits, so both read one
/// definition.
pub mod buf {
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const STREAM_DRAW: u32 = 0x88E0;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const DYNAMIC_DRAW: u32 = 0x88E8;
    /// The usages GLES 2.0 defines (§2.9); the READ and COPY usages are ES
    /// 3.0's.
    pub const USAGES: [u32; 3] = [STREAM_DRAW, STATIC_DRAW, DYNAMIC_DRAW];

    /// The largest store, in bytes. A store with data is one upload, and
    /// the GPU worker stages at most 64 MiB per upload (as for a 4096x4096
    /// RGBA image), so a larger store could not be filled; the guest driver
    /// answers `GL_OUT_OF_MEMORY` for one (§2.9) and the executor refuses
    /// it.
    pub const MAX_SIZE: u32 = 64 << 20;

    /// The most buffers one context may hold in the executor at once, as
    /// for textures (`tex::MAX_TEXTURES`).
    pub const MAX_BUFFERS: usize = 16384;

    /// `BufferData.src` for a store without data: zero-filled.
    pub const NO_SOURCE: u32 = u32::MAX;

    /// The `BufferData.target` hints: the store was specified while bound
    /// as indices, or otherwise.
    pub const TARGETS: [u32; 2] = [ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER];
}

/// Renderbuffer and framebuffer objects as the stream carries them (GLES
/// 2.0.25 §4.4). Every value is the OpenGL ES 2.0 enumerant, which WebGL 2
/// shares.
///
/// WHY here: the guest driver models every renderbuffer, attachment and
/// completeness rule, and the executor checks every record against the same
/// tables before a backend sees it, so both read one definition.
pub mod fb {
    pub const RENDERBUFFER: u32 = 0x8D41;
    /// `FramebufferAttach.kind` for a texture image.
    pub const TEXTURE: u32 = 0x1702;
    /// `FramebufferAttach.kind` that detaches the attachment point.
    pub const NONE: u32 = 0;

    pub const RGBA4: u32 = 0x8056;
    pub const RGB5_A1: u32 = 0x8057;
    pub const RGB565: u32 = 0x8D62;
    pub const DEPTH_COMPONENT16: u32 = 0x81A5;
    pub const STENCIL_INDEX8: u32 = 0x8D48;
    /// `GL_RGB8_OES` and `GL_RGBA8_OES` (`GL_OES_rgb8_rgba8`, which the
    /// guest driver exposes): WebGL 2 renders to both.
    pub const RGB8: u32 = 0x8051;
    pub const RGBA8: u32 = 0x8058;
    /// `GL_RGBA16F_EXT` (`GL_EXT_color_buffer_half_float`, stream version
    /// 21): WebGL 2 renders to it with `EXT_color_buffer_float`, one of
    /// `REQUIRED_EXTENSIONS`. The extension's `GL_RGB16F_EXT` never reaches
    /// the executor: WebGL 2 cannot render to it, so the guest driver
    /// stores it as RGBA16F and calls every framebuffer with it
    /// unsupported.
    pub const RGBA16F: u32 = 0x881A;
    /// `GL_R8_EXT` and `GL_RG8_EXT` (`GL_EXT_texture_rg`), and with
    /// `GL_EXT_color_buffer_half_float` `GL_R16F_EXT` and `GL_RG16F_EXT`
    /// (stream version 22). WebGL 2 renders to the first two, and to the
    /// float ones with `EXT_color_buffer_float`.
    pub const R8: u32 = 0x8229;
    pub const RG8: u32 = 0x822B;
    pub const R16F: u32 = 0x822D;
    pub const RG16F: u32 = 0x822F;
    /// Table 4.5's renderbuffer internal formats, then the two of
    /// `GL_OES_rgb8_rgba8`, RGBA16F, and the four of `GL_EXT_texture_rg`;
    /// WebGL 2 accepts all twelve for `renderbufferStorage`.
    pub const RENDERBUFFER_FORMATS: [u32; 12] =
        [RGBA4, RGB5_A1, RGB565, DEPTH_COMPONENT16, STENCIL_INDEX8, RGB8, RGBA8, RGBA16F, R8, RG8, R16F, RG16F];

    /// Whether a renderbuffer format is floating point.
    pub const fn is_float(format: u32) -> bool {
        matches!(format, RGBA16F | R16F | RG16F)
    }

    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
    pub const STENCIL_ATTACHMENT: u32 = 0x8D20;
    /// The three attachment points of a GLES 2.0 framebuffer object, in the
    /// order the executor's attachment table keeps them.
    pub const ATTACHMENTS: [u32; 3] = [COLOR_ATTACHMENT0, DEPTH_ATTACHMENT, STENCIL_ATTACHMENT];

    /// The index of `attachment` in `ATTACHMENTS`.
    pub fn attachment_index(attachment: u32) -> Option<usize> {
        ATTACHMENTS.iter().position(|&a| a == attachment)
    }

    /// The most renderbuffers one context may hold in the executor at once,
    /// as for textures (`tex::MAX_TEXTURES`).
    pub const MAX_RENDERBUFFERS: usize = 16384;
    /// The most framebuffer objects one context may hold in the executor.
    pub const MAX_FRAMEBUFFERS: usize = 16384;
}

/// Generic vertex attribute arrays as the stream carries them (GLES 2.0.25
/// §2.7-2.8, as WebGL 2 accepts them). Every value is the OpenGL ES 2.0
/// enumerant, which WebGL 2 shares.
///
/// WHY here: the guest driver lowers every GLES 2.0 array WebGL 2 refuses
/// (client memory, `GL_FIXED`, a stride past `MAX_STRIDE`, an offset or
/// stride that is not a multiple of the type's size) before it encodes one,
/// and the executor refuses any such record, so both read one definition.
pub mod vtx {
    pub const BYTE: u32 = 0x1400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const FLOAT: u32 = 0x1406;
    /// GLES 2.0's 16.16 fixed-point type, which WebGL does not support
    /// (WebGL 1.0, "Fixed point support"): never on the wire.
    pub const FIXED: u32 = 0x140C;
    /// The types an `AttribPointer` may name: §2.8's, without `FIXED`.
    pub const TYPES: [u32; 5] = [BYTE, UNSIGNED_BYTE, SHORT, UNSIGNED_SHORT, FLOAT];
    /// WebGL's largest stride (WebGL 1.0, "Vertex Attribute Data Stride");
    /// GLES 2.0 has no limit.
    pub const MAX_STRIDE: i32 = 255;
    /// The generic attributes, `GL_MAX_VERTEX_ATTRIBS`.
    pub const MAX_ATTRIBS: u32 = super::limits::MAX_VERTEX_ATTRIBS as u32;

    /// Bytes per component of one of `TYPES`, `None` for any other type.
    pub fn type_size(type_: u32) -> Option<u32> {
        match type_ {
            BYTE | UNSIGNED_BYTE => Some(1),
            SHORT | UNSIGNED_SHORT => Some(2),
            FLOAT => Some(4),
            _ => None,
        }
    }
}

/// Uniform uploads as the stream carries them (`UniformData`).
///
/// WHY here: the guest driver encodes each upload and the executor checks
/// it before a backend sees it, so both read one definition of the types
/// and of when values travel inline.
pub mod uni {
    use super::prog;

    /// `UniformData.src` for values inline in the record.
    pub const INLINE: u32 = u32::MAX;
    /// The most value words a record carries inline: one `mat4`, or four
    /// `vec4`s.
    pub const MAX_INLINE: u32 = 16;

    // The GL type enums (GLES 2.0.25 Table 2.9), which WebGL 2 shares.
    pub const FLOAT: u32 = 0x1406;
    pub const FLOAT_VEC2: u32 = 0x8B50;
    pub const FLOAT_VEC3: u32 = 0x8B51;
    pub const FLOAT_VEC4: u32 = 0x8B52;
    pub const INT: u32 = 0x1404;
    pub const INT_VEC2: u32 = 0x8B53;
    pub const INT_VEC3: u32 = 0x8B54;
    pub const INT_VEC4: u32 = 0x8B55;
    pub const BOOL: u32 = 0x8B56;
    pub const BOOL_VEC2: u32 = 0x8B57;
    pub const BOOL_VEC3: u32 = 0x8B58;
    pub const BOOL_VEC4: u32 = 0x8B59;
    pub const FLOAT_MAT2: u32 = 0x8B5A;
    pub const FLOAT_MAT3: u32 = 0x8B5B;
    pub const FLOAT_MAT4: u32 = 0x8B5C;
    pub const SAMPLER_2D: u32 = 0x8B5E;
    pub const SAMPLER_CUBE: u32 = 0x8B60;

    /// Every type a GLES 2.0 uniform has, with its value words per element.
    pub const TYPES: [(u32, u32); 17] = [
        (FLOAT, 1), (FLOAT_VEC2, 2), (FLOAT_VEC3, 3), (FLOAT_VEC4, 4),
        (INT, 1), (INT_VEC2, 2), (INT_VEC3, 3), (INT_VEC4, 4),
        (BOOL, 1), (BOOL_VEC2, 2), (BOOL_VEC3, 3), (BOOL_VEC4, 4),
        (FLOAT_MAT2, 4), (FLOAT_MAT3, 9), (FLOAT_MAT4, 16),
        (SAMPLER_2D, 1), (SAMPLER_CUBE, 1),
    ];

    /// The value words of one element of `ty`, `None` for no uniform type.
    pub fn components(ty: u32) -> Option<u32> {
        TYPES.iter().find(|&&(t, _)| t == ty).map(|&(_, n)| n)
    }

    /// The value words of `count` elements of `ty`: `None` for no uniform
    /// type, or a count outside `1..=prog::MAX_UNIFORM_LOCATIONS` (each
    /// element has a location).
    pub fn values(ty: u32, count: u32) -> Option<u32> {
        if count == 0 || count > prog::MAX_UNIFORM_LOCATIONS {
            return None;
        }
        Some(components(ty)? * count)
    }
}

/// GLSL programs as the stream carries them: the limits, and the
/// interface table `ProgramCreate` names.
///
/// WHY here: the guest driver writes each table and the executor parses
/// and checks it before a backend sees a name, so both read one
/// definition.
/// What draws read beyond the vertex arrays and the program (version 14):
/// the enumerants and bounds of `DrawState` and `TextureBind`, and the one
/// definition of the GLES 2.0 blend factors WebGL 2 refuses
/// (`constant_blend_conflict`, version 16), which the executor refuses and
/// the guest driver lowers (slice 4b ruling F12).
pub mod draw {
    /// The words of `DrawState`.
    pub const STATE_WORDS: usize = 31;

    pub const FLAG_BLEND: u32 = 1 << 0;
    pub const FLAG_DEPTH_TEST: u32 = 1 << 1;
    pub const FLAG_STENCIL_TEST: u32 = 1 << 2;
    pub const FLAG_CULL_FACE: u32 = 1 << 3;
    pub const FLAG_POLYGON_OFFSET_FILL: u32 = 1 << 4;
    pub const FLAG_SAMPLE_ALPHA_TO_COVERAGE: u32 = 1 << 5;
    pub const FLAG_SAMPLE_COVERAGE: u32 = 1 << 6;
    pub const FLAG_SAMPLE_COVERAGE_INVERT: u32 = 1 << 7;
    pub const FLAGS_KNOWN: u32 = (1 << 8) - 1;

    pub const ZERO: u32 = 0;
    pub const ONE: u32 = 1;
    pub const SRC_COLOR: u32 = 0x0300;
    pub const ONE_MINUS_SRC_COLOR: u32 = 0x0301;
    pub const SRC_ALPHA: u32 = 0x0302;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
    pub const DST_ALPHA: u32 = 0x0304;
    pub const ONE_MINUS_DST_ALPHA: u32 = 0x0305;
    pub const DST_COLOR: u32 = 0x0306;
    pub const ONE_MINUS_DST_COLOR: u32 = 0x0307;
    pub const SRC_ALPHA_SATURATE: u32 = 0x0308;
    pub const CONSTANT_COLOR: u32 = 0x8001;
    pub const ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
    pub const CONSTANT_ALPHA: u32 = 0x8003;
    pub const ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;
    /// GLES 2.0.25 Table 4.2; `SRC_ALPHA_SATURATE` is a source factor only.
    pub const BLEND_FACTORS: [u32; 14] = [
        ZERO, ONE, SRC_COLOR, ONE_MINUS_SRC_COLOR, DST_COLOR, ONE_MINUS_DST_COLOR, SRC_ALPHA,
        ONE_MINUS_SRC_ALPHA, DST_ALPHA, ONE_MINUS_DST_ALPHA, CONSTANT_COLOR, ONE_MINUS_CONSTANT_COLOR,
        CONSTANT_ALPHA, ONE_MINUS_CONSTANT_ALPHA,
    ];
    pub const FUNC_ADD: u32 = 0x8006;
    pub const FUNC_SUBTRACT: u32 = 0x800A;
    pub const FUNC_REVERSE_SUBTRACT: u32 = 0x800B;
    pub const BLEND_EQUATIONS: [u32; 3] = [FUNC_ADD, FUNC_SUBTRACT, FUNC_REVERSE_SUBTRACT];
    pub const NEVER: u32 = 0x0200;
    pub const LESS: u32 = 0x0201;
    pub const ALWAYS: u32 = 0x0207;
    /// §4.1.4, §4.1.5: NEVER through ALWAYS.
    pub const COMPARE_FUNCS: core::ops::RangeInclusive<u32> = NEVER..=ALWAYS;
    pub const KEEP: u32 = 0x1E00;
    pub const STENCIL_OPS: [u32; 8] = [KEEP, ZERO, 0x1E01, 0x1E02, 0x1E03, 0x150A, 0x8507, 0x8508];
    pub const FRONT: u32 = 0x0404;
    pub const BACK: u32 = 0x0405;
    pub const FRONT_AND_BACK: u32 = 0x0408;
    pub const CW: u32 = 0x0900;
    pub const CCW: u32 = 0x0901;

    /// GLES 2.0.25 §2.6.1's primitive modes, POINTS (0) to TRIANGLE_FAN (6).
    pub const MODES: core::ops::RangeInclusive<u32> = 0..=6;
    pub const TRIANGLES: u32 = 4;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const UNSIGNED_INT: u32 = 0x1405;
    /// §2.8's index types an application may draw with (`UNSIGNED_INT`
    /// needs `GL_OES_element_index_uint`, which the driver does not
    /// expose).
    pub const INDEX_TYPES: [u32; 2] = [UNSIGNED_BYTE, UNSIGNED_SHORT];
    /// The largest `first + count` of a draw, and `count` of an indexed
    /// one: WebGL takes them as `GLint` and `GLsizei`.
    pub const MAX_VERTICES: u32 = i32::MAX as u32;

    /// The bytes of one index of `type_`, a type a `DrawIndexed` may
    /// carry: `INDEX_TYPES`, and `UNSIGNED_INT`, which the driver sends
    /// only for indices it widened (WebGL 2 always restarts primitives at
    /// the type's largest index, which GLES 2.0 draws as a vertex).
    pub const fn index_size(type_: u32) -> Option<u32> {
        match type_ {
            UNSIGNED_BYTE => Some(1),
            UNSIGNED_SHORT => Some(2),
            UNSIGNED_INT => Some(4),
            _ => None,
        }
    }

    /// One past the largest texture unit (`GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`).
    pub const UNITS: u32 = super::limits::MAX_COMBINED_TEXTURE_IMAGE_UNITS as u32;

    const fn is_color(f: u32) -> bool {
        f == CONSTANT_COLOR || f == ONE_MINUS_CONSTANT_COLOR
    }

    const fn is_alpha(f: u32) -> bool {
        f == CONSTANT_ALPHA || f == ONE_MINUS_CONSTANT_ALPHA
    }

    /// Whether `func` (source RGB, destination RGB, source alpha,
    /// destination alpha) is a pair WebGL 2 refuses: a source and
    /// destination RGB factor of which one is of the constant-color family
    /// (`CONSTANT_COLOR`, `ONE_MINUS_CONSTANT_COLOR`) and the other of the
    /// constant-alpha family (`CONSTANT_ALPHA`, `ONE_MINUS_CONSTANT_ALPHA`).
    /// WebGL 1.0 §6.13 makes `blendFuncSeparate` refuse it with
    /// `INVALID_OPERATION` whether blending is on or not, and WebGL 2
    /// keeps the rule; it names the RGB pair only, so the alpha factors
    /// may mix the families. GLES 2.0 allows it (§4.1.8).
    ///
    /// The executor refuses such a `DrawState` (`EINVAL`). The guest
    /// driver never sends one: in a conflict the source RGB factor is a
    /// constant, and it multiplies the fragment shader's output by it and
    /// sends `ONE` (slice 4b ruling F12).
    pub const fn constant_blend_conflict(func: [u32; 4]) -> bool {
        let [src, dst, _, _] = func;
        (is_color(src) && is_alpha(dst)) || (is_alpha(src) && is_color(dst))
    }
}

pub mod prog {
    use super::{u32_at, uni, vtx};

    /// The most programs one context may hold in the executor at once: far
    /// above what GLES 2 programs link, and a bound on the objects one
    /// context can make the backend create. The executor faults a stream
    /// that exceeds it; the guest driver answers `GL_OUT_OF_MEMORY` first.
    pub const MAX_PROGRAMS: usize = 4096;
    /// The longest attribute or uniform name WebGL 2 takes, in bytes
    /// (WebGL 2.0, "Maximum Uniform and Attribute Location Lengths").
    pub const MAX_NAME: usize = 1024;
    /// One past the largest uniform location a table may name.
    pub const MAX_UNIFORM_LOCATIONS: u32 = 4096;
    /// The largest interface table, in bytes: the executor copies it into
    /// its own memory to check it.
    pub const MAX_INTERFACE_BYTES: usize = 1 << 20;
    /// The most interface table bytes one stream's `ProgramCreate`
    /// records may name together. The executor keeps a copy of each table
    /// until the stream has run, so the bound is per stream: many records
    /// naming one large entry would otherwise fill executor memory. The
    /// guest driver submits what is queued before a `ProgramCreate` that
    /// would pass it; the executor faults a stream that does (`EINVAL`).
    pub const MAX_STREAM_INTERFACE_BYTES: usize = MAX_INTERFACE_BYTES;

    /// A program's interface table, `ProgramCreate.interface`: what the
    /// executor binds and looks up by name. Layout, all little-endian:
    ///
    /// ```text
    /// attributes x { location: u32, name: u32 }              by increasing location
    /// uniforms   x { location: u32, name: u32, type_: u32 }  by increasing location
    /// names: NUL-terminated strings
    /// ```
    ///
    /// Each `name` is the byte offset of its string from the table's start,
    /// past the entries. A uniform's `type_` is one of `uni::TYPES`, the
    /// GL type of the element at that location: the executor refuses an
    /// upload of another type before anything runs (version 13). A name has 1 to `MAX_NAME` bytes of `[A-Za-z0-9_.[]]`,
    /// the bytes of a GLSL identifier or uniform path. An attribute location
    /// is a generic attribute (below `vtx::MAX_ATTRIBS`), which the program
    /// binds before linking; a uniform location is the guest driver's
    /// (below `MAX_UNIFORM_LOCATIONS`), which the executor resolves once.
    /// A table with no pairs is one NUL byte, so its entry is not empty.
    #[derive(Clone, Copy, Debug)]
    pub struct Interface<'a> {
        bytes: &'a [u8],
        attributes: u32,
        uniforms: u32,
    }

    fn name_ok(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'[' | b']')
    }

    /// The bytes a table of these entries takes, `None` if a name is
    /// empty, too long or holds a byte a table refuses.
    pub fn interface_len(attributes: &[(u32, &str)], uniforms: &[(u32, &str, u32)]) -> Option<usize> {
        let mut len = 8 * attributes.len() + 12 * uniforms.len();
        let names = attributes.iter().map(|&(_, n)| n).chain(uniforms.iter().map(|&(_, n, _)| n));
        for name in names {
            if name.is_empty() || name.len() > MAX_NAME || !name.bytes().all(name_ok) {
                return None;
            }
            len += name.len() + 1;
        }
        Some(len.max(1))
    }

    /// Writes the table of these entries into `out`, which holds exactly
    /// `interface_len` bytes.
    pub fn write_interface(out: &mut [u8], attributes: &[(u32, &str)], uniforms: &[(u32, &str, u32)]) {
        let mut at = 8 * attributes.len() + 12 * uniforms.len();
        let mut name = |out: &mut [u8], entry: usize, location: u32, text: &str| {
            out[entry..entry + 4].copy_from_slice(&location.to_le_bytes());
            out[entry + 4..entry + 8].copy_from_slice(&(at as u32).to_le_bytes());
            out[at..at + text.len()].copy_from_slice(text.as_bytes());
            out[at + text.len()] = 0;
            at += text.len() + 1;
        };
        for (i, &(location, text)) in attributes.iter().enumerate() {
            name(out, 8 * i, location, text);
        }
        for (i, &(location, text, type_)) in uniforms.iter().enumerate() {
            let entry = 8 * attributes.len() + 12 * i;
            name(out, entry, location, text);
            out[entry + 8..entry + 12].copy_from_slice(&type_.to_le_bytes());
        }
        if at == 0 {
            out[0] = 0;
        }
    }

    impl<'a> Interface<'a> {
        /// The table in `bytes` with `attributes` and `uniforms` pairs, or
        /// `None` unless every pair and name follows the layout.
        pub fn parse(bytes: &'a [u8], attributes: u32, uniforms: u32) -> Option<Interface<'a>> {
            if attributes > vtx::MAX_ATTRIBS || uniforms > MAX_UNIFORM_LOCATIONS || bytes.len() > MAX_INTERFACE_BYTES {
                return None;
            }
            let entries = 8 * attributes as usize + 12 * uniforms as usize;
            if bytes.len() < entries.max(1) {
                return None;
            }
            let table = Interface { bytes, attributes, uniforms };
            for (uniform, count, limit) in [(false, attributes, vtx::MAX_ATTRIBS), (true, uniforms, MAX_UNIFORM_LOCATIONS)] {
                let mut previous = None;
                for i in 0..count {
                    let entry = table.entry(uniform, i);
                    let location = u32_at(bytes, entry);
                    if location >= limit || previous.is_some_and(|p| location <= p) {
                        return None;
                    }
                    if uniform && uni::components(u32_at(bytes, entry + 8)).is_none() {
                        return None;
                    }
                    previous = Some(location);
                    let at = u32_at(bytes, entry + 4) as usize;
                    let rest = bytes.get(at..).filter(|_| at >= entries)?;
                    let len = rest.iter().position(|&b| b == 0)?;
                    if len == 0 || len > MAX_NAME || !rest[..len].iter().all(|&b| name_ok(b)) {
                        return None;
                    }
                }
            }
            Some(table)
        }

        /// The byte offset of attribute or uniform entry `i`.
        fn entry(&self, uniform: bool, i: u32) -> usize {
            if uniform { 8 * self.attributes as usize + 12 * i as usize } else { 8 * i as usize }
        }

        fn name(&self, entry: usize) -> (u32, &'a str) {
            let location = u32_at(self.bytes, entry);
            let rest = &self.bytes[u32_at(self.bytes, entry + 4) as usize..];
            let len = rest.iter().position(|&b| b == 0).expect("parse found the NUL");
            (location, core::str::from_utf8(&rest[..len]).expect("parse checked the bytes are ASCII"))
        }

        /// The attributes' (location, name) pairs, in table order.
        pub fn attributes(&self) -> impl Iterator<Item = (u32, &'a str)> + '_ {
            (0..self.attributes).map(|i| self.name(self.entry(false, i)))
        }

        /// The uniforms' (location, name, type) entries, in table order.
        pub fn uniforms(&self) -> impl Iterator<Item = (u32, &'a str, u32)> + '_ {
            (0..self.uniforms).map(|i| {
                let entry = self.entry(true, i);
                let (location, name) = self.name(entry);
                (location, name, u32_at(self.bytes, entry + 8))
            })
        }
    }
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
        at_least(GL_MAX_VERTEX_UNIFORM_VECTORS, 0, MAX_VERTEX_UNIFORM_VECTORS + RESERVED_VERTEX_UNIFORM_VECTORS),
        at_least(GL_MAX_VARYING_VECTORS, 0, MAX_VARYING_VECTORS),
        at_least(GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS, 0, MAX_COMBINED_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS, 0, MAX_VERTEX_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_TEXTURE_IMAGE_UNITS, 0, MAX_TEXTURE_IMAGE_UNITS),
        at_least(GL_MAX_FRAGMENT_UNIFORM_VECTORS, 0, MAX_FRAGMENT_UNIFORM_VECTORS + RESERVED_FRAGMENT_UNIFORM_VECTORS),
    ]
};

/// The WebGL 2 extensions a renderer must expose, as it must meet
/// `REQUIRED_LIMITS`, so the guest driver can advertise fixed extensions
/// (stream version 21): `EXT_color_buffer_float` makes RGBA16F
/// color-renderable and readable as floats, which
/// `GL_EXT_color_buffer_half_float` needs. Every engine Kandelo supports
/// exposes it on WebGL 2. The executor enables each before its first
/// context, and refuses contexts on a renderer that lacks one.
pub const REQUIRED_EXTENSIONS: &[&str] = &["EXT_color_buffer_float"];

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
    /// Create texture `texture` of `target` (`tex::TEXTURE_2D` or
    /// `tex::TEXTURE_CUBE_MAP`), with no images and the initial parameters.
    TextureCreate = 9,
    TextureDestroy = 10,
    /// Specify image `level` of `face` with `internalformat` (= `format`),
    /// from entry `buffer` of the buffer table in tight rows, or with
    /// unspecified contents for `tex::NO_BUFFER`.
    TextureImage = 11,
    /// Replace a `width`x`height` region at `x, y` of an image, from entry
    /// `buffer` in tight rows.
    TextureSubImage = 12,
    /// Specify an image from the bound surface's color buffer.
    TextureCopy = 13,
    /// Replace a region of an image from the bound surface's color buffer.
    TextureCopySub = 14,
    /// Set one of `tex::PARAMS`.
    TextureParam = 15,
    /// Derive levels 1.. of a texture from level 0.
    GenerateMipmap = 16,
    /// Create buffer `buffer` with an empty store.
    BufferCreate = 17,
    BufferDestroy = 18,
    /// Replace a buffer's store with `size` bytes and `usage`, from entry
    /// `src` of the buffer table, or zero-filled for `buf::NO_SOURCE`.
    BufferData = 19,
    /// Replace `size` bytes at `offset` of a buffer's store from entry
    /// `src`.
    BufferSubData = 20,
    /// Create renderbuffer `renderbuffer` with no storage.
    RenderbufferCreate = 21,
    RenderbufferDestroy = 22,
    /// Give a renderbuffer `width`x`height` storage of one of
    /// `fb::RENDERBUFFER_FORMATS`, with undefined contents.
    RenderbufferStorage = 23,
    /// Create framebuffer object `framebuffer` with nothing attached.
    FramebufferCreate = 24,
    FramebufferDestroy = 25,
    /// Attach a renderbuffer, a texture image (level 0 of `target`, a 2D
    /// texture or a cube face), or nothing (`fb::NONE`) to one attachment
    /// point of a framebuffer object.
    FramebufferAttach = 26,
    /// Make a framebuffer object the target of clears, reads and copies; 0
    /// makes the bound surface the target again.
    FramebufferBind = 27,
    /// Make generic attribute `index`'s array read `size` components of
    /// `type_` (one of `vtx::TYPES`) from buffer `buffer`, starting at
    /// `offset`, every `stride` bytes (0: tightly packed).
    AttribPointer = 28,
    /// Enable or disable generic attribute `index`'s array.
    AttribEnable = 29,
    /// Set generic attribute `index`'s current value, which a draw reads
    /// while its array is disabled.
    AttribCurrent = 30,
    /// Copy `size` bytes at `offset` of a buffer's store into entry `dst`
    /// of the buffer table, a WRITE buffer.
    BufferRead = 31,
    /// Compile and link program `program` from GLSL ES 3.00 sources in
    /// entries `vertex` and `fragment` (UTF-8, the whole entry), binding
    /// and resolving the names of the `prog::Interface` in entry
    /// `interface`.
    ProgramCreate = 32,
    ProgramDestroy = 33,
    /// Make `program` the context's program for later draws; 0: none.
    ProgramUse = 34,
    /// Set `count` elements of one uniform of `program`, from the guest
    /// driver's `location`, to values of `type_` (one of `uni::TYPES`):
    /// inline (`src` = `uni::INLINE`) when `uni::values` is at most
    /// `uni::MAX_INLINE`, else from entry `src`.
    UniformData = 35,
    /// Set the context's draw-time state (`DrawState`).
    DrawState = 36,
    /// Make texture unit `unit` sample `texture` (of `target`) in later
    /// draws; texture 0: the unit samples (0, 0, 0, 1), as an incomplete
    /// texture does (GLES 2.0.25 §3.8.2).
    TextureBind = 37,
    /// Draw `count` vertices from `first` as primitives of `mode` (one of
    /// `draw::MODES`).
    Draw = 38,
    /// Draw `count` vertices named by indices of `type_` (one of
    /// `draw::INDEX_TYPES`) at `offset` of buffer `buffer`'s store.
    DrawIndexed = 39,
    /// Create window surface `surface` (a nonzero name, as for
    /// `SurfaceCreate`) whose depth and stencil buffers, of `depth_bits`
    /// and `stencil_bits` (one of `SURFACE_DEPTH_STENCIL`), are device
    /// storage keyed by (the BO of entry `anchor`, the bits), at that BO's
    /// size. The entry is a READ BO entry; the surface has no color buffer
    /// until a `SurfaceColor`.
    SurfaceBo = 40,
    /// Make the BO of entry `buffer`, a WRITE BO entry of the anchor's
    /// size, the color buffer of window surface `surface` until its next
    /// `SurfaceColor`: draws, clears and reads with the surface bound go
    /// straight to it.
    SurfaceColor = 41,
    /// Make 2D texture `texture` a sibling of the BO of entry `buffer`: its
    /// level 0 is the BO's storage (`GL_OES_EGL_image`).
    TextureFromBo = 42,
    /// Make renderbuffer `renderbuffer` a sibling of the BO of entry
    /// `buffer`.
    RenderbufferFromBo = 43,
    /// Make an object's image the storage of new image `image` (stream
    /// version 19, `ImageCreate`).
    ImageCreate = 44,
    /// Drop image `image` from the context's table.
    ImageRelease = 45,
    /// Offer image `image` to context `to`.
    ImageExport = 46,
    /// Take context `from`'s offer of its image `source` as image `image`.
    ImageImport = 47,
    /// Make 2D texture `texture` a sibling of image `image`.
    TextureFromImage = 48,
    /// Make renderbuffer `renderbuffer` a sibling of image `image`.
    RenderbufferFromImage = 49,
    /// Give image source `texture` fresh storage with its parameters.
    TextureOrphan = 50,
    /// Copy one image of the texture `TextureOrphan` just gave fresh
    /// storage from its old storage.
    TextureKeep = 51,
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
            9 => Some(Op::TextureCreate),
            10 => Some(Op::TextureDestroy),
            11 => Some(Op::TextureImage),
            12 => Some(Op::TextureSubImage),
            13 => Some(Op::TextureCopy),
            14 => Some(Op::TextureCopySub),
            15 => Some(Op::TextureParam),
            16 => Some(Op::GenerateMipmap),
            17 => Some(Op::BufferCreate),
            18 => Some(Op::BufferDestroy),
            19 => Some(Op::BufferData),
            20 => Some(Op::BufferSubData),
            21 => Some(Op::RenderbufferCreate),
            22 => Some(Op::RenderbufferDestroy),
            23 => Some(Op::RenderbufferStorage),
            24 => Some(Op::FramebufferCreate),
            25 => Some(Op::FramebufferDestroy),
            26 => Some(Op::FramebufferAttach),
            27 => Some(Op::FramebufferBind),
            28 => Some(Op::AttribPointer),
            29 => Some(Op::AttribEnable),
            30 => Some(Op::AttribCurrent),
            31 => Some(Op::BufferRead),
            32 => Some(Op::ProgramCreate),
            33 => Some(Op::ProgramDestroy),
            34 => Some(Op::ProgramUse),
            35 => Some(Op::UniformData),
            36 => Some(Op::DrawState),
            37 => Some(Op::TextureBind),
            38 => Some(Op::Draw),
            39 => Some(Op::DrawIndexed),
            40 => Some(Op::SurfaceBo),
            41 => Some(Op::SurfaceColor),
            42 => Some(Op::TextureFromBo),
            43 => Some(Op::RenderbufferFromBo),
            44 => Some(Op::ImageCreate),
            45 => Some(Op::ImageRelease),
            46 => Some(Op::ImageExport),
            47 => Some(Op::ImageImport),
            48 => Some(Op::TextureFromImage),
            49 => Some(Op::RenderbufferFromImage),
            50 => Some(Op::TextureOrphan),
            51 => Some(Op::TextureKeep),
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
            Op::TextureCreate => TEXTURE_CREATE_PAYLOAD_SIZE,
            Op::TextureDestroy => TEXTURE_DESTROY_PAYLOAD_SIZE,
            Op::TextureImage => TEXTURE_IMAGE_PAYLOAD_SIZE,
            Op::TextureSubImage => TEXTURE_SUB_IMAGE_PAYLOAD_SIZE,
            Op::TextureCopy => TEXTURE_COPY_PAYLOAD_SIZE,
            Op::TextureCopySub => TEXTURE_COPY_SUB_PAYLOAD_SIZE,
            Op::TextureParam => TEXTURE_PARAM_PAYLOAD_SIZE,
            Op::GenerateMipmap => GENERATE_MIPMAP_PAYLOAD_SIZE,
            Op::BufferCreate => BUFFER_CREATE_PAYLOAD_SIZE,
            Op::BufferDestroy => BUFFER_DESTROY_PAYLOAD_SIZE,
            Op::BufferData => BUFFER_DATA_PAYLOAD_SIZE,
            Op::BufferSubData => BUFFER_SUB_DATA_PAYLOAD_SIZE,
            Op::RenderbufferCreate => RENDERBUFFER_CREATE_PAYLOAD_SIZE,
            Op::RenderbufferDestroy => RENDERBUFFER_DESTROY_PAYLOAD_SIZE,
            Op::RenderbufferStorage => RENDERBUFFER_STORAGE_PAYLOAD_SIZE,
            Op::FramebufferCreate => FRAMEBUFFER_CREATE_PAYLOAD_SIZE,
            Op::FramebufferDestroy => FRAMEBUFFER_DESTROY_PAYLOAD_SIZE,
            Op::FramebufferAttach => FRAMEBUFFER_ATTACH_PAYLOAD_SIZE,
            Op::FramebufferBind => FRAMEBUFFER_BIND_PAYLOAD_SIZE,
            Op::AttribPointer => ATTRIB_POINTER_PAYLOAD_SIZE,
            Op::AttribEnable => ATTRIB_ENABLE_PAYLOAD_SIZE,
            Op::AttribCurrent => ATTRIB_CURRENT_PAYLOAD_SIZE,
            Op::BufferRead => BUFFER_READ_PAYLOAD_SIZE,
            Op::ProgramCreate => PROGRAM_CREATE_PAYLOAD_SIZE,
            Op::ProgramDestroy => PROGRAM_DESTROY_PAYLOAD_SIZE,
            Op::ProgramUse => PROGRAM_USE_PAYLOAD_SIZE,
            Op::UniformData => UNIFORM_DATA_PAYLOAD_SIZE,
            Op::DrawState => DRAW_STATE_PAYLOAD_SIZE,
            Op::TextureBind => TEXTURE_BIND_PAYLOAD_SIZE,
            Op::Draw => DRAW_PAYLOAD_SIZE,
            Op::DrawIndexed => DRAW_INDEXED_PAYLOAD_SIZE,
            Op::SurfaceBo => SURFACE_BO_PAYLOAD_SIZE,
            Op::SurfaceColor => SURFACE_COLOR_PAYLOAD_SIZE,
            Op::TextureFromBo => TEXTURE_FROM_BO_PAYLOAD_SIZE,
            Op::RenderbufferFromBo => RENDERBUFFER_FROM_BO_PAYLOAD_SIZE,
            Op::ImageCreate => IMAGE_CREATE_PAYLOAD_SIZE,
            Op::ImageRelease => IMAGE_RELEASE_PAYLOAD_SIZE,
            Op::ImageExport => IMAGE_EXPORT_PAYLOAD_SIZE,
            Op::ImageImport => IMAGE_IMPORT_PAYLOAD_SIZE,
            Op::TextureFromImage => TEXTURE_FROM_IMAGE_PAYLOAD_SIZE,
            Op::RenderbufferFromImage => RENDERBUFFER_FROM_IMAGE_PAYLOAD_SIZE,
            Op::TextureOrphan => TEXTURE_ORPHAN_PAYLOAD_SIZE,
            Op::TextureKeep => TEXTURE_KEEP_PAYLOAD_SIZE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Viewport { x: i32, y: i32, w: i32, h: i32 },
    ClearColor { r: f32, g: f32, b: f32, a: f32 },
    Clear { mask: u32 },
    /// `type_` is `tex::UNSIGNED_BYTE` (RGBA bytes, 4 per pixel, from a
    /// fixed-point color buffer) or `tex::FLOAT` (RGBA floats, 16 per
    /// pixel, from a floating-point one).
    ReadPixels { x: i32, y: i32, w: i32, h: i32, type_: u32, buffer: u32 },
    /// `format` is `SURFACE_RGBA8` or `SURFACE_RGB8` (byte 14).
    SurfaceCreate { surface: u32, width: u32, height: u32, depth_bits: u8, stencil_bits: u8, format: u8 },
    SurfaceDestroy { surface: u32 },
    SurfaceBind { surface: u32 },
    SetState(StateBlock),
    TextureCreate { texture: u32, target: u32 },
    TextureDestroy { texture: u32 },
    TextureImage(TextureImage),
    TextureSubImage(TextureSubImage),
    TextureCopy(TextureCopy),
    TextureCopySub(TextureCopySub),
    TextureParam { texture: u32, pname: u32, value: u32 },
    GenerateMipmap { texture: u32 },
    BufferCreate { buffer: u32 },
    BufferDestroy { buffer: u32 },
    /// Five words in this order; `target` is one of `buf::TARGETS`.
    BufferData { buffer: u32, size: u32, usage: u32, src: u32, target: u32, src_offset: u32 },
    /// Four words in this order.
    BufferSubData { buffer: u32, offset: u32, size: u32, src: u32, src_offset: u32 },
    RenderbufferCreate { renderbuffer: u32 },
    RenderbufferDestroy { renderbuffer: u32 },
    /// Four words in this order.
    RenderbufferStorage { renderbuffer: u32, internalformat: u32, width: i32, height: i32 },
    FramebufferCreate { framebuffer: u32 },
    FramebufferDestroy { framebuffer: u32 },
    FramebufferAttach(FramebufferAttach),
    FramebufferBind { framebuffer: u32 },
    AttribPointer(AttribPointer),
    /// Two words: `index`, then `enabled` as 0 or 1.
    AttribEnable { index: u32, enabled: bool },
    /// `index`, then the four components.
    AttribCurrent { index: u32, value: [f32; 4] },
    /// Four words in this order.
    BufferRead { buffer: u32, offset: u32, size: u32, dst: u32 },
    ProgramCreate(ProgramCreate),
    ProgramDestroy { program: u32 },
    ProgramUse { program: u32 },
    UniformData(UniformData),
    DrawState(DrawState),
    /// Three words in this order.
    TextureBind { unit: u32, target: u32, texture: u32 },
    /// Three words in this order.
    Draw { mode: u32, first: u32, count: u32 },
    /// Five words in this order.
    DrawIndexed { mode: u32, count: u32, type_: u32, buffer: u32, offset: u32 },
    /// Two words, then the two bit counts as bytes and two zero bytes.
    SurfaceBo { surface: u32, anchor: u32, depth_bits: u8, stencil_bits: u8 },
    /// Two words in this order.
    SurfaceColor { surface: u32, buffer: u32 },
    /// Two words in this order.
    TextureFromBo { texture: u32, buffer: u32 },
    /// Two words in this order.
    RenderbufferFromBo { renderbuffer: u32, buffer: u32 },
    /// Nine words in field order.
    ImageCreate(ImageCreate),
    /// One word.
    ImageRelease { image: u32 },
    /// Two words in this order.
    ImageExport { image: u32, to: u32 },
    /// Seven words in this order.
    ImageImport { image: u32, from: u32, source: u32, desc: ImageDesc },
    /// Two words in this order.
    TextureFromImage { texture: u32, image: u32 },
    /// Two words in this order.
    RenderbufferFromImage { renderbuffer: u32, image: u32 },
    /// One word.
    TextureOrphan { texture: u32 },
    /// Seven words in field order.
    TextureKeep(TextureKeep),
}

/// An image's storage as `ImageCreate` and `ImageImport` describe it: a
/// texture image's `tex::PIXEL_FORMATS` pair, or a renderbuffer format of
/// `fb::RENDERBUFFER_FORMATS` with `type_` 0, at `width` x `height`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDesc {
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub type_: u32,
}

/// `ImageCreate`'s payload (stream version 19): `object`'s image becomes
/// the storage of image `image`. `kind` is `img::TEXTURE`, with `face`
/// `tex::TEXTURE_2D` or a cube face of the texture's target and `level`
/// its mipmap level, or `img::RENDERBUFFER`, with `face` and `level` 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageCreate {
    pub image: u32,
    pub kind: u32,
    pub object: u32,
    pub face: u32,
    pub level: i32,
    pub desc: ImageDesc,
}

/// `TextureKeep`'s payload: copy image (`face`, `level`), of `desc`'s size
/// and format, from the old storage `TextureOrphan` left `texture`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureKeep {
    pub texture: u32,
    pub face: u32,
    pub level: i32,
    pub desc: ImageDesc,
}

/// EGLImages of GL objects (stream version 19).
pub mod img {
    /// `ImageCreate.kind`: a texture's image.
    pub const TEXTURE: u32 = 1;
    /// `ImageCreate.kind`: a renderbuffer.
    pub const RENDERBUFFER: u32 = 2;
    /// The most images one context's table holds.
    pub const MAX_IMAGES: usize = 256;
    /// The most offers one context may have outstanding (`ImageExport`
    /// without the matching `ImageImport`): the offerer pays, so no
    /// context can fill another's.
    pub const MAX_OFFERS: usize = 64;

    use super::{ImageDesc, fb, tex};

    /// The texture pair an image's storage samples as: its own, or a color
    /// renderbuffer format's unsized equivalent (the texture a color
    /// renderbuffer's storage moves into); `None` for depth and stencil.
    /// The red, red-green and RGBA16F renderbuffers' pairs are
    /// `GL_EXT_texture_rg`'s and the half-float extensions' (stream
    /// version 23), which the executor stores sized
    /// (`tex::internal_format`), so the moved storage keeps its format.
    pub fn texture_pair(desc: &ImageDesc) -> Option<(u32, u32)> {
        if desc.type_ != 0 {
            return Some((desc.format, desc.type_));
        }
        match desc.format {
            fb::RGBA8 => Some((tex::RGBA, tex::UNSIGNED_BYTE)),
            fb::RGB8 => Some((tex::RGB, tex::UNSIGNED_BYTE)),
            fb::RGBA4 => Some((tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4)),
            fb::RGB5_A1 => Some((tex::RGBA, tex::UNSIGNED_SHORT_5_5_5_1)),
            fb::RGB565 => Some((tex::RGB, tex::UNSIGNED_SHORT_5_6_5)),
            fb::R8 => Some((tex::RED, tex::UNSIGNED_BYTE)),
            fb::RG8 => Some((tex::RG, tex::UNSIGNED_BYTE)),
            fb::R16F => Some((tex::RED, tex::HALF_FLOAT_OES)),
            fb::RG16F => Some((tex::RG, tex::HALF_FLOAT_OES)),
            fb::RGBA16F => Some((tex::RGBA, tex::HALF_FLOAT_OES)),
            _ => None,
        }
    }

    /// The renderbuffer format a renderbuffer sibling of the storage has,
    /// if it can be one: a renderbuffer's own, or a color-renderable
    /// texture pair's. Luminance and alpha are renderable at no attachment
    /// point, and neither is a half-float RGB, luminance or alpha image
    /// (`GL_EXT_color_buffer_half_float` names only RGBA, and with
    /// `GL_EXT_texture_rg` RED and RG, half-float textures renderable).
    pub fn renderbuffer_format(desc: &ImageDesc) -> Option<u32> {
        if desc.type_ == 0 {
            return Some(desc.format);
        }
        match (desc.format, desc.type_) {
            (tex::RGBA, tex::UNSIGNED_BYTE) => Some(fb::RGBA8),
            (tex::RGB, tex::UNSIGNED_BYTE) => Some(fb::RGB8),
            (tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4) => Some(fb::RGBA4),
            (tex::RGBA, tex::UNSIGNED_SHORT_5_5_5_1) => Some(fb::RGB5_A1),
            (tex::RGB, tex::UNSIGNED_SHORT_5_6_5) => Some(fb::RGB565),
            (tex::RED, tex::UNSIGNED_BYTE) => Some(fb::R8),
            (tex::RG, tex::UNSIGNED_BYTE) => Some(fb::RG8),
            (tex::RED, tex::HALF_FLOAT_OES) => Some(fb::R16F),
            (tex::RG, tex::HALF_FLOAT_OES) => Some(fb::RG16F),
            (tex::RGBA, tex::HALF_FLOAT_OES) => Some(fb::RGBA16F),
            _ => None,
        }
    }
}

/// `DrawState`'s payload: `draw::STATE_WORDS` little-endian words in field
/// order, arrays element by element, floats as their bits. `flags` holds
/// the `draw::FLAG_*` capabilities and no other bit. The stencil reference
/// and masks are one set for both faces, as WebGL requires (WebGL 1.0
/// §6.10, kept by WebGL 2): the guest driver lowers GLES's two sets to one
/// where they draw alike, and refuses the draw where they would not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawState {
    pub flags: u32,
    /// RGB, alpha.
    pub blend_equation: [u32; 2],
    /// Source RGB, destination RGB, source alpha, destination alpha: GLES
    /// enumerants WebGL takes as they are, never a
    /// `draw::constant_blend_conflict`.
    pub blend_func: [u32; 4],
    pub blend_color: [f32; 4],
    pub depth_func: u32,
    /// Near, far.
    pub depth_range: [f32; 2],
    pub stencil_ref: i32,
    pub stencil_value_mask: u32,
    pub stencil_writemask: u32,
    /// Front and back faces: func, fail, depth fail, depth pass.
    pub stencil_ops: [[u32; 4]; 2],
    pub cull_face: u32,
    pub front_face: u32,
    /// Factor, units.
    pub polygon_offset: [f32; 2],
    pub sample_coverage_value: f32,
    pub line_width: f32,
}

impl DrawState {
    /// A new context's: GLES 2.0's initial values (tables 6.5-6.11).
    pub const INITIAL: DrawState = DrawState {
        flags: 0,
        blend_equation: [draw::FUNC_ADD; 2],
        blend_func: [draw::ONE, draw::ZERO, draw::ONE, draw::ZERO],
        blend_color: [0.0; 4],
        depth_func: draw::LESS,
        depth_range: [0.0, 1.0],
        stencil_ref: 0,
        stencil_value_mask: u32::MAX,
        stencil_writemask: u32::MAX,
        stencil_ops: [[draw::ALWAYS, draw::KEEP, draw::KEEP, draw::KEEP]; 2],
        cull_face: draw::BACK,
        front_face: draw::CCW,
        polygon_offset: [0.0; 2],
        sample_coverage_value: 1.0,
        line_width: 1.0,
    };

    /// The payload's words, in wire order.
    pub fn to_words(&self) -> [u32; draw::STATE_WORDS] {
        let f = f32::to_bits;
        let [fr, bk] = self.stencil_ops;
        [
            self.flags,
            self.blend_equation[0], self.blend_equation[1],
            self.blend_func[0], self.blend_func[1], self.blend_func[2], self.blend_func[3],
            f(self.blend_color[0]), f(self.blend_color[1]), f(self.blend_color[2]), f(self.blend_color[3]),
            self.depth_func, f(self.depth_range[0]), f(self.depth_range[1]),
            self.stencil_ref as u32, self.stencil_value_mask, self.stencil_writemask,
            fr[0], fr[1], fr[2], fr[3], bk[0], bk[1], bk[2], bk[3],
            self.cull_face, self.front_face, f(self.polygon_offset[0]), f(self.polygon_offset[1]),
            f(self.sample_coverage_value), f(self.line_width),
        ]
    }

    fn from_words(p: &[u8]) -> DrawState {
        let w = |i: usize| u32_at(p, 4 * i);
        let f = |i: usize| f32_at(p, 4 * i);
        DrawState {
            flags: w(0),
            blend_equation: [w(1), w(2)],
            blend_func: [w(3), w(4), w(5), w(6)],
            blend_color: [f(7), f(8), f(9), f(10)],
            depth_func: w(11),
            depth_range: [f(12), f(13)],
            stencil_ref: w(14) as i32,
            stencil_value_mask: w(15),
            stencil_writemask: w(16),
            stencil_ops: [[w(17), w(18), w(19), w(20)], [w(21), w(22), w(23), w(24)]],
            cull_face: w(25),
            front_face: w(26),
            polygon_offset: [f(27), f(28)],
            sample_coverage_value: f(29),
            line_width: f(30),
        }
    }
}

/// `UniformData`'s payload: five words in this order, then `data`, then
/// `src_offset`. With `src` = `uni::INLINE` the values are `data`'s first
/// `uni::values` words, the rest zero, and `src_offset` is 0; otherwise
/// `data` is all zero and the values are the `4 * uni::values` bytes at
/// `src_offset` of entry `src`. Each value is a word: a
/// float's bits for float and matrix types (matrices column-major), else
/// an integer (a boolean is 0 or 1, a sampler its texture unit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniformData {
    pub program: u32,
    pub location: u32,
    pub count: u32,
    pub type_: u32,
    pub src: u32,
    pub data: [u32; uni::MAX_INLINE as usize],
    /// Stream version 20: where the values start in entry `src`.
    pub src_offset: u32,
}

/// `ProgramCreate`'s payload: six words in this order. `vertex`,
/// `fragment` and `interface` are buffer table indices; `attributes` and
/// `uniforms` count the interface table's pairs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramCreate {
    pub program: u32,
    pub vertex: u32,
    pub fragment: u32,
    pub interface: u32,
    pub attributes: u32,
    pub uniforms: u32,
}

/// `AttribPointer`'s payload: seven words in this order, `normalized` as 0
/// or 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttribPointer {
    pub index: u32,
    pub buffer: u32,
    pub size: i32,
    pub type_: u32,
    pub normalized: bool,
    pub stride: i32,
    pub offset: u32,
}

/// `FramebufferAttach`'s payload: six words in this order. `kind` is
/// `fb::RENDERBUFFER` (`name` a renderbuffer, `target` `fb::RENDERBUFFER`),
/// `fb::TEXTURE` (`name` a texture, `target` `tex::TEXTURE_2D` or a cube
/// face of it) or `fb::NONE` (`name` and `target` 0). `level` is 0: GLES
/// 2.0 attaches level 0 only (§4.4.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferAttach {
    pub framebuffer: u32,
    pub attachment: u32,
    pub kind: u32,
    pub name: u32,
    pub target: u32,
    pub level: i32,
}

/// `TextureImage`'s payload: ten little-endian words in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureImage {
    pub texture: u32,
    /// `tex::TEXTURE_2D` or a cube face.
    pub face: u32,
    pub level: i32,
    pub internalformat: u32,
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub type_: u32,
    /// A buffer table index, or `tex::NO_BUFFER`.
    pub buffer: u32,
    /// Stream version 20: where the tight rows start in entry `buffer`
    /// (0 with `tex::NO_BUFFER`).
    pub buffer_offset: u32,
}

/// `TextureSubImage`'s payload: eleven words in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureSubImage {
    pub texture: u32,
    pub face: u32,
    pub level: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub type_: u32,
    pub buffer: u32,
    /// Stream version 20: where the tight rows start in entry `buffer`.
    pub buffer_offset: u32,
}

/// `TextureCopy`'s payload: eight words in this order. `x, y, width,
/// height` is the source rectangle in the bound surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureCopy {
    pub texture: u32,
    pub face: u32,
    pub level: i32,
    pub internalformat: u32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// The record flag `COPY_FLIP_Y`, not a payload word.
    pub flip_y: bool,
}

/// `TextureCopySub`'s payload: thirteen words in this order. `format` and
/// `type_` are the destination image's pair; `source_format` and
/// `source_type` the bound color buffer's, as the guest driver models them
/// (an RGBA8 surface is RGBA/UNSIGNED_BYTE). Both are `tex::PIXEL_FORMATS`
/// pairs, the source's of RGB or RGBA. The rectangle lies inside the
/// bound color buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureCopySub {
    pub texture: u32,
    pub face: u32,
    pub level: i32,
    pub xoffset: i32,
    pub yoffset: i32,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub format: u32,
    pub type_: u32,
    pub source_format: u32,
    pub source_type: u32,
    /// The record flag `COPY_FLIP_Y`, not a payload word.
    pub flip_y: bool,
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
        self.record_flags(op, 0, payload)
    }

    fn record_flags(&mut self, op: Op, flags: u16, payload: &[u8]) -> Result<(), StreamError> {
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
        self.out[p + 2..p + 4].copy_from_slice(&flags.to_le_bytes());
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

    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        buffer: u32,
    ) -> Result<(), StreamError> {
        let mut b = [0u8; 24];
        b[0..4].copy_from_slice(&x.to_le_bytes());
        b[4..8].copy_from_slice(&y.to_le_bytes());
        b[8..12].copy_from_slice(&w.to_le_bytes());
        b[12..16].copy_from_slice(&h.to_le_bytes());
        b[16..20].copy_from_slice(&type_.to_le_bytes());
        b[20..24].copy_from_slice(&buffer.to_le_bytes());
        self.record(Op::ReadPixels, &b)
    }

    pub fn surface_create(
        &mut self,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
        format: u8,
    ) -> Result<(), StreamError> {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&surface.to_le_bytes());
        b[4..8].copy_from_slice(&width.to_le_bytes());
        b[8..12].copy_from_slice(&height.to_le_bytes());
        b[12] = depth_bits;
        b[13] = stencil_bits;
        b[14] = format;
        self.record(Op::SurfaceCreate, &b)
    }

    pub fn set_state(&mut self, block: &StateBlock) -> Result<(), StreamError> {
        self.record(Op::SetState, &block.encode())
    }

    /// A record whose payload is `words`, little-endian.
    fn words(&mut self, op: Op, words: &[u32]) -> Result<(), StreamError> {
        self.words_flags(op, 0, words)
    }

    fn words_flags(&mut self, op: Op, flags: u16, words: &[u32]) -> Result<(), StreamError> {
        let mut b = [0u8; MAX_PAYLOAD_SIZE as usize];
        let len = words.len() * 4;
        for (i, w) in words.iter().enumerate() {
            b[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        self.record_flags(op, flags, &b[..len])
    }

    pub fn texture_create(&mut self, texture: u32, target: u32) -> Result<(), StreamError> {
        self.words(Op::TextureCreate, &[texture, target])
    }

    pub fn texture_destroy(&mut self, texture: u32) -> Result<(), StreamError> {
        self.words(Op::TextureDestroy, &[texture])
    }

    pub fn texture_image(&mut self, t: &TextureImage) -> Result<(), StreamError> {
        let w = [
            t.texture, t.face, t.level as u32, t.internalformat, t.width as u32, t.height as u32, t.format, t.type_,
            t.buffer, t.buffer_offset,
        ];
        self.words(Op::TextureImage, &w)
    }

    pub fn texture_sub_image(&mut self, t: &TextureSubImage) -> Result<(), StreamError> {
        let w = [
            t.texture, t.face, t.level as u32, t.x as u32, t.y as u32, t.width as u32, t.height as u32, t.format,
            t.type_, t.buffer, t.buffer_offset,
        ];
        self.words(Op::TextureSubImage, &w)
    }

    pub fn texture_copy(&mut self, t: &TextureCopy) -> Result<(), StreamError> {
        let w = [
            t.texture, t.face, t.level as u32, t.internalformat, t.x as u32, t.y as u32, t.width as u32,
            t.height as u32,
        ];
        self.words_flags(Op::TextureCopy, if t.flip_y { COPY_FLIP_Y } else { 0 }, &w)
    }

    pub fn texture_copy_sub(&mut self, t: &TextureCopySub) -> Result<(), StreamError> {
        let w = [
            t.texture, t.face, t.level as u32, t.xoffset as u32, t.yoffset as u32, t.x as u32, t.y as u32,
            t.width as u32, t.height as u32, t.format, t.type_, t.source_format, t.source_type,
        ];
        self.words_flags(Op::TextureCopySub, if t.flip_y { COPY_FLIP_Y } else { 0 }, &w)
    }

    pub fn texture_param(&mut self, texture: u32, pname: u32, value: u32) -> Result<(), StreamError> {
        self.words(Op::TextureParam, &[texture, pname, value])
    }

    pub fn generate_mipmap(&mut self, texture: u32) -> Result<(), StreamError> {
        self.words(Op::GenerateMipmap, &[texture])
    }

    /// Encodes any command.
    pub fn command(&mut self, command: &Command) -> Result<(), StreamError> {
        match *command {
            Command::Viewport { x, y, w, h } => self.viewport(x, y, w, h),
            Command::ClearColor { r, g, b, a } => self.clear_color(r, g, b, a),
            Command::Clear { mask } => self.clear(mask),
            Command::ReadPixels { x, y, w, h, type_, buffer } => self.read_pixels(x, y, w, h, type_, buffer),
            Command::SurfaceCreate { surface, width, height, depth_bits, stencil_bits, format } => {
                self.surface_create(surface, width, height, depth_bits, stencil_bits, format)
            }
            Command::SurfaceDestroy { surface } => self.surface_destroy(surface),
            Command::SurfaceBind { surface } => self.surface_bind(surface),
            Command::SetState(ref block) => self.set_state(block),
            Command::TextureCreate { texture, target } => self.texture_create(texture, target),
            Command::TextureDestroy { texture } => self.texture_destroy(texture),
            Command::TextureImage(ref t) => self.texture_image(t),
            Command::TextureSubImage(ref t) => self.texture_sub_image(t),
            Command::TextureCopy(ref t) => self.texture_copy(t),
            Command::TextureCopySub(ref t) => self.texture_copy_sub(t),
            Command::TextureParam { texture, pname, value } => self.texture_param(texture, pname, value),
            Command::GenerateMipmap { texture } => self.generate_mipmap(texture),
            Command::BufferCreate { buffer } => self.words(Op::BufferCreate, &[buffer]),
            Command::BufferDestroy { buffer } => self.words(Op::BufferDestroy, &[buffer]),
            Command::BufferData { buffer, size, usage, src, target, src_offset } => {
                self.words(Op::BufferData, &[buffer, size, usage, src, target, src_offset])
            }
            Command::BufferSubData { buffer, offset, size, src, src_offset } => {
                self.words(Op::BufferSubData, &[buffer, offset, size, src, src_offset])
            }
            Command::RenderbufferCreate { renderbuffer } => self.words(Op::RenderbufferCreate, &[renderbuffer]),
            Command::RenderbufferDestroy { renderbuffer } => self.words(Op::RenderbufferDestroy, &[renderbuffer]),
            Command::RenderbufferStorage { renderbuffer, internalformat, width, height } => {
                self.words(Op::RenderbufferStorage, &[renderbuffer, internalformat, width as u32, height as u32])
            }
            Command::FramebufferCreate { framebuffer } => self.words(Op::FramebufferCreate, &[framebuffer]),
            Command::FramebufferDestroy { framebuffer } => self.words(Op::FramebufferDestroy, &[framebuffer]),
            Command::FramebufferAttach(a) => self.words(
                Op::FramebufferAttach,
                &[a.framebuffer, a.attachment, a.kind, a.name, a.target, a.level as u32],
            ),
            Command::FramebufferBind { framebuffer } => self.words(Op::FramebufferBind, &[framebuffer]),
            Command::AttribPointer(a) => self.words(
                Op::AttribPointer,
                &[a.index, a.buffer, a.size as u32, a.type_, u32::from(a.normalized), a.stride as u32, a.offset],
            ),
            Command::AttribEnable { index, enabled } => self.words(Op::AttribEnable, &[index, u32::from(enabled)]),
            Command::AttribCurrent { index, value: [x, y, z, w] } => {
                self.words(Op::AttribCurrent, &[index, x.to_bits(), y.to_bits(), z.to_bits(), w.to_bits()])
            }
            Command::BufferRead { buffer, offset, size, dst } => {
                self.words(Op::BufferRead, &[buffer, offset, size, dst])
            }
            Command::ProgramCreate(p) => self.words(
                Op::ProgramCreate,
                &[p.program, p.vertex, p.fragment, p.interface, p.attributes, p.uniforms],
            ),
            Command::ProgramDestroy { program } => self.words(Op::ProgramDestroy, &[program]),
            Command::ProgramUse { program } => self.words(Op::ProgramUse, &[program]),
            Command::DrawState(d) => self.words(Op::DrawState, &d.to_words()),
            Command::TextureBind { unit, target, texture } => self.words(Op::TextureBind, &[unit, target, texture]),
            Command::Draw { mode, first, count } => self.words(Op::Draw, &[mode, first, count]),
            Command::DrawIndexed { mode, count, type_, buffer, offset } => {
                self.words(Op::DrawIndexed, &[mode, count, type_, buffer, offset])
            }
            Command::SurfaceBo { surface, anchor, depth_bits, stencil_bits } => {
                self.words(Op::SurfaceBo, &[surface, anchor, u32::from(depth_bits) | u32::from(stencil_bits) << 8])
            }
            Command::SurfaceColor { surface, buffer } => self.words(Op::SurfaceColor, &[surface, buffer]),
            Command::TextureFromBo { texture, buffer } => self.words(Op::TextureFromBo, &[texture, buffer]),
            Command::ImageCreate(c) => self.words(
                Op::ImageCreate,
                &[c.image, c.kind, c.object, c.face, c.level as u32, c.desc.width as u32, c.desc.height as u32,
                  c.desc.format, c.desc.type_],
            ),
            Command::ImageRelease { image } => self.words(Op::ImageRelease, &[image]),
            Command::ImageExport { image, to } => self.words(Op::ImageExport, &[image, to]),
            Command::ImageImport { image, from, source, desc } => self.words(
                Op::ImageImport,
                &[image, from, source, desc.width as u32, desc.height as u32, desc.format, desc.type_],
            ),
            Command::TextureFromImage { texture, image } => self.words(Op::TextureFromImage, &[texture, image]),
            Command::RenderbufferFromImage { renderbuffer, image } => {
                self.words(Op::RenderbufferFromImage, &[renderbuffer, image])
            }
            Command::TextureOrphan { texture } => self.words(Op::TextureOrphan, &[texture]),
            Command::TextureKeep(k) => self.words(
                Op::TextureKeep,
                &[k.texture, k.face, k.level as u32, k.desc.width as u32, k.desc.height as u32, k.desc.format,
                  k.desc.type_],
            ),
            Command::RenderbufferFromBo { renderbuffer, buffer } => {
                self.words(Op::RenderbufferFromBo, &[renderbuffer, buffer])
            }
            Command::UniformData(u) => {
                let mut w = [0u32; 6 + uni::MAX_INLINE as usize];
                w[..5].copy_from_slice(&[u.program, u.location, u.count, u.type_, u.src]);
                w[5..5 + uni::MAX_INLINE as usize].copy_from_slice(&u.data);
                w[5 + uni::MAX_INLINE as usize] = u.src_offset;
                self.words(Op::UniformData, &w)
            }
        }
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
/// An `ImageDesc` of four words at `i`.
fn desc_at(b: &[u8], i: usize) -> ImageDesc {
    ImageDesc { width: i32_at(b, i), height: i32_at(b, i + 4), format: u32_at(b, i + 8), type_: u32_at(b, i + 12) }
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    u32_at(b, i) as i32
}
fn f32_at(b: &[u8], i: usize) -> f32 {
    f32::from_bits(u32_at(b, i))
}
/// A boolean word: `None` unless it is 0 or 1.
fn flag_at(b: &[u8], i: usize) -> Option<bool> {
    match u32_at(b, i) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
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
        let flags = u16::from_le_bytes([b[2], b[3]]);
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
        // Version 18: only the copies take a flag, and only COPY_FLIP_Y.
        let allowed = if matches!(known, Op::TextureCopy | Op::TextureCopySub) { COPY_FLIP_Y } else { 0 };
        if flags & !allowed != 0 {
            return Err(StreamError::BadField { op });
        }
        let flip_y = flags & COPY_FLIP_Y != 0;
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
            Op::ReadPixels => {
                let type_ = u32_at(p, 16);
                if type_ != tex::UNSIGNED_BYTE && type_ != tex::FLOAT {
                    return Err(StreamError::BadField { op });
                }
                Command::ReadPixels { x: i32_at(p, 0), y: i32_at(p, 4), w: i32_at(p, 8), h: i32_at(p, 12), type_, buffer: u32_at(p, 20) }
            }
            Op::SurfaceCreate => {
                if p[15] != 0 {
                    return Err(StreamError::BadField { op });
                }
                // The format byte is checked by the executor (EINVAL).
                Command::SurfaceCreate {
                    surface: u32_at(p, 0),
                    width: u32_at(p, 4),
                    height: u32_at(p, 8),
                    depth_bits: p[12],
                    stencil_bits: p[13],
                    format: p[14],
                }
            }
            Op::SurfaceDestroy => Command::SurfaceDestroy { surface: u32_at(p, 0) },
            Op::SurfaceBind => Command::SurfaceBind { surface: u32_at(p, 0) },
            Op::SetState => Command::SetState(StateBlock::decode(p).ok_or(StreamError::BadField { op })?),
            Op::TextureCreate => Command::TextureCreate { texture: u32_at(p, 0), target: u32_at(p, 4) },
            Op::TextureDestroy => Command::TextureDestroy { texture: u32_at(p, 0) },
            Op::TextureImage => Command::TextureImage(TextureImage {
                texture: u32_at(p, 0),
                face: u32_at(p, 4),
                level: i32_at(p, 8),
                internalformat: u32_at(p, 12),
                width: i32_at(p, 16),
                height: i32_at(p, 20),
                format: u32_at(p, 24),
                type_: u32_at(p, 28),
                buffer: u32_at(p, 32),
                buffer_offset: u32_at(p, 36),
            }),
            Op::TextureSubImage => Command::TextureSubImage(TextureSubImage {
                texture: u32_at(p, 0),
                face: u32_at(p, 4),
                level: i32_at(p, 8),
                x: i32_at(p, 12),
                y: i32_at(p, 16),
                width: i32_at(p, 20),
                height: i32_at(p, 24),
                format: u32_at(p, 28),
                type_: u32_at(p, 32),
                buffer: u32_at(p, 36),
                buffer_offset: u32_at(p, 40),
            }),
            Op::TextureCopy => Command::TextureCopy(TextureCopy {
                texture: u32_at(p, 0),
                face: u32_at(p, 4),
                level: i32_at(p, 8),
                internalformat: u32_at(p, 12),
                x: i32_at(p, 16),
                y: i32_at(p, 20),
                width: i32_at(p, 24),
                height: i32_at(p, 28),
                flip_y,
            }),
            Op::TextureCopySub => Command::TextureCopySub(TextureCopySub {
                texture: u32_at(p, 0),
                face: u32_at(p, 4),
                level: i32_at(p, 8),
                xoffset: i32_at(p, 12),
                yoffset: i32_at(p, 16),
                x: i32_at(p, 20),
                y: i32_at(p, 24),
                width: i32_at(p, 28),
                height: i32_at(p, 32),
                format: u32_at(p, 36),
                type_: u32_at(p, 40),
                source_format: u32_at(p, 44),
                source_type: u32_at(p, 48),
                flip_y,
            }),
            Op::TextureParam => {
                Command::TextureParam { texture: u32_at(p, 0), pname: u32_at(p, 4), value: u32_at(p, 8) }
            }
            Op::GenerateMipmap => Command::GenerateMipmap { texture: u32_at(p, 0) },
            Op::BufferCreate => Command::BufferCreate { buffer: u32_at(p, 0) },
            Op::BufferDestroy => Command::BufferDestroy { buffer: u32_at(p, 0) },
            Op::BufferData => Command::BufferData {
                buffer: u32_at(p, 0),
                size: u32_at(p, 4),
                usage: u32_at(p, 8),
                src: u32_at(p, 12),
                target: u32_at(p, 16),
                src_offset: u32_at(p, 20),
            },
            Op::BufferSubData => Command::BufferSubData {
                buffer: u32_at(p, 0),
                offset: u32_at(p, 4),
                size: u32_at(p, 8),
                src: u32_at(p, 12),
                src_offset: u32_at(p, 16),
            },
            Op::RenderbufferCreate => Command::RenderbufferCreate { renderbuffer: u32_at(p, 0) },
            Op::RenderbufferDestroy => Command::RenderbufferDestroy { renderbuffer: u32_at(p, 0) },
            Op::RenderbufferStorage => Command::RenderbufferStorage {
                renderbuffer: u32_at(p, 0),
                internalformat: u32_at(p, 4),
                width: i32_at(p, 8),
                height: i32_at(p, 12),
            },
            Op::FramebufferCreate => Command::FramebufferCreate { framebuffer: u32_at(p, 0) },
            Op::FramebufferDestroy => Command::FramebufferDestroy { framebuffer: u32_at(p, 0) },
            Op::FramebufferAttach => Command::FramebufferAttach(FramebufferAttach {
                framebuffer: u32_at(p, 0),
                attachment: u32_at(p, 4),
                kind: u32_at(p, 8),
                name: u32_at(p, 12),
                target: u32_at(p, 16),
                level: i32_at(p, 20),
            }),
            Op::FramebufferBind => Command::FramebufferBind { framebuffer: u32_at(p, 0) },
            Op::AttribPointer => Command::AttribPointer(AttribPointer {
                index: u32_at(p, 0),
                buffer: u32_at(p, 4),
                size: i32_at(p, 8),
                type_: u32_at(p, 12),
                normalized: flag_at(p, 16).ok_or(StreamError::BadField { op })?,
                stride: i32_at(p, 20),
                offset: u32_at(p, 24),
            }),
            Op::AttribEnable => Command::AttribEnable {
                index: u32_at(p, 0),
                enabled: flag_at(p, 4).ok_or(StreamError::BadField { op })?,
            },
            Op::AttribCurrent => Command::AttribCurrent {
                index: u32_at(p, 0),
                value: [f32_at(p, 4), f32_at(p, 8), f32_at(p, 12), f32_at(p, 16)],
            },
            Op::BufferRead => Command::BufferRead {
                buffer: u32_at(p, 0),
                offset: u32_at(p, 4),
                size: u32_at(p, 8),
                dst: u32_at(p, 12),
            },
            Op::ProgramCreate => Command::ProgramCreate(ProgramCreate {
                program: u32_at(p, 0),
                vertex: u32_at(p, 4),
                fragment: u32_at(p, 8),
                interface: u32_at(p, 12),
                attributes: u32_at(p, 16),
                uniforms: u32_at(p, 20),
            }),
            Op::ProgramDestroy => Command::ProgramDestroy { program: u32_at(p, 0) },
            Op::ProgramUse => Command::ProgramUse { program: u32_at(p, 0) },
            Op::UniformData => Command::UniformData(UniformData {
                program: u32_at(p, 0),
                location: u32_at(p, 4),
                count: u32_at(p, 8),
                type_: u32_at(p, 12),
                src: u32_at(p, 16),
                data: core::array::from_fn(|i| u32_at(p, 20 + 4 * i)),
                src_offset: u32_at(p, 20 + 4 * uni::MAX_INLINE as usize),
            }),
            Op::DrawState => {
                let d = DrawState::from_words(p);
                if d.flags & !draw::FLAGS_KNOWN != 0 {
                    return Err(StreamError::BadField { op });
                }
                Command::DrawState(d)
            }
            Op::TextureBind => {
                Command::TextureBind { unit: u32_at(p, 0), target: u32_at(p, 4), texture: u32_at(p, 8) }
            }
            Op::Draw => Command::Draw { mode: u32_at(p, 0), first: u32_at(p, 4), count: u32_at(p, 8) },
            Op::DrawIndexed => Command::DrawIndexed {
                mode: u32_at(p, 0),
                count: u32_at(p, 4),
                type_: u32_at(p, 8),
                buffer: u32_at(p, 12),
                offset: u32_at(p, 16),
            },
            Op::SurfaceBo => {
                if p[10] != 0 || p[11] != 0 {
                    return Err(StreamError::BadField { op });
                }
                Command::SurfaceBo { surface: u32_at(p, 0), anchor: u32_at(p, 4), depth_bits: p[8], stencil_bits: p[9] }
            }
            Op::SurfaceColor => Command::SurfaceColor { surface: u32_at(p, 0), buffer: u32_at(p, 4) },
            Op::TextureFromBo => Command::TextureFromBo { texture: u32_at(p, 0), buffer: u32_at(p, 4) },
            Op::RenderbufferFromBo => Command::RenderbufferFromBo { renderbuffer: u32_at(p, 0), buffer: u32_at(p, 4) },
            Op::ImageCreate => Command::ImageCreate(ImageCreate {
                image: u32_at(p, 0),
                kind: u32_at(p, 4),
                object: u32_at(p, 8),
                face: u32_at(p, 12),
                level: u32_at(p, 16) as i32,
                desc: desc_at(p, 20),
            }),
            Op::ImageRelease => Command::ImageRelease { image: u32_at(p, 0) },
            Op::ImageExport => Command::ImageExport { image: u32_at(p, 0), to: u32_at(p, 4) },
            Op::ImageImport => Command::ImageImport {
                image: u32_at(p, 0),
                from: u32_at(p, 4),
                source: u32_at(p, 8),
                desc: desc_at(p, 12),
            },
            Op::TextureFromImage => Command::TextureFromImage { texture: u32_at(p, 0), image: u32_at(p, 4) },
            Op::RenderbufferFromImage => {
                Command::RenderbufferFromImage { renderbuffer: u32_at(p, 0), image: u32_at(p, 4) }
            }
            Op::TextureOrphan => Command::TextureOrphan { texture: u32_at(p, 0) },
            Op::TextureKeep => Command::TextureKeep(TextureKeep {
                texture: u32_at(p, 0),
                face: u32_at(p, 4),
                level: u32_at(p, 8) as i32,
                desc: desc_at(p, 12),
            }),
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
        e.read_pixels(0, 0, 4, 4, tex::UNSIGNED_BYTE, 0).unwrap();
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
                Command::ReadPixels { x: 0, y: 0, w: 4, h: 4, type_: tex::UNSIGNED_BYTE, buffer: 0 },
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
        e.surface_create(5, 16, 8, 0, 0, SURFACE_RGBA8).unwrap();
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
                Command::SurfaceCreate { surface: 5, width: 16, height: 8, depth_bits: 0, stencil_bits: 0, format: 0 },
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
        e.surface_create(5, 16, 8, 24, 8, SURFACE_RGB8).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 16);
        let cmds: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(
            cmds,
            vec![Command::SurfaceCreate { surface: 5, width: 16, height: 8, depth_bits: 24, stencil_bits: 8, format: SURFACE_RGB8 }]
        );
        // Byte 14 is the format (version 18); byte 15 is reserved and must
        // be zero.
        let mut bad = buf[..n].to_vec();
        bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 15] = 1;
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
    fn texture_ops_round_trip() {
        let image = TextureImage {
            texture: 3,
            face: tex::CUBE_MAP_POSITIVE_X + 2,
            level: 1,
            internalformat: tex::RGB,
            width: 8,
            height: 8,
            format: tex::RGB,
            type_: tex::UNSIGNED_SHORT_5_6_5,
            buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        };
        let sub = TextureSubImage {
            texture: 3, face: tex::TEXTURE_2D, level: 0, x: 1, y: 2, width: 3, height: 4, format: tex::ALPHA,
            type_: tex::UNSIGNED_BYTE, buffer: 0, buffer_offset: 0x1234,
        };
        let copy = TextureCopy {
            texture: 4, face: tex::TEXTURE_2D, level: 2, internalformat: tex::LUMINANCE, x: -1, y: -2, width: 5,
            height: 6, flip_y: false,
        };
        let copy_sub = TextureCopySub {
            texture: 4, face: tex::TEXTURE_2D, level: 0, xoffset: 1, yoffset: 1, x: 7, y: 8, width: 2, height: 2,
            format: tex::LUMINANCE_ALPHA, type_: tex::UNSIGNED_BYTE, source_format: tex::RGBA,
            source_type: tex::UNSIGNED_SHORT_4_4_4_4, flip_y: true,
        };
        let commands = [
            Command::TextureCreate { texture: 3, target: tex::TEXTURE_CUBE_MAP },
            Command::TextureImage(image),
            Command::TextureSubImage(sub),
            Command::TextureCopy(copy),
            Command::TextureCopySub(copy_sub),
            Command::TextureParam { texture: 3, pname: tex::TEXTURE_WRAP_T, value: tex::CLAMP_TO_EDGE },
            Command::GenerateMipmap { texture: 3 },
            Command::TextureDestroy { texture: 3 },
        ];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        let payloads: u32 = [8, 40, 44, 32, 52, 12, 4, 4].iter().sum();
        assert_eq!(n, STREAM_HEADER_SIZE + commands.len() * RECORD_HEADER_SIZE + payloads as usize);
    }

    #[test]
    fn texture_tables_follow_gles2() {
        // Table 3.4's eight pairs, OES_texture_half_float's five and
        // EXT_texture_rg's four, and nothing else.
        let valid: usize = tex::FORMATS.iter().flat_map(|&f| tex::TYPES.map(|t| (f, t))).filter(|&(f, t)| tex::bytes_per_pixel(f, t).is_some()).count();
        assert_eq!(valid, 17);
        assert_eq!(tex::bytes_per_pixel(tex::RGB, tex::UNSIGNED_SHORT_4_4_4_4), None);
        assert_eq!(tex::tight_bytes(3, 5, tex::RGB, tex::UNSIGNED_BYTE), Some(45));
        assert_eq!(tex::tight_bytes(-1, 5, tex::RGB, tex::UNSIGNED_BYTE), None);
        assert_eq!((tex::MAX_LEVEL_2D, tex::MAX_LEVEL_CUBE), (12, 12));
        assert_eq!(tex::max_size(tex::TEXTURE_2D, 0), Some(4096));
        assert_eq!(tex::max_size(tex::TEXTURE_2D, 12), Some(1));
        assert_eq!(tex::max_size(tex::TEXTURE_2D, 13), None);
        assert_eq!(tex::max_size(tex::TEXTURE_2D, -1), None);
        assert!(tex::PARAMS.iter().all(|&(p, v)| tex::param_valid(p, v)));
        assert!(!tex::param_valid(tex::TEXTURE_MAG_FILTER, tex::NEAREST_MIPMAP_NEAREST));
        assert!(!tex::param_valid(tex::TEXTURE_WRAP_S, tex::NEAREST));
        assert_eq!(tex::face_target(tex::CUBE_MAP_NEGATIVE_Z), Some(tex::TEXTURE_CUBE_MAP));
        assert_eq!(tex::face_target(tex::TEXTURE_CUBE_MAP), None);
    }

    #[test]
    fn rejects_version_3_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v3 = buf[..n].to_vec();
        v3[4..6].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(decode(&v3).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn buffer_ops_round_trip() {
        let commands = [
            Command::BufferCreate { buffer: 3 },
            Command::BufferData {
                buffer: 3,
                size: 10,
                usage: buf::STREAM_DRAW,
                src: buf::NO_SOURCE,
                target: buf::ARRAY_BUFFER,
                src_offset: 0,
            },
            Command::BufferData {
                buffer: 3,
                size: 4,
                usage: buf::DYNAMIC_DRAW,
                src: 1,
                target: buf::ELEMENT_ARRAY_BUFFER,
                src_offset: 8,
            },
            Command::BufferSubData { buffer: 3, offset: 2, size: 2, src: 0, src_offset: 12 },
            Command::BufferRead { buffer: 3, offset: 1, size: 3, dst: 2 },
            Command::BufferDestroy { buffer: 3 },
        ];
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        let payloads: u32 = [4, 24, 24, 20, 16, 4].iter().sum();
        assert_eq!(n, STREAM_HEADER_SIZE + commands.len() * RECORD_HEADER_SIZE + payloads as usize);
    }

    #[test]
    fn buffer_tables_follow_gles2() {
        assert_eq!(buf::USAGES, [buf::STREAM_DRAW, buf::STATIC_DRAW, buf::DYNAMIC_DRAW]);
        assert_eq!((buf::STREAM_DRAW, buf::STATIC_DRAW, buf::DYNAMIC_DRAW), (0x88E0, 0x88E4, 0x88E8));
        // A buffer's whole store fits one upload the GPU worker stages.
        assert_eq!(buf::MAX_SIZE, 64 << 20);
        assert_eq!(buf::NO_SOURCE, u32::MAX);
    }

    #[test]
    fn rejects_version_4_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v4 = buf[..n].to_vec();
        v4[4..6].copy_from_slice(&4u16.to_le_bytes());
        assert_eq!(decode(&v4).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn framebuffer_ops_round_trip() {
        let attach = FramebufferAttach {
            framebuffer: 2,
            attachment: fb::COLOR_ATTACHMENT0,
            kind: fb::TEXTURE,
            name: 5,
            target: tex::CUBE_MAP_POSITIVE_X + 3,
            level: 0,
        };
        let commands = [
            Command::RenderbufferCreate { renderbuffer: 3 },
            Command::RenderbufferStorage { renderbuffer: 3, internalformat: fb::RGB565, width: 7, height: 9 },
            Command::FramebufferCreate { framebuffer: 2 },
            Command::FramebufferAttach(attach),
            Command::FramebufferAttach(FramebufferAttach {
                framebuffer: 2, attachment: fb::DEPTH_ATTACHMENT, kind: fb::NONE, name: 0, target: 0, level: 0,
            }),
            Command::FramebufferBind { framebuffer: 2 },
            Command::FramebufferBind { framebuffer: 0 },
            Command::FramebufferDestroy { framebuffer: 2 },
            Command::RenderbufferDestroy { renderbuffer: 3 },
        ];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        let payloads: u32 = [4, 16, 4, 24, 24, 4, 4, 4, 4].iter().sum();
        assert_eq!(n, STREAM_HEADER_SIZE + commands.len() * RECORD_HEADER_SIZE + payloads as usize);
    }

    #[test]
    fn framebuffer_tables_follow_gles2() {
        // Table 4.5 and GL_OES_rgb8_rgba8, and the three attachment points
        // (§4.4.2).
        assert_eq!(fb::RENDERBUFFER_FORMATS, [0x8056, 0x8057, 0x8D62, 0x81A5, 0x8D48, 0x8051, 0x8058, 0x881A, 0x8229, 0x822B, 0x822D, 0x822F]);
        assert_eq!(fb::ATTACHMENTS, [0x8CE0, 0x8D00, 0x8D20]);
        assert_eq!(fb::attachment_index(fb::STENCIL_ATTACHMENT), Some(2));
        assert_eq!(fb::attachment_index(0x8CE1), None);
        assert_eq!((fb::RENDERBUFFER, fb::TEXTURE, fb::NONE), (0x8D41, 0x1702, 0));
    }

    #[test]
    fn rejects_version_7_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v7 = buf[..n].to_vec();
        v7[4..6].copy_from_slice(&7u16.to_le_bytes());
        assert_eq!(decode(&v7).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn copies_convert_when_a_destination_component_size_differs() {
        use tex::*;
        let surface = (RGBA, UNSIGNED_BYTE);
        let rgba4 = (RGBA, UNSIGNED_SHORT_4_4_4_4);
        // Same sizes, or components the destination lacks: one WebGL copy.
        assert!(!copy_converts(surface, surface));
        assert!(!copy_converts(surface, (RGB, UNSIGNED_BYTE)));
        assert!(!copy_converts(surface, (LUMINANCE_ALPHA, UNSIGNED_BYTE)));
        assert!(!copy_converts(surface, (ALPHA, UNSIGNED_BYTE)));
        assert!(!copy_converts(rgba4, rgba4));
        assert!(!copy_converts((RGB, UNSIGNED_SHORT_5_6_5), (RGB, UNSIGNED_SHORT_5_6_5)));
        // Task 6 review's four, and their neighbours.
        assert!(copy_converts(rgba4, surface));
        assert!(copy_converts(surface, rgba4));
        assert!(copy_converts(surface, (RGB, UNSIGNED_SHORT_5_6_5)));
        assert!(copy_converts(rgba4, (LUMINANCE_ALPHA, UNSIGNED_BYTE)));
        assert!(copy_converts(rgba4, (LUMINANCE, UNSIGNED_BYTE)));
        assert!(copy_converts((RGBA, UNSIGNED_SHORT_5_5_5_1), (RGB, UNSIGNED_SHORT_5_6_5)));
        assert!(copy_converts((RGBA, UNSIGNED_SHORT_5_5_5_1), (ALPHA, UNSIGNED_BYTE)));
        assert!(copy_converts(surface, (RGBA, 0x1234)));
    }

    #[test]
    fn rgba8_packs_into_every_pair() {
        use tex::*;
        let mut out = [0u8; 4];
        let px = [255, 0, 255, 128];
        pack_rgba8(&px, RGB, UNSIGNED_SHORT_5_6_5, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0xF81F);
        pack_rgba8(&[51, 102, 153, 255], RGBA, UNSIGNED_SHORT_4_4_4_4, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0x369F);
        pack_rgba8(&[255, 255, 0, 127], RGBA, UNSIGNED_SHORT_5_5_5_1, &mut out);
        assert_eq!(u16::from_le_bytes([out[0], out[1]]), 0xFFC0);
        for (format, want) in [
            (RGBA, &[1u8, 2, 3, 4][..]),
            (RGB, &[1, 2, 3][..]),
            (LUMINANCE_ALPHA, &[1, 4][..]),
            (LUMINANCE, &[1][..]),
            (ALPHA, &[4][..]),
        ] {
            let mut out = [0xeeu8; 4];
            pack_rgba8(&[1, 2, 3, 4], format, UNSIGNED_BYTE, &mut out);
            assert_eq!(&out[..want.len()], want, "{format:#x}");
            assert!(out[want.len()..].iter().all(|&b| b == 0xee));
        }
        // Every 4-bit value expanded to bytes packs back to itself.
        for v in 0..16u16 {
            let b = v as u8 * 17;
            pack_rgba8(&[b; 4], RGBA, UNSIGNED_SHORT_4_4_4_4, &mut out);
            assert_eq!(u16::from_le_bytes([out[0], out[1]]), v << 12 | v << 8 | v << 4 | v);
        }
    }

    #[test]
    fn vertex_ops_round_trip() {
        let pointer = AttribPointer {
            index: 3,
            buffer: 9,
            size: 2,
            type_: vtx::UNSIGNED_SHORT,
            normalized: true,
            stride: 12,
            offset: 4,
        };
        let commands = [
            Command::AttribPointer(pointer),
            Command::AttribPointer(AttribPointer { normalized: false, ..pointer }),
            Command::AttribEnable { index: 15, enabled: true },
            Command::AttribEnable { index: 0, enabled: false },
            Command::AttribCurrent { index: 7, value: [0.5, -1.0, 2.0, 1.0] },
        ];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        let payloads: u32 = [28, 28, 8, 8, 20].iter().sum();
        assert_eq!(n, STREAM_HEADER_SIZE + commands.len() * RECORD_HEADER_SIZE + payloads as usize);
    }

    #[test]
    fn vertex_flags_other_than_0_or_1_are_refused() {
        // A boolean word is 0 or 1; any other value is a field a reader
        // would silently misread.
        let mut buf = [0u8; 128];
        let mut e = Encoder::new(&mut buf, 1);
        e.command(&Command::AttribEnable { index: 1, enabled: true }).unwrap();
        let n = e.finish().unwrap();
        let mut bad = buf[..n].to_vec();
        bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 4] = 2;
        let r: Vec<_> = decode(&bad).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::BadField { op: Op::AttribEnable as u16 })]);

        let mut buf = [0u8; 128];
        let mut e = Encoder::new(&mut buf, 1);
        let pointer = AttribPointer { index: 0, buffer: 1, size: 4, type_: vtx::FLOAT, normalized: false, stride: 0, offset: 0 };
        e.command(&Command::AttribPointer(pointer)).unwrap();
        let n = e.finish().unwrap();
        let mut bad = buf[..n].to_vec();
        // `normalized` is the fifth word.
        bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 16..][..4].copy_from_slice(&0x100u32.to_le_bytes());
        let r: Vec<_> = decode(&bad).unwrap().records.collect();
        assert_eq!(r, vec![Err(StreamError::BadField { op: Op::AttribPointer as u16 })]);
    }

    #[test]
    fn vertex_tables_follow_webgl() {
        // WebGL's vertexAttribPointer types that GLES 2.0 also has (§2.8;
        // WebGL has no GL_FIXED), their sizes, and its stride limit.
        assert_eq!(vtx::TYPES, [0x1400, 0x1401, 0x1402, 0x1403, 0x1406]);
        assert_eq!(vtx::TYPES.map(|t| vtx::type_size(t).unwrap()), [1, 1, 2, 2, 4]);
        assert_eq!((vtx::FIXED, vtx::type_size(vtx::FIXED)), (0x140C, None));
        assert_eq!(vtx::MAX_STRIDE, 255);
        assert_eq!(vtx::MAX_ATTRIBS, limits::MAX_VERTEX_ATTRIBS as u32);
    }

    #[test]
    fn rejects_version_8_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v8 = buf[..n].to_vec();
        v8[4..6].copy_from_slice(&8u16.to_le_bytes());
        assert_eq!(decode(&v8).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn program_ops_round_trip() {
        let create = ProgramCreate { program: 3, vertex: 0, fragment: 1, interface: 2, attributes: 2, uniforms: 1 };
        let commands = [
            Command::ProgramCreate(create),
            Command::ProgramUse { program: 3 },
            Command::ProgramUse { program: 0 },
            Command::ProgramDestroy { program: 3 },
        ];
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        assert_eq!(n, STREAM_HEADER_SIZE + 4 * RECORD_HEADER_SIZE + 24 + 4 + 4 + 4);
        assert_eq!(prog::MAX_PROGRAMS, 4096);
    }

    #[test]
    fn program_interfaces_round_trip_and_refuse_malformed_tables() {
        let attributes = [(0, "_kpos"), (3, "_ga3")];
        let uniforms = [(0, "_ku", uni::FLOAT_VEC4), (1, "_kl[1]._kk[0]", uni::SAMPLER_2D)];
        let len = prog::interface_len(&attributes, &uniforms).unwrap();
        let mut bytes = vec![0u8; len];
        prog::write_interface(&mut bytes, &attributes, &uniforms);
        let table = prog::Interface::parse(&bytes, 2, 2).unwrap();
        assert_eq!(table.attributes().collect::<Vec<_>>(), attributes);
        assert_eq!(table.uniforms().collect::<Vec<_>>(), uniforms);
        // An empty table still has a byte, so its buffer entry is not empty.
        assert_eq!(prog::interface_len(&[], &[]), Some(1));
        assert!(prog::Interface::parse(&[0], 0, 0).is_some());
        // Too short for its pairs; an offset into the pairs or past the
        // end; a name without its NUL, empty, or of a byte no GLSL path
        // has; locations out of order or out of range.
        let refused = |edit: &dyn Fn(&mut Vec<u8>), attributes: u32, uniforms: u32| {
            let mut b = bytes.clone();
            edit(&mut b);
            prog::Interface::parse(&b, attributes, uniforms).is_none()
        };
        let word = |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        assert!(refused(&|_| {}, 3, 2));
        assert!(refused(&|b| word(b, 4, 8), 2, 2));
        assert!(refused(&|b| word(b, 4, len as u32), 2, 2));
        assert!(refused(&|b| b.truncate(len - 1), 2, 2));
        assert!(refused(&|b| { let at = u32::from_le_bytes([b[12], b[13], b[14], b[15]]) as usize; b[at] = 0; }, 2, 2));
        assert!(refused(&|b| { let at = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize; b[at] = b' '; }, 2, 2));
        assert!(refused(&|b| word(b, 8, 0), 2, 2));
        assert!(refused(&|b| word(b, 0, vtx::MAX_ATTRIBS), 2, 2));
        // Uniform entries are 12 bytes from byte 16: the second's location
        // at 28; the first's type at 24 must be a uniform type.
        assert!(refused(&|b| word(b, 28, 0), 2, 2));
        assert!(refused(&|b| word(b, 28, prog::MAX_UNIFORM_LOCATIONS), 2, 2));
        assert!(refused(&|b| word(b, 24, 0x1234), 2, 2));
        assert!(refused(&|b| word(b, 24, 0), 2, 2));
        // A name of WebGL's longest length is taken; a longer one is not.
        let long = "_".repeat(prog::MAX_NAME);
        let len = prog::interface_len(&[(0, &long)], &[]).unwrap();
        let mut b = vec![0u8; len];
        prog::write_interface(&mut b, &[(0, &long)], &[]);
        assert!(prog::Interface::parse(&b, 1, 0).is_some());
        let longer = "_".repeat(prog::MAX_NAME + 1);
        assert_eq!(prog::interface_len(&[(0, &longer)], &[]), None);
    }

    #[test]
    fn uniform_data_round_trips() {
        let mut data = [0u32; uni::MAX_INLINE as usize];
        data[..3].copy_from_slice(&[1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits()]);
        let inline = UniformData { program: 3, location: 7, count: 1, type_: uni::FLOAT_VEC3, src: uni::INLINE, data, src_offset: 0 };
        let staged = UniformData { program: 3, location: 9, count: 8, type_: uni::FLOAT_VEC4, src: 2, data: [0; 16], src_offset: 40 };
        let commands = [Command::UniformData(inline), Command::UniformData(staged)];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        assert_eq!(n, STREAM_HEADER_SIZE + 2 * (RECORD_HEADER_SIZE + 88));
        assert_eq!(UNIFORM_DATA_PAYLOAD_SIZE, 88);
        assert!(MAX_PAYLOAD_SIZE >= UNIFORM_DATA_PAYLOAD_SIZE);
        // The uploads' types and their components.
        for (ty, n) in [
            (uni::FLOAT, 1), (uni::FLOAT_VEC2, 2), (uni::FLOAT_VEC3, 3), (uni::FLOAT_VEC4, 4),
            (uni::INT, 1), (uni::INT_VEC4, 4), (uni::BOOL, 1), (uni::BOOL_VEC3, 3),
            (uni::FLOAT_MAT2, 4), (uni::FLOAT_MAT3, 9), (uni::FLOAT_MAT4, 16),
            (uni::SAMPLER_2D, 1), (uni::SAMPLER_CUBE, 1),
        ] {
            assert_eq!(uni::components(ty), Some(n), "{ty:#x}");
        }
        assert_eq!(uni::TYPES.len(), 17);
        assert_eq!(uni::components(0x1405), None);
        // Inline exactly when the values fit the record.
        assert_eq!(uni::values(uni::FLOAT_MAT4, 1), Some(16));
        assert_eq!(uni::values(uni::FLOAT_VEC4, 8), Some(32));
        assert_eq!(uni::values(uni::FLOAT_VEC4, 0), None);
        assert_eq!(uni::values(uni::FLOAT_VEC4, prog::MAX_UNIFORM_LOCATIONS + 1), None);
    }

    #[test]
    fn draw_state_and_texture_bind_round_trip() {
        let mut state = DrawState::INITIAL;
        state.flags = draw::FLAG_BLEND | draw::FLAG_SAMPLE_COVERAGE_INVERT;
        state.blend_color = [0.25, 0.5, 0.75, 1.0];
        state.stencil_ref = -3;
        state.stencil_ops[1] = [draw::NEVER, 0x1E01, 0x8507, 0x150A];
        state.polygon_offset = [-1.5, 2.0];
        let commands = [
            Command::DrawState(state),
            Command::DrawState(DrawState::INITIAL),
            Command::TextureBind { unit: 31, target: tex::TEXTURE_CUBE_MAP, texture: 0 },
            Command::Draw { mode: draw::TRIANGLES, first: 3, count: 6 },
            Command::DrawIndexed { mode: 6, count: 9, type_: draw::UNSIGNED_SHORT, buffer: 4, offset: 2 },
        ];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 9);
        for c in &commands {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + 5 * RECORD_HEADER_SIZE + 2 * 124 + 12 + 12 + 20);
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded, commands);
        // A flag bit the block does not define is refused.
        let at = STREAM_HEADER_SIZE + RECORD_HEADER_SIZE;
        buf[at..at + 4].copy_from_slice(&(1u32 << 8).to_le_bytes());
        assert_eq!(decode(&buf[..n]).unwrap().records.next(), Some(Err(StreamError::BadField { op: Op::DrawState as u16 })));
    }

    #[test]
    fn constant_blend_conflicts_are_the_rgb_pair_mixing_families() {
        // WebGL 1.0 §6.13, kept by WebGL 2: a source and destination RGB
        // factor of which one is of the constant-color family and the
        // other of the constant-alpha family. The alpha pair may mix them.
        use draw::*;
        let color = [CONSTANT_COLOR, ONE_MINUS_CONSTANT_COLOR];
        let alpha = [CONSTANT_ALPHA, ONE_MINUS_CONSTANT_ALPHA];
        for c in color {
            for a in alpha {
                assert!(constant_blend_conflict([c, a, ONE, ZERO]), "{c:#x} {a:#x}");
                assert!(constant_blend_conflict([a, c, ONE, ZERO]), "{a:#x} {c:#x}");
                assert!(!constant_blend_conflict([ONE, ZERO, c, a]), "{c:#x} {a:#x}");
                assert!(!constant_blend_conflict([c, c, a, c]));
                assert!(!constant_blend_conflict([a, a, c, a]));
                assert!(!constant_blend_conflict([c, ONE, a, ZERO]));
            }
        }
        assert!(!constant_blend_conflict(DrawState::INITIAL.blend_func));
    }

    #[test]
    fn rejects_version_15_stream() {
        // v16: the executor refuses a constant-color factor against a
        // constant-alpha one in the RGB pair, whatever the blend color,
        // which a v15 driver sent for the v15 executor to lower (slice 4b
        // F5; F12 folds it into the fragment shader in the driver).
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v15 = buf[..n].to_vec();
        v15[4..6].copy_from_slice(&15u16.to_le_bytes());
        assert_eq!(decode(&v15).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_13_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v13 = buf[..n].to_vec();
        v13[4..6].copy_from_slice(&13u16.to_le_bytes());
        assert_eq!(decode(&v13).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_14_stream() {
        // v15: a DrawIndexed may carry UNSIGNED_INT indices the driver
        // widened, which a v14 executor refuses.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v14 = buf[..n].to_vec();
        v14[4..6].copy_from_slice(&14u16.to_le_bytes());
        assert_eq!(decode(&v14).err(), Some(StreamError::BadVersion));
        assert_eq!(draw::index_size(draw::UNSIGNED_INT), Some(4));
        assert!(!draw::INDEX_TYPES.contains(&draw::UNSIGNED_INT));
    }

    #[test]
    fn rejects_version_12_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v12 = buf[..n].to_vec();
        v12[4..6].copy_from_slice(&12u16.to_le_bytes());
        assert_eq!(decode(&v12).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_11_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v11 = buf[..n].to_vec();
        v11[4..6].copy_from_slice(&11u16.to_le_bytes());
        assert_eq!(decode(&v11).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_10_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v10 = buf[..n].to_vec();
        v10[4..6].copy_from_slice(&10u16.to_le_bytes());
        assert_eq!(decode(&v10).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_9_stream() {
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v9 = buf[..n].to_vec();
        v9[4..6].copy_from_slice(&9u16.to_le_bytes());
        assert_eq!(decode(&v9).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn bo_ops_round_trip() {
        let cmds = [
            Command::SurfaceBo { surface: 3, anchor: 0, depth_bits: 24, stencil_bits: 8 },
            Command::SurfaceColor { surface: 3, buffer: 1 },
            Command::TextureFromBo { texture: 9, buffer: 2 },
            Command::RenderbufferFromBo { renderbuffer: 4, buffer: 2 },
        ];
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 6);
        for c in &cmds {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(got, cmds);
        assert_eq!(n, STREAM_HEADER_SIZE + 4 * RECORD_HEADER_SIZE + 12 + 8 + 8 + 8);
        // SurfaceBo's two padding bytes are reserved.
        let mut bad = buf[..n].to_vec();
        bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 10] = 1;
        let r: Vec<_> = decode(&bad).unwrap().records.collect();
        assert_eq!(r[0], Err(StreamError::BadField { op: Op::SurfaceBo as u16 }));
    }

    #[test]
    fn reported_uniform_vectors_254_222() {
        // Slice 5 ruling G9: the flip uniform takes one vector in each
        // stage beside the depth (F11) and blend (F12) uniforms; what the
        // renderer must meet is unchanged, WebGL 2's 256 and 224.
        use limits::*;
        assert_eq!((MAX_VERTEX_UNIFORM_VECTORS, MAX_FRAGMENT_UNIFORM_VECTORS), (254, 222));
        assert_eq!(MAX_VERTEX_UNIFORM_VECTORS + RESERVED_VERTEX_UNIFORM_VECTORS, 256);
        assert_eq!(MAX_FRAGMENT_UNIFORM_VECTORS + RESERVED_FRAGMENT_UNIFORM_VECTORS, 224);
        assert!(MAX_VERTEX_UNIFORM_VECTORS >= 128 && MAX_FRAGMENT_UNIFORM_VECTORS >= 16, "ES 2.0's minimums");
    }

    #[test]
    fn rejects_version_16_stream() {
        // v17 adds BO surfaces and EGLImage siblings, which a v16 executor
        // refused as unknown ops.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v16 = buf[..n].to_vec();
        v16[4..6].copy_from_slice(&16u16.to_le_bytes());
        assert_eq!(decode(&v16).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_17_stream() {
        // v18 adds the SurfaceCreate format, COPY_FLIP_Y and the
        // SurfaceColor detach, which a v17 executor did not know.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v17 = buf[..n].to_vec();
        v17[4..6].copy_from_slice(&17u16.to_le_bytes());
        assert_eq!(decode(&v17).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_18_stream() {
        // v19 adds EGLImages of GL objects, which a v18 executor did not
        // know.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v18 = buf[..n].to_vec();
        v18[4..6].copy_from_slice(&18u16.to_le_bytes());
        assert_eq!(decode(&v18).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_19_stream() {
        // v20 gives every upload source an offset word, so a v19 record of
        // those ops is a word short.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v19 = buf[..n].to_vec();
        v19[4..6].copy_from_slice(&19u16.to_le_bytes());
        assert_eq!(decode(&v19).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_20_stream() {
        // v21 gives ReadPixels a type word, so a v20 record is a word short,
        // and adds the half-float pairs and RGBA16F its executor refused.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v20 = buf[..n].to_vec();
        v20[4..6].copy_from_slice(&20u16.to_le_bytes());
        assert_eq!(decode(&v20).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_21_stream() {
        // v22 adds GL_EXT_texture_rg's pairs and renderbuffer formats,
        // which a v21 executor refused.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v21 = buf[..n].to_vec();
        v21[4..6].copy_from_slice(&21u16.to_le_bytes());
        assert_eq!(decode(&v21).err(), Some(StreamError::BadVersion));
    }

    #[test]
    fn rejects_version_22_stream() {
        // v23 makes red, red-green and half-float images EGLImages, which
        // a v22 executor refused.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        let mut v22 = buf[..n].to_vec();
        v22[4..6].copy_from_slice(&22u16.to_le_bytes());
        assert_eq!(decode(&v22).err(), Some(StreamError::BadVersion));
        assert_eq!(KGPU_STREAM_VERSION, 23);
    }

    #[test]
    fn red_green_and_half_float_images_map_both_ways() {
        // Stream version 23: each color renderbuffer format a texture
        // sibling can share has a texture pair, and that pair maps back
        // to the format; half-float RGB, luminance and alpha images make
        // no renderbuffer sibling. The executor stores those as RGBA.
        for format in [fb::RGBA8, fb::RGB8, fb::RGBA4, fb::RGB5_A1, fb::RGB565, fb::R8, fb::RG8, fb::R16F, fb::RG16F, fb::RGBA16F] {
            let rb = ImageDesc { width: 4, height: 4, format, type_: 0 };
            let (f, t) = img::texture_pair(&rb).expect("color renderbuffer");
            let texture = ImageDesc { width: 4, height: 4, format: f, type_: t };
            assert_eq!(img::renderbuffer_format(&texture), Some(format), "{format:#x}");
        }
        for format in [fb::DEPTH_COMPONENT16, fb::STENCIL_INDEX8] {
            assert_eq!(img::texture_pair(&ImageDesc { width: 4, height: 4, format, type_: 0 }), None);
        }
        for format in [tex::RGB, tex::LUMINANCE, tex::LUMINANCE_ALPHA, tex::ALPHA] {
            let half = ImageDesc { width: 4, height: 4, format, type_: tex::HALF_FLOAT_OES };
            assert_eq!(img::renderbuffer_format(&half), None, "{format:#x}");
            assert_eq!(tex::executor_format(format, tex::HALF_FLOAT_OES), tex::RGBA);
            assert_eq!(tex::executor_format(format, tex::UNSIGNED_BYTE), format);
        }
        assert_eq!(tex::executor_format(tex::RG, tex::HALF_FLOAT_OES), tex::RG);
    }

    #[test]
    fn texture_rg_pairs() {
        // GL_EXT_texture_rg: RED and RG of bytes and half floats, stored
        // sized in WebGL 2, and packed from RGBA8 reads as their red (and
        // green) components.
        assert_eq!(tex::bytes_per_pixel(tex::RED, tex::UNSIGNED_BYTE), Some(1));
        assert_eq!(tex::bytes_per_pixel(tex::RG, tex::HALF_FLOAT_OES), Some(4));
        assert_eq!(tex::internal_format(tex::RED, tex::UNSIGNED_BYTE), fb::R8);
        assert_eq!(tex::internal_format(tex::RG, tex::UNSIGNED_BYTE), fb::RG8);
        assert_eq!(tex::internal_format(tex::RED, tex::HALF_FLOAT_OES), fb::R16F);
        assert_eq!(tex::internal_format(tex::RG, tex::HALF_FLOAT_OES), fb::RG16F);
        assert!(tex::executor_pair(tex::RG, tex::HALF_FLOAT_OES));
        assert!(!tex::executor_pair(tex::RGB, tex::HALF_FLOAT_OES));
        let mut out = [0u8; 2];
        tex::pack_rgba8(&[10, 20, 30, 40], tex::RG, tex::UNSIGNED_BYTE, &mut out);
        assert_eq!(out, [10, 20]);
        tex::pack_rgba8(&[10, 20, 30, 40], tex::RED, tex::UNSIGNED_BYTE, &mut out[..1]);
        assert_eq!(out[0], 10);
        assert!(!tex::copy_converts((tex::RGBA, tex::UNSIGNED_BYTE), (tex::RED, tex::UNSIGNED_BYTE)));
        assert!(tex::copy_converts((tex::RGB, tex::UNSIGNED_SHORT_5_6_5), (tex::RG, tex::UNSIGNED_BYTE)));
    }

    #[test]
    fn read_pixels_type_round_trips_and_is_checked() {
        let mut buf = [0u8; 256];
        let mut e = Encoder::new(&mut buf, 3);
        e.read_pixels(1, 2, 3, 4, tex::FLOAT, 5).unwrap();
        let n = e.finish().unwrap();
        let cmds: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(cmds, [Command::ReadPixels { x: 1, y: 2, w: 3, h: 4, type_: tex::FLOAT, buffer: 5 }]);
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + READ_PIXELS_PAYLOAD_SIZE as usize);
        // Any other type is a bad field, HALF_FLOAT_OES included: the
        // executor reads floating-point buffers as floats only.
        for bad in [tex::HALF_FLOAT_OES, tex::UNSIGNED_SHORT_4_4_4_4, 0] {
            let mut buf = [0u8; 256];
            let mut e = Encoder::new(&mut buf, 3);
            e.read_pixels(0, 0, 1, 1, bad, 0).unwrap();
            let n = e.finish().unwrap();
            let r: Result<Vec<_>, _> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(r.err(), Some(StreamError::BadField { op: Op::ReadPixels as u16 }), "{bad:#x}");
        }
    }

    #[test]
    fn half_float_pairs_follow_oes_texture_half_float() {
        // OES_texture_half_float Table 3.4: all five formats, two bytes a
        // component.
        for (format, bytes) in [(tex::RGBA, 8), (tex::RGB, 6), (tex::LUMINANCE_ALPHA, 4), (tex::LUMINANCE, 2), (tex::ALPHA, 2)] {
            assert_eq!(tex::bytes_per_pixel(format, tex::HALF_FLOAT_OES), Some(bytes), "{format:#x}");
        }
        assert!(tex::TYPES.contains(&tex::HALF_FLOAT_OES));
        assert_eq!(tex::bytes_per_pixel(tex::RGBA, tex::FLOAT), None);
        assert_eq!(tex::component_bits(tex::LUMINANCE_ALPHA, tex::HALF_FLOAT_OES), Some([16, 0, 0, 16]));
        // WebGL 2 spells the type HALF_FLOAT, and renders only to a sized
        // RGBA16F image.
        assert_eq!(tex::webgl_type(tex::HALF_FLOAT_OES), 0x140B);
        assert_eq!(tex::webgl_type(tex::UNSIGNED_BYTE), tex::UNSIGNED_BYTE);
        assert_eq!(tex::internal_format(tex::RGBA, tex::HALF_FLOAT_OES), fb::RGBA16F);
        assert_eq!(tex::internal_format(tex::RGB, tex::HALF_FLOAT_OES), tex::RGB);
        assert_eq!(tex::internal_format(tex::RGBA, tex::UNSIGNED_BYTE), tex::RGBA);
        assert!(tex::executor_pair(tex::RGBA, tex::HALF_FLOAT_OES));
        assert!(!tex::executor_pair(tex::RGB, tex::HALF_FLOAT_OES));
        assert!(!tex::executor_pair(tex::LUMINANCE, tex::HALF_FLOAT_OES));
        assert!(tex::executor_pair(tex::LUMINANCE, tex::UNSIGNED_BYTE));
        assert_eq!(REQUIRED_EXTENSIONS, ["EXT_color_buffer_float"]);
    }

    #[test]
    fn half_conversion_rounds_to_nearest_even() {
        let cases: [(f32, u16); 12] = [
            (0.0, 0x0000),
            (-0.0, 0x8000),
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (0.5, 0x3800),
            (65504.0, 0x7bff),
            (65520.0, 0x7c00), // rounds up past the largest half
            (1.0e9, 0x7c00),
            (f32::INFINITY, 0x7c00),
            (5.960_464_5e-8, 0x0001), // the smallest subnormal
            (6.103_515_6e-5, 0x0400), // the smallest normal
            (1.0 + 1.0 / 2048.0, 0x3c00), // a tie rounds to even
        ];
        for (v, h) in cases {
            assert_eq!(tex::f32_to_half(v), h, "{v}");
        }
        assert_eq!(tex::f32_to_half(1.0 + 3.0 / 2048.0), 0x3c02, "a tie rounds to even, up");
        assert!(tex::half_to_f32(tex::f32_to_half(f32::NAN)).is_nan());
        // Every finite half survives the round trip.
        for h in 0..=0xffffu16 {
            if h & 0x7c00 == 0x7c00 {
                continue;
            }
            assert_eq!(tex::f32_to_half(tex::half_to_f32(h)), h, "{h:#06x}");
        }
        assert_eq!(tex::half_to_f32(0x3555), 0.333_251_95);
    }

    #[test]
    fn image_ops_round_trip() {
        let desc = ImageDesc { width: 64, height: 32, format: tex::RGBA, type_: tex::UNSIGNED_SHORT_4_4_4_4 };
        let cmds = [
            Command::ImageCreate(ImageCreate {
                image: 7, kind: img::TEXTURE, object: 3, face: tex::CUBE_MAP_POSITIVE_X + 2, level: 1, desc,
            }),
            Command::ImageRelease { image: 7 },
            Command::ImageExport { image: 7, to: 12 },
            Command::ImageImport { image: 2, from: 11, source: 7, desc },
            Command::TextureFromImage { texture: 9, image: 2 },
            Command::RenderbufferFromImage { renderbuffer: 4, image: 2 },
            Command::TextureOrphan { texture: 3 },
            Command::TextureKeep(TextureKeep { texture: 3, face: tex::TEXTURE_2D, level: 2, desc }),
        ];
        let mut buf = [0u8; 512];
        let mut e = Encoder::new(&mut buf, 6);
        for c in &cmds {
            e.command(c).unwrap();
        }
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(got, cmds);
        assert_eq!(n, STREAM_HEADER_SIZE + 8 * RECORD_HEADER_SIZE + 36 + 4 + 8 + 28 + 8 + 8 + 4 + 28);
    }

    #[test]
    fn record_flags_only_copy_flip_y_on_copies() {
        // Version 18: COPY_FLIP_Y round-trips on the two copies; any other
        // flag, or any flag on another op, is refused.
        let copy = TextureCopy {
            texture: 4, face: tex::TEXTURE_2D, level: 0, internalformat: tex::RGBA, x: 0, y: 0, width: 2,
            height: 2, flip_y: true,
        };
        let mut buf = [0u8; 128];
        let mut e = Encoder::new(&mut buf, 9);
        e.command(&Command::TextureCopy(copy)).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        let n = e.finish().unwrap();
        let decoded: Vec<_> = decode(&buf[..n]).unwrap().records.collect::<Result<_, _>>().unwrap();
        assert_eq!(decoded[0], Command::TextureCopy(copy));
        let flags_at = STREAM_HEADER_SIZE + 2;
        assert_eq!(u16::from_le_bytes([buf[flags_at], buf[flags_at + 1]]), COPY_FLIP_Y);
        let mut other_flag = buf[..n].to_vec();
        other_flag[flags_at] = 2;
        let r: Vec<_> = decode(&other_flag).unwrap().records.collect();
        assert_eq!(r[0], Err(StreamError::BadField { op: Op::TextureCopy as u16 }));
        let clear_flags = STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + TEXTURE_COPY_PAYLOAD_SIZE as usize + 2;
        let mut flagged_clear = buf[..n].to_vec();
        flagged_clear[clear_flags] = 1;
        let r: Vec<_> = decode(&flagged_clear).unwrap().records.collect();
        assert_eq!(r[1], Err(StreamError::BadField { op: Op::Clear as u16 }));
    }

    #[test]
    fn encoder_reports_overflow() {
        let mut buf = [0u8; 16];
        let mut e = Encoder::new(&mut buf, 7);
        assert_eq!(e.viewport(0, 0, 1, 1), Err(StreamError::Overflow));
        assert_eq!(e.finish(), Err(StreamError::Overflow));
    }
}
