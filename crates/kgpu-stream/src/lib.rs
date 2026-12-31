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
//! Version 25 adds `FramebufferTexels`, which gives every sample of each
//! pixel of a framebuffer the texel of an upload. OpenGL ES 3.0 writes a
//! multisampled image only with a draw or a clear (a blit into one is an
//! error, ES 3.0.6 §4.3.3), so no record of version 24 gives one the
//! contents it had; a machine checkpoint writes this record for each
//! multisampled image of a context (`gpu-executor`'s `carry`).
//!
//! Version 24 begins OpenGL ES 3.0. Decoders accept every version from
//! `KGPU_STREAM_MIN_VERSION` to `KGPU_STREAM_VERSION`: a GL program links
//! the driver statically, so programs already linked keep writing version
//! 23 streams, and they must keep running. A version never changes the
//! encoding of a record an earlier accepted version defined; it only adds
//! records, which a stream of an earlier version must not contain.
//! Version 24 also adds OpenGL ES 3.0's unsigned and non-square matrix
//! uniform types to `uni::TYPES` (`uni::since`): a program's interface
//! table may name one only in a version 24 stream
//! (`prog::Interface::since`), and an upload must match its table.
//! Records version 24 adds report it in `Op::since`, and the decoder
//! refuses one in an older stream (`StreamError::RecordTooNew`). They are
//! `RequireEs3Limits`; the integer arrays and current values
//! (`AttribIPointer`, `AttribCurrentI`, of `vtx::INTEGER_TYPES`); the
//! instance divisor (`AttribDivisor`); the instanced draws
//! (`DrawInstanced`, `DrawIndexedInstanced`); `ProgramCreateEs3`, a
//! program whose interface table also names the vertex outputs it captures
//! in transform feedback, which WebGL 2 must learn before its link, and
//! its uniform blocks (`prog::Interface`); `UniformBufferBind`, the range
//! of a buffer a uniform block reads in the next draw; copies between buffer stores (`BufferCopy`); and
//! reads of the bound target into a buffer's store (`ReadPixelsToBuffer`, a
//! pixel pack buffer); and OpenGL ES 3.0's image specifications
//! (`TexImage`, `TexSubImage`), which take its sized internal formats
//! (`tex::SIZED`, `tex::SIZED_PAIRS`) and a depth; and `TextureBindBlack`,
//! the (0, 0, 0, 1) texture of an integer or shadow sampler's kind
//! (`uni::SampleKind`). Version 24 also lets `BufferData` name OpenGL ES
//! 3.0's READ and COPY usages (`buf::USAGES`, `buf::usage_since`), and
//! adds its sampler types to `uni::TYPES`. Its 3D and 2D array textures
//! are version 24's too: `TextureCreate` names their targets only there
//! (`tex::target_since`), `TexImage` and `TexSubImage` carry their images
//! of any depth (`tex::max_depth`), `TexCopySub` copies the bound color
//! buffer into one of their layers, `TextureCopy` may name a sized color
//! format, `TextureCopySub` and `TexCopySub` may name an
//! `tex::ES3_COPY_PAIRS` pair on both sides, and `TextureParam` names
//! `tex::TEXTURE_WRAP_R` and OpenGL ES 3.0's base and maximum levels,
//! levels of detail (the value word then a float's bits,
//! `tex::param_is_float`) and depth comparison (`tex::param_since`).
//! `TexStorage` gives a texture all its levels at once and makes it
//! immutable. OpenGL ES 3.0's sampler objects are version 24's too:
//! `SamplerCreate`, `SamplerDestroy`, `SamplerParam` (each parameter a
//! sampler object has, `tex::sampler_param`) and `SamplerBind`, which
//! makes a unit sample with one in later draws. `TexSubImageFromBuffer`
//! replaces a region of any image from a buffer object's store (a pixel
//! unpack buffer) laid out by OpenGL ES 3.0's unpack parameters
//! (`tex::unpack_end`).
//! OpenGL ES 3.0's framebuffers are version 24's too: `FramebufferAttach`
//! names color attachments 1 to 3 (`fb::attachment_since`) and any level
//! of its target, `FramebufferAttachLayer` attaches a layer of a 3D or 2D
//! array texture's level, `FramebufferBuffers` sets a framebuffer
//! object's draw buffers and read buffer, `ClearBuffer` clears one buffer
//! (`glClearBuffer*`), `RenderbufferStorage` takes
//! `fb::ES3_RENDERBUFFER_FORMATS` (`fb::renderbuffer_format_since`), and
//! `ReadPixels` and `ReadPixelsToBuffer` read OpenGL ES 3.0's integer and
//! `RGB10_A2` pairs (`fb::read_type_since`). Reads, copies and clears
//! still name the one bound target: the guest driver binds its read
//! framebuffer before a read or copy and its draw framebuffer before a
//! draw or clear. `BlitFramebuffer` names both of its framebuffers
//! instead (0 for the bound surface), so a blit leaves the bound target
//! as it was, and a resolve onto a framebuffer stored the other way up
//! names the single-sampled images it resolves into first
//! (`BlitResolve`); `InvalidateFramebuffer` names its framebuffer the
//! same way;
//! and `RenderbufferStorageMultisample` gives a renderbuffer multisampled
//! storage of `limits::MAX_SAMPLES` or fewer samples, never of an integer
//! format (`fb::is_integer`).
//! OpenGL ES 3.0's transform feedback is version 24's too: `FeedbackDraw`
//! draws while capturing the program's varyings into buffer ranges the
//! guest driver computes from its model of the session, and
//! `AttribDetach` leaves an array reading no buffer, since WebGL 2 refuses
//! a capture into a buffer bound anywhere else.
//! OpenGL ES 3.0's occlusion queries are version 24's too: `QueryBegin`
//! makes a query of a `query::TARGETS` target active, and `QueryEnd` ends
//! it and names where its result goes, a WRITE entry shaped like
//! `BufferRead`'s (`query::RESULT_BYTES`), or nowhere (`query::NO_RESULT`).
//! Only rendering can answer an occlusion query, so the executor writes
//! the result once the GPU has run the query's draws, before the
//! submission that ended it retires. Transform feedback's primitive count
//! needs no record: the guest driver knows it at each draw.
//! Multisampled windows are version 24's too: `SurfaceBoMultisample` is
//! `SurfaceBo` with a sample count, which gives the window multisampled
//! color, depth and stencil storage keyed by its anchor, the target of
//! every draw and clear while the window is bound; and `SurfaceResolve`
//! resolves that storage into the window's color BO, which reads and
//! copies of the window then read and a swap hands over. `SurfaceBo`
//! keeps its encoding, and the `Command::SurfaceBo` of a sample count
//! other than 0 encodes as `SurfaceBoMultisample`.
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

/// The version this crate's encoder writes.
pub const KGPU_STREAM_VERSION: u16 = 25;
/// The oldest version decoders accept (see the version 24 note above).
pub const KGPU_STREAM_MIN_VERSION: u16 = 23;

/// `SurfaceCreate`'s color formats (stream version 18).
pub const SURFACE_RGBA8: u8 = 0;
pub const SURFACE_RGB8: u8 = 1;
/// `TextureCopy`'s, `TextureCopySub`'s and `TexCopySub`'s record flag:
/// copy the rows of the source rectangle reversed (a window surface's,
/// stored top row first; stream version 18).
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
/// `SurfaceBo`'s two words and bit counts, then the sample count and one
/// zero byte (version 24).
pub const SURFACE_BO_MULTISAMPLE_PAYLOAD_SIZE: u32 = 12;
pub const SURFACE_RESOLVE_PAYLOAD_SIZE: u32 = 4;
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
pub const ATTRIB_I_POINTER_PAYLOAD_SIZE: u32 = 24;
pub const ATTRIB_CURRENT_I_PAYLOAD_SIZE: u32 = 24;
pub const ATTRIB_DIVISOR_PAYLOAD_SIZE: u32 = 8;
pub const DRAW_INSTANCED_PAYLOAD_SIZE: u32 = 16;
pub const DRAW_INDEXED_INSTANCED_PAYLOAD_SIZE: u32 = 24;
/// `ProgramCreate`'s six words, then `varyings`, `mode` and `blocks`.
pub const PROGRAM_CREATE_ES3_PAYLOAD_SIZE: u32 = 36;
pub const UNIFORM_BUFFER_BIND_PAYLOAD_SIZE: u32 = 16;
pub const BUFFER_COPY_PAYLOAD_SIZE: u32 = 20;
pub const READ_PIXELS_TO_BUFFER_PAYLOAD_SIZE: u32 = 36;
pub const TEX_IMAGE_PAYLOAD_SIZE: u32 = 44;
pub const TEX_SUB_IMAGE_PAYLOAD_SIZE: u32 = 52;
pub const TEXTURE_BIND_BLACK_PAYLOAD_SIZE: u32 = 12;
pub const TEX_COPY_SUB_PAYLOAD_SIZE: u32 = 56;
pub const TEX_SUB_IMAGE_FROM_BUFFER_PAYLOAD_SIZE: u32 = 64;
pub const TEX_STORAGE_PAYLOAD_SIZE: u32 = 28;
pub const SAMPLER_CREATE_PAYLOAD_SIZE: u32 = 4;
pub const SAMPLER_DESTROY_PAYLOAD_SIZE: u32 = 4;
pub const SAMPLER_PARAM_PAYLOAD_SIZE: u32 = 12;
pub const SAMPLER_BIND_PAYLOAD_SIZE: u32 = 8;
pub const FRAMEBUFFER_ATTACH_LAYER_PAYLOAD_SIZE: u32 = 20;
pub const FRAMEBUFFER_BUFFERS_PAYLOAD_SIZE: u32 = 12;
pub const CLEAR_BUFFER_PAYLOAD_SIZE: u32 = 36;
pub const BLIT_FRAMEBUFFER_PAYLOAD_SIZE: u32 = 68;
pub const INVALIDATE_FRAMEBUFFER_PAYLOAD_SIZE: u32 = 24;
pub const RENDERBUFFER_STORAGE_MULTISAMPLE_PAYLOAD_SIZE: u32 = 20;
pub const FRAMEBUFFER_TEXELS_PAYLOAD_SIZE: u32 = 28;
pub const ATTRIB_DETACH_PAYLOAD_SIZE: u32 = 4;
/// Five words, then `draw::FEEDBACK_POINTS` ranges of three.
pub const FEEDBACK_DRAW_PAYLOAD_SIZE: u32 = 4 * (5 + 3 * draw::FEEDBACK_POINTS as u32);
pub const QUERY_BEGIN_PAYLOAD_SIZE: u32 = 4;
pub const QUERY_END_PAYLOAD_SIZE: u32 = 8;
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
const _: () = assert!(TEX_SUB_IMAGE_FROM_BUFFER_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);
const _: () = assert!(SET_STATE_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);
const _: () = assert!(TEXTURE_COPY_SUB_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);
const _: () = assert!(FEEDBACK_DRAW_PAYLOAD_SIZE <= MAX_PAYLOAD_SIZE);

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
    pub const GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: u32 = 0x8C80;
    pub const GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: u32 = 0x8C8A;
    pub const GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: u32 = 0x8C8B;
    pub const GL_MAX_UNIFORM_BUFFER_BINDINGS: u32 = 0x8A2F;
    pub const GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT: u32 = 0x8A34;
    pub const GL_MAX_DRAW_BUFFERS: u32 = 0x8824;
    pub const GL_MAX_COLOR_ATTACHMENTS: u32 = 0x8CDF;
    pub const GL_MAX_SAMPLES: u32 = 0x8D57;
    pub const GL_MAX_VERTEX_UNIFORM_BLOCKS: u32 = 0x8A2B;
    pub const GL_MAX_FRAGMENT_UNIFORM_BLOCKS: u32 = 0x8A2D;
    pub const GL_MAX_COMBINED_UNIFORM_BLOCKS: u32 = 0x8A2E;
    pub const GL_MAX_UNIFORM_BLOCK_SIZE: u32 = 0x8A30;
    pub const GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: u32 = 0x8A31;
    pub const GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: u32 = 0x8A33;
    pub const GL_MAX_TEXTURE_LOD_BIAS: u32 = 0x84FD;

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
    /// The uniform vectors a stage's swizzle uniform takes in a shader an
    /// OpenGL ES 3.0 context compiled (`kandelo_glsl::SWIZZLE_UNIFORMS`,
    /// `SWIZZLE_VECTORS`): 16 swizzle codes, one per sampler element the
    /// stage may use, since WebGL 2 has no texture swizzle and the emitted
    /// shader applies it. ES 2.0 contexts have no swizzle and no such
    /// uniform.
    pub const SWIZZLE_UNIFORM_VECTORS: i32 = 2;
    /// What an OpenGL ES 3.0 context reports: ES 3.0's minimums (ES 3.0.6
    /// Tables 6.32, 6.33), which GLSL ES 3.00 programs may assume. The
    /// renderer must offer the reserved vectors and the swizzle uniform's
    /// beyond them (`REQUIRED_LIMITS_ES3`), which WebGL 2 alone does not
    /// promise.
    pub const MAX_VERTEX_UNIFORM_VECTORS_ES3: i32 = 256;
    pub const MAX_FRAGMENT_UNIFORM_VECTORS_ES3: i32 = 224;
    pub const MAX_VARYING_VECTORS: i32 = 15;
    /// What an OpenGL ES 3.0 context reports for transform feedback: ES
    /// 3.0's minimums (ES 3.0.6 Table 6.36), which WebGL 2 also sets as its
    /// own, so a renderer the executor serves meets them
    /// (`REQUIRED_LIMITS_ES3` checks it). The guest driver's link refuses a
    /// program that would capture more (`kandelo_glsl`'s linker).
    pub const MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS: i32 = 64;
    pub const MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS: i32 = 4;
    pub const MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS: i32 = 4;
    /// What an OpenGL ES 3.0 context reports for its indexed uniform
    /// buffer bindings: ES 3.0's minimum (ES 3.0.6 Table 6.33), which WebGL
    /// 2 shares (`REQUIRED_LIMITS_ES3` checks it).
    pub const MAX_UNIFORM_BUFFER_BINDINGS: i32 = 24;
    /// The uniform buffer offset alignment an OpenGL ES 3.0 context
    /// reports: the largest ES 3.0 allows (ES 3.0.6 Table 6.33's value is
    /// a maximum). Alignments are powers of two, so an offset aligned to
    /// it is aligned to any renderer's smaller one, which
    /// `REQUIRED_LIMITS_ES3` checks.
    pub const UNIFORM_BUFFER_OFFSET_ALIGNMENT: i32 = 256;
    /// The uniform blocks an OpenGL ES 3.0 context's shaders may use, and
    /// the largest block, in bytes: ES 3.0's minimums (ES 3.0.6 Tables
    /// 6.32, 6.33), which WebGL 2 shares (`REQUIRED_LIMITS_ES3` checks
    /// them). The guest driver's link refuses a program past them
    /// (`kandelo_glsl::check`, whose values these equal). No emitted
    /// shader declares a block of the driver's own.
    pub const MAX_VERTEX_UNIFORM_BLOCKS: i32 = 12;
    pub const MAX_FRAGMENT_UNIFORM_BLOCKS: i32 = 12;
    pub const MAX_COMBINED_UNIFORM_BLOCKS: i32 = 24;
    pub const MAX_UNIFORM_BLOCK_SIZE: i32 = 16384;
    /// The words of uniforms a stage may read, in its blocks and its
    /// default block, by ES 3.0.6 Table 6.32's formula over the values
    /// above: `MAX_*_UNIFORM_BLOCKS * MAX_UNIFORM_BLOCK_SIZE / 4` plus the
    /// stage's default-block components (4 per uniform vector).
    pub const MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS: i32 =
        MAX_VERTEX_UNIFORM_BLOCKS * MAX_UNIFORM_BLOCK_SIZE / 4 + 4 * MAX_VERTEX_UNIFORM_VECTORS_ES3;
    pub const MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS: i32 =
        MAX_FRAGMENT_UNIFORM_BLOCKS * MAX_UNIFORM_BLOCK_SIZE / 4 + 4 * MAX_FRAGMENT_UNIFORM_VECTORS_ES3;
    /// The draw buffers and color attachment points an OpenGL ES 3.0
    /// context reports: ES 3.0's minimums (ES 3.0.6 Table 6.28), which
    /// WebGL 2 shares and GLSL ES 3.00's `gl_MaxDrawBuffers` assumes.
    pub const MAX_DRAW_BUFFERS: i32 = 4;
    pub const MAX_COLOR_ATTACHMENTS: i32 = 4;
    /// The most samples a multisampled renderbuffer has, which an OpenGL
    /// ES 3.0 context reports: ES 3.0's minimum (ES 3.0.6 Table 6.35),
    /// fixed on every engine so a program sees one value. The renderer
    /// must offer it (`REQUIRED_LIMITS_ES3`). The guest driver allocates
    /// exactly this many for any request of 1 to `MAX_SAMPLES` (ES 3.0.6
    /// §4.4.2.1 lets an implementation round a count up), and reports it as
    /// the only count of each format (`glGetInternalformativ`).
    pub const MAX_SAMPLES: i32 = 4;
    /// The largest 3D texture and the most 2D array texture layers an
    /// OpenGL ES 3.0 context reports: ES 3.0's minimums (ES 3.0.6 Table
    /// 6.30), which WebGL 2 promises as its own minimums, so no renderer
    /// check backs them. They bound `glTexImage3D` in the guest driver and
    /// every 3D and array image record in the executor (`tex::max_depth`).
    pub const MAX_3D_TEXTURE_SIZE: i32 = 256;
    /// The level-of-detail bias an OpenGL ES 3.0 context reports and its
    /// emitted shaders clamp each lookup's bias to
    /// (`kandelo_glsl::check::MAX_TEXTURE_LOD_BIAS`). The renderer must
    /// clamp no sooner (`REQUIRED_LIMITS_ES3`): WebKit in the iOS
    /// Simulator reports 14, the smallest of the engines.
    pub const MAX_TEXTURE_LOD_BIAS: i32 = 14;
    pub const MAX_ARRAY_TEXTURE_LAYERS: i32 = 256;
    /// The aliased point size range. Its top is the lowest the three
    /// engines report (Firefox 155 on Apple GPUs: 1..64; WebKit: 1..511;
    /// Chromium's SwiftShader: 1..1023). GLES 2.0 requires only 1.
    pub const ALIASED_POINT_SIZE_RANGE: [i32; 2] = [1, 64];
    pub const ALIASED_LINE_WIDTH_RANGE: [i32; 2] = [1, 1];
}

/// Texture objects as the stream carries them: targets, faces, the pixel
/// formats and types an upload may use, and the parameters a texture has.
/// Every value is the OpenGL ES 2.0 enumerant, or OpenGL ES 3.0's for what
/// it adds (stream version 24), which WebGL 2 shares.
///
/// WHY here: the guest driver validates every GL call against GLES 2.0 and
/// the executor checks every record against the same tables before a
/// backend sees it, so both read one definition.
pub mod tex {
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    /// OpenGL ES 3.0's 3D and 2D array targets (ES 3.0.6 §3.8.1), which
    /// its samplers name (`uni::sampler`) and a version 24 `TextureCreate`
    /// may name (`target_since`). Each has one image per level, of
    /// `width`x`height`x`depth` texels: a 3D image's depth is its third
    /// dimension, an array image's its layer count.
    pub const TEXTURE_3D: u32 = 0x806F;
    pub const TEXTURE_2D_ARRAY: u32 = 0x8C1A;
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
    /// compare as converting, except that an `ES3_COPY_PAIRS` pair named on
    /// both sides is one copy that converts nothing.
    pub fn copy_converts(source: (u32, u32), dest: (u32, u32)) -> bool {
        if source == dest && ES3_COPY_PAIRS.contains(&dest) {
            return false;
        }
        let (Some(from), Some(to)) = (component_bits(source.0, source.1), component_bits(dest.0, dest.1)) else {
            return true;
        };
        from.iter().zip(&to).any(|(&f, &t)| t != 0 && f != t)
    }

    /// The pairs a copy into an OpenGL ES 3.0 sized image names for
    /// itself and its color buffer when the two hold other than unsigned
    /// normalized values of a GLES 2.0 pair: ES 3.0.6 Table 3.15's
    /// `ReadPixels` pairs for 10-bit normalized fixed point and for signed
    /// and unsigned integers, and `GL_EXT_color_buffer_float`'s RGBA FLOAT
    /// for floating point. A pair says nothing of component sizes, which
    /// the guest driver matches exactly before it sends a copy (ES 3.0.6
    /// §3.8.5), so a copy names the same pair on both sides and WebGL 2
    /// makes it as one copy, refusing any mismatch itself.
    pub const ES3_COPY_PAIRS: [(u32, u32); 4] =
        [(RGBA, UNSIGNED_INT_2_10_10_10_REV), (RGBA_INTEGER, INT), (RGBA_INTEGER, UNSIGNED_INT), (RGBA, FLOAT)];

    /// The first stream version whose copies may name a sized format or an
    /// `ES3_COPY_PAIRS` pair.
    pub const SIZED_COPIES_SINCE: u16 = 24;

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

    // OpenGL ES 3.0's pixel types (ES 3.0.6 Table 3.4) and formats (Table
    // 3.5) beyond GLES 2.0's, which WebGL 2 shares.
    pub const BYTE: u32 = 0x1400;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;
    pub const UNSIGNED_INT_24_8: u32 = 0x84FA;
    pub const UNSIGNED_INT_10F_11F_11F_REV: u32 = 0x8C3B;
    pub const UNSIGNED_INT_5_9_9_9_REV: u32 = 0x8C3E;
    /// A 32-bit float depth and 8 stencil bits in 24 more: 8 bytes, with
    /// no GL data type of its own (Table 3.4).
    pub const FLOAT_32_UNSIGNED_INT_24_8_REV: u32 = 0x8DAD;
    pub const RED_INTEGER: u32 = 0x8D94;
    pub const RG_INTEGER: u32 = 0x8228;
    pub const RGB_INTEGER: u32 = 0x8D98;
    pub const RGBA_INTEGER: u32 = 0x8D99;
    pub const DEPTH_COMPONENT: u32 = 0x1902;
    pub const DEPTH_STENCIL: u32 = 0x84F9;
    /// The format of stencil indices alone. No OpenGL ES 3.0 upload takes
    /// it (ES 3.1 §8.4.2 pairs it with `UNSIGNED_BYTE`); a
    /// `FramebufferTexels` record does.
    pub const STENCIL_INDEX: u32 = 0x1901;

    /// ES 3.0.6 Table 3.4: every pixel type an OpenGL ES 3.0 upload names.
    pub const ES3_TYPES: [u32; 16] = [
        UNSIGNED_BYTE,
        BYTE,
        UNSIGNED_SHORT,
        SHORT,
        UNSIGNED_INT,
        INT,
        HALF_FLOAT,
        FLOAT,
        UNSIGNED_SHORT_5_6_5,
        UNSIGNED_SHORT_4_4_4_4,
        UNSIGNED_SHORT_5_5_5_1,
        UNSIGNED_INT_2_10_10_10_REV,
        UNSIGNED_INT_24_8,
        UNSIGNED_INT_10F_11F_11F_REV,
        UNSIGNED_INT_5_9_9_9_REV,
        FLOAT_32_UNSIGNED_INT_24_8_REV,
    ];
    /// ES 3.0.6 Table 3.5: every pixel format an OpenGL ES 3.0 upload names.
    pub const ES3_FORMATS: [u32; 13] = [
        DEPTH_COMPONENT,
        DEPTH_STENCIL,
        RED,
        RG,
        RGB,
        RGBA,
        LUMINANCE,
        ALPHA,
        LUMINANCE_ALPHA,
        RED_INTEGER,
        RG_INTEGER,
        RGB_INTEGER,
        RGBA_INTEGER,
    ];

    /// What a sized internal format's texels hold: the component
    /// resolution prefixes of ES 3.0.6 Tables 3.13 and 3.14 (none: unsigned
    /// normalized; `s`, `f`, `i`, `ui`), and depth or depth and stencil.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        Unorm,
        Snorm,
        Float,
        Int,
        Uint,
        Depth,
        DepthStencil,
    }

    /// One sized internal format (ES 3.0.6 Tables 3.13 and 3.14).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Sized {
        pub internalformat: u32,
        /// Its base internal format: `RED`, `RG`, `RGB`, `RGBA`,
        /// `DEPTH_COMPONENT` or `DEPTH_STENCIL`.
        pub base: u32,
        pub kind: Kind,
        /// Table 3.13's texture-filterable column. Depth formats have no
        /// such column: §3.8.13 lets them filter only while they compare.
        pub filterable: bool,
        /// Table 3.13's color-renderable column: OpenGL ES 3.0 itself,
        /// without `EXT_color_buffer_float`.
        pub color_renderable: bool,
        /// Red, green, blue and alpha bits (Table 3.13's minimums, which
        /// are the formats' own sizes; `RGB9_E5`'s shared exponent is not
        /// counted).
        pub bits: [u8; 4],
        pub depth_bits: u8,
        pub stencil_bits: u8,
        /// Its colors are sRGB-encoded (§3.8.16).
        pub srgb: bool,
    }

    const fn color(
        internalformat: u32,
        base: u32,
        kind: Kind,
        filterable: bool,
        color_renderable: bool,
        bits: [u8; 4],
    ) -> Sized {
        Sized {
            internalformat, base, kind, filterable, color_renderable, bits, depth_bits: 0, stencil_bits: 0,
            srgb: false,
        }
    }

    const fn depth(internalformat: u32, base: u32, depth_bits: u8, stencil_bits: u8) -> Sized {
        let kind = if stencil_bits == 0 { Kind::Depth } else { Kind::DepthStencil };
        Sized {
            internalformat, base, kind, filterable: false, color_renderable: false, bits: [0; 4], depth_bits,
            stencil_bits, srgb: false,
        }
    }

    const fn srgb(s: Sized) -> Sized {
        Sized { srgb: true, ..s }
    }

    pub const R8: u32 = 0x8229;
    pub const R8_SNORM: u32 = 0x8F94;
    pub const RG8: u32 = 0x822B;
    pub const RG8_SNORM: u32 = 0x8F95;
    pub const RGB8: u32 = 0x8051;
    pub const RGB8_SNORM: u32 = 0x8F96;
    pub const RGB565: u32 = 0x8D62;
    pub const RGBA4: u32 = 0x8056;
    pub const RGB5_A1: u32 = 0x8057;
    pub const RGBA8: u32 = 0x8058;
    pub const RGBA8_SNORM: u32 = 0x8F97;
    pub const RGB10_A2: u32 = 0x8059;
    pub const RGB10_A2UI: u32 = 0x906F;
    pub const SRGB8: u32 = 0x8C41;
    pub const SRGB8_ALPHA8: u32 = 0x8C43;
    pub const R16F: u32 = 0x822D;
    pub const RG16F: u32 = 0x822F;
    pub const RGB16F: u32 = 0x881B;
    pub const RGBA16F: u32 = 0x881A;
    pub const R32F: u32 = 0x822E;
    pub const RG32F: u32 = 0x8230;
    pub const RGB32F: u32 = 0x8815;
    pub const RGBA32F: u32 = 0x8814;
    pub const R11F_G11F_B10F: u32 = 0x8C3A;
    pub const RGB9_E5: u32 = 0x8C3D;
    pub const R8I: u32 = 0x8231;
    pub const R8UI: u32 = 0x8232;
    pub const R16I: u32 = 0x8233;
    pub const R16UI: u32 = 0x8234;
    pub const R32I: u32 = 0x8235;
    pub const R32UI: u32 = 0x8236;
    pub const RG8I: u32 = 0x8237;
    pub const RG8UI: u32 = 0x8238;
    pub const RG16I: u32 = 0x8239;
    pub const RG16UI: u32 = 0x823A;
    pub const RG32I: u32 = 0x823B;
    pub const RG32UI: u32 = 0x823C;
    pub const RGB8I: u32 = 0x8D8F;
    pub const RGB8UI: u32 = 0x8D7D;
    pub const RGB16I: u32 = 0x8D89;
    pub const RGB16UI: u32 = 0x8D77;
    pub const RGB32I: u32 = 0x8D83;
    pub const RGB32UI: u32 = 0x8D71;
    pub const RGBA8I: u32 = 0x8D8E;
    pub const RGBA8UI: u32 = 0x8D7C;
    pub const RGBA16I: u32 = 0x8D88;
    pub const RGBA16UI: u32 = 0x8D76;
    pub const RGBA32I: u32 = 0x8D82;
    pub const RGBA32UI: u32 = 0x8D70;
    pub const DEPTH_COMPONENT16: u32 = 0x81A5;
    pub const DEPTH_COMPONENT24: u32 = 0x81A6;
    pub const DEPTH_COMPONENT32F: u32 = 0x8CAC;
    pub const DEPTH24_STENCIL8: u32 = 0x88F0;
    pub const DEPTH32F_STENCIL8: u32 = 0x8CAD;

    /// Every sized internal format of OpenGL ES 3.0 (ES 3.0.6 Tables 3.13
    /// and 3.14), the one definition the guest driver's errors and the
    /// executor's checks read. WebGL 2 takes each of them with the same
    /// pairs (`SIZED_PAIRS`).
    pub const SIZED: [Sized; 54] = {
        use Kind::{Float as F, Int as I, Snorm as S, Uint as U, Unorm as N};
        [
            color(R8, RED, N, true, true, [8, 0, 0, 0]),
            color(R8_SNORM, RED, S, true, false, [8, 0, 0, 0]),
            color(RG8, RG, N, true, true, [8, 8, 0, 0]),
            color(RG8_SNORM, RG, S, true, false, [8, 8, 0, 0]),
            color(RGB8, RGB, N, true, true, [8, 8, 8, 0]),
            color(RGB8_SNORM, RGB, S, true, false, [8, 8, 8, 0]),
            color(RGB565, RGB, N, true, true, [5, 6, 5, 0]),
            color(RGBA4, RGBA, N, true, true, [4, 4, 4, 4]),
            color(RGB5_A1, RGBA, N, true, true, [5, 5, 5, 1]),
            color(RGBA8, RGBA, N, true, true, [8, 8, 8, 8]),
            color(RGBA8_SNORM, RGBA, S, true, false, [8, 8, 8, 8]),
            color(RGB10_A2, RGBA, N, true, true, [10, 10, 10, 2]),
            color(RGB10_A2UI, RGBA, U, false, true, [10, 10, 10, 2]),
            srgb(color(SRGB8, RGB, N, true, false, [8, 8, 8, 0])),
            srgb(color(SRGB8_ALPHA8, RGBA, N, true, true, [8, 8, 8, 8])),
            color(R16F, RED, F, true, false, [16, 0, 0, 0]),
            color(RG16F, RG, F, true, false, [16, 16, 0, 0]),
            color(RGB16F, RGB, F, true, false, [16, 16, 16, 0]),
            color(RGBA16F, RGBA, F, true, false, [16, 16, 16, 16]),
            color(R32F, RED, F, false, false, [32, 0, 0, 0]),
            color(RG32F, RG, F, false, false, [32, 32, 0, 0]),
            color(RGB32F, RGB, F, false, false, [32, 32, 32, 0]),
            color(RGBA32F, RGBA, F, false, false, [32, 32, 32, 32]),
            color(R11F_G11F_B10F, RGB, F, true, false, [11, 11, 10, 0]),
            color(RGB9_E5, RGB, F, true, false, [9, 9, 9, 0]),
            color(R8I, RED, I, false, true, [8, 0, 0, 0]),
            color(R8UI, RED, U, false, true, [8, 0, 0, 0]),
            color(R16I, RED, I, false, true, [16, 0, 0, 0]),
            color(R16UI, RED, U, false, true, [16, 0, 0, 0]),
            color(R32I, RED, I, false, true, [32, 0, 0, 0]),
            color(R32UI, RED, U, false, true, [32, 0, 0, 0]),
            color(RG8I, RG, I, false, true, [8, 8, 0, 0]),
            color(RG8UI, RG, U, false, true, [8, 8, 0, 0]),
            color(RG16I, RG, I, false, true, [16, 16, 0, 0]),
            color(RG16UI, RG, U, false, true, [16, 16, 0, 0]),
            color(RG32I, RG, I, false, true, [32, 32, 0, 0]),
            color(RG32UI, RG, U, false, true, [32, 32, 0, 0]),
            color(RGB8I, RGB, I, false, false, [8, 8, 8, 0]),
            color(RGB8UI, RGB, U, false, false, [8, 8, 8, 0]),
            color(RGB16I, RGB, I, false, false, [16, 16, 16, 0]),
            color(RGB16UI, RGB, U, false, false, [16, 16, 16, 0]),
            color(RGB32I, RGB, I, false, false, [32, 32, 32, 0]),
            color(RGB32UI, RGB, U, false, false, [32, 32, 32, 0]),
            color(RGBA8I, RGBA, I, false, true, [8, 8, 8, 8]),
            color(RGBA8UI, RGBA, U, false, true, [8, 8, 8, 8]),
            color(RGBA16I, RGBA, I, false, true, [16, 16, 16, 16]),
            color(RGBA16UI, RGBA, U, false, true, [16, 16, 16, 16]),
            color(RGBA32I, RGBA, I, false, true, [32, 32, 32, 32]),
            color(RGBA32UI, RGBA, U, false, true, [32, 32, 32, 32]),
            depth(DEPTH_COMPONENT16, DEPTH_COMPONENT, 16, 0),
            depth(DEPTH_COMPONENT24, DEPTH_COMPONENT, 24, 0),
            depth(DEPTH_COMPONENT32F, DEPTH_COMPONENT, 32, 0),
            depth(DEPTH24_STENCIL8, DEPTH_STENCIL, 24, 8),
            depth(DEPTH32F_STENCIL8, DEPTH_STENCIL, 32, 8),
        ]
    };

    /// The sized internal format `internalformat`, `None` for any other
    /// value.
    pub fn sized(internalformat: u32) -> Option<&'static Sized> {
        SIZED.iter().find(|s| s.internalformat == internalformat)
    }

    /// ES 3.0.6 Table 3.2: every valid (sized internal format, format,
    /// type) of an upload, with the bytes per pixel of the pair.
    pub const SIZED_PAIRS: [(u32, u32, u32, u32); 67] = [
        (RGBA8, RGBA, UNSIGNED_BYTE, 4),
        (RGB5_A1, RGBA, UNSIGNED_BYTE, 4),
        (RGBA4, RGBA, UNSIGNED_BYTE, 4),
        (SRGB8_ALPHA8, RGBA, UNSIGNED_BYTE, 4),
        (RGBA8_SNORM, RGBA, BYTE, 4),
        (RGBA4, RGBA, UNSIGNED_SHORT_4_4_4_4, 2),
        (RGB5_A1, RGBA, UNSIGNED_SHORT_5_5_5_1, 2),
        (RGB10_A2, RGBA, UNSIGNED_INT_2_10_10_10_REV, 4),
        (RGB5_A1, RGBA, UNSIGNED_INT_2_10_10_10_REV, 4),
        (RGBA16F, RGBA, HALF_FLOAT, 8),
        (RGBA32F, RGBA, FLOAT, 16),
        (RGBA16F, RGBA, FLOAT, 16),
        (RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE, 4),
        (RGBA8I, RGBA_INTEGER, BYTE, 4),
        (RGBA16UI, RGBA_INTEGER, UNSIGNED_SHORT, 8),
        (RGBA16I, RGBA_INTEGER, SHORT, 8),
        (RGBA32UI, RGBA_INTEGER, UNSIGNED_INT, 16),
        (RGBA32I, RGBA_INTEGER, INT, 16),
        (RGB10_A2UI, RGBA_INTEGER, UNSIGNED_INT_2_10_10_10_REV, 4),
        (RGB8, RGB, UNSIGNED_BYTE, 3),
        (RGB565, RGB, UNSIGNED_BYTE, 3),
        (SRGB8, RGB, UNSIGNED_BYTE, 3),
        (RGB8_SNORM, RGB, BYTE, 3),
        (RGB565, RGB, UNSIGNED_SHORT_5_6_5, 2),
        (R11F_G11F_B10F, RGB, UNSIGNED_INT_10F_11F_11F_REV, 4),
        (RGB9_E5, RGB, UNSIGNED_INT_5_9_9_9_REV, 4),
        (RGB16F, RGB, HALF_FLOAT, 6),
        (R11F_G11F_B10F, RGB, HALF_FLOAT, 6),
        (RGB9_E5, RGB, HALF_FLOAT, 6),
        (RGB32F, RGB, FLOAT, 12),
        (RGB16F, RGB, FLOAT, 12),
        (R11F_G11F_B10F, RGB, FLOAT, 12),
        (RGB9_E5, RGB, FLOAT, 12),
        (RGB8UI, RGB_INTEGER, UNSIGNED_BYTE, 3),
        (RGB8I, RGB_INTEGER, BYTE, 3),
        (RGB16UI, RGB_INTEGER, UNSIGNED_SHORT, 6),
        (RGB16I, RGB_INTEGER, SHORT, 6),
        (RGB32UI, RGB_INTEGER, UNSIGNED_INT, 12),
        (RGB32I, RGB_INTEGER, INT, 12),
        (RG8, RG, UNSIGNED_BYTE, 2),
        (RG8_SNORM, RG, BYTE, 2),
        (RG16F, RG, HALF_FLOAT, 4),
        (RG32F, RG, FLOAT, 8),
        (RG16F, RG, FLOAT, 8),
        (RG8UI, RG_INTEGER, UNSIGNED_BYTE, 2),
        (RG8I, RG_INTEGER, BYTE, 2),
        (RG16UI, RG_INTEGER, UNSIGNED_SHORT, 4),
        (RG16I, RG_INTEGER, SHORT, 4),
        (RG32UI, RG_INTEGER, UNSIGNED_INT, 8),
        (RG32I, RG_INTEGER, INT, 8),
        (R8, RED, UNSIGNED_BYTE, 1),
        (R8_SNORM, RED, BYTE, 1),
        (R16F, RED, HALF_FLOAT, 2),
        (R32F, RED, FLOAT, 4),
        (R16F, RED, FLOAT, 4),
        (R8UI, RED_INTEGER, UNSIGNED_BYTE, 1),
        (R8I, RED_INTEGER, BYTE, 1),
        (R16UI, RED_INTEGER, UNSIGNED_SHORT, 2),
        (R16I, RED_INTEGER, SHORT, 2),
        (R32UI, RED_INTEGER, UNSIGNED_INT, 4),
        (R32I, RED_INTEGER, INT, 4),
        (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT, 2),
        (DEPTH_COMPONENT24, DEPTH_COMPONENT, UNSIGNED_INT, 4),
        (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_INT, 4),
        (DEPTH_COMPONENT32F, DEPTH_COMPONENT, FLOAT, 4),
        (DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8, 4),
        (DEPTH32F_STENCIL8, DEPTH_STENCIL, FLOAT_32_UNSIGNED_INT_24_8_REV, 8),
    ];

    /// How many of `PIXEL_FORMATS`, from the first, are ES 3.0.6 Table
    /// 3.3's unsized rows: GLES 2.0's eight pairs, with the internal
    /// format equal to the format.
    pub const UNSIZED_PAIRS: usize = 8;

    /// The bytes per pixel of an OpenGL ES 3.0 upload of `format` and
    /// `type_` into an image of `internalformat`: a row of Table 3.2, or
    /// of Table 3.3 with `internalformat` equal to `format`. `None` for any
    /// other combination.
    pub fn es3_pixel_bytes(internalformat: u32, format: u32, type_: u32) -> Option<u32> {
        if let Some(&(_, _, _, bytes)) =
            SIZED_PAIRS.iter().find(|&&(i, f, t, _)| (i, f, t) == (internalformat, format, type_))
        {
            return Some(bytes);
        }
        PIXEL_FORMATS[..UNSIZED_PAIRS]
            .iter()
            .find(|&&(f, t, _)| internalformat == f && (f, t) == (format, type_))
            .map(|&(_, _, bytes)| bytes)
    }

    /// The bytes per pixel of `format` and `type_` when some image takes
    /// the pair in OpenGL ES 3.0 (`es3_pixel_bytes`), `None` otherwise.
    pub fn es3_pair_bytes(format: u32, type_: u32) -> Option<u32> {
        let unsized_pair = || PIXEL_FORMATS[..UNSIZED_PAIRS].iter().find(|&&(f, t, _)| (f, t) == (format, type_));
        SIZED_PAIRS
            .iter()
            .find(|&&(_, f, t, _)| (f, t) == (format, type_))
            .map(|&(_, _, _, bytes)| bytes)
            .or_else(|| unsized_pair().map(|&(_, _, bytes)| bytes))
    }

    /// The bytes of a `width`x`height`x`depth` image of an OpenGL ES 3.0
    /// pair in tight rows and images, as the stream carries uploads.
    /// `None` for a negative size or a pair no image takes.
    pub fn es3_tight_bytes(width: i32, height: i32, depth: i32, format: u32, type_: u32) -> Option<u64> {
        if width < 0 || height < 0 || depth < 0 {
            return None;
        }
        Some(u64::from(es3_pair_bytes(format, type_)?) * width as u64 * height as u64 * depth as u64)
    }

    /// ES 3.0.6 Table 3.12: the sized internal format an unsized image of
    /// `format` and `type_` is held at, where the table names a GL
    /// constant (its luminance and alpha rows do not). Completeness and
    /// copies compare images by it.
    pub const fn effective_internal_format(format: u32, type_: u32) -> Option<u32> {
        Some(match (format, type_) {
            (RGBA, UNSIGNED_BYTE) => RGBA8,
            (RGBA, UNSIGNED_SHORT_4_4_4_4) => RGBA4,
            (RGBA, UNSIGNED_SHORT_5_5_5_1) => RGB5_A1,
            (RGB, UNSIGNED_BYTE) => RGB8,
            (RGB, UNSIGNED_SHORT_5_6_5) => RGB565,
            _ => return None,
        })
    }

    /// Whether WebGL 2 takes pixel data of `type_` at all. It has no
    /// array view for `FLOAT_32_UNSIGNED_INT_24_8_REV` (WebGL 2.0,
    /// "Differences Between WebGL and OpenGL ES 3.0": texImage2D's data
    /// must be null and texSubImage2D refuses the type), so the executor
    /// draws a `TexImage`'s or `TexSubImage`'s texels of that type into
    /// the image instead of uploading them, and no `TexSubImageFromBuffer`
    /// carries it: WebGL 2 reads none from a buffer either.
    pub const fn webgl_takes_data(type_: u32) -> bool {
        type_ != FLOAT_32_UNSIGNED_INT_24_8_REV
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

    /// `GL_TEXTURE_WRAP_R` (ES 3.0.6 Table 3.16), the wrap of a 3D
    /// texture's r coordinate, with the wrap values of `TEXTURE_WRAP_S`. A
    /// `TextureParam` names it from stream version 24 (`param_since`); its
    /// initial value is `REPEAT`, a new WebGL 2 texture's too.
    pub const TEXTURE_WRAP_R: u32 = 0x8072;

    /// OpenGL ES 3.0's level range, level of detail range and depth
    /// comparison parameters (ES 3.0.6 §3.8.7, Table 3.16), with their
    /// values. A `TextureParam` names each from stream version 24
    /// (`param_since`); their initial values, base level 0, maximum level
    /// 1000, levels of detail -1000 to 1000, comparison `NONE` and
    /// function `LEQUAL`, are a new WebGL 2 texture's too.
    pub const TEXTURE_MIN_LOD: u32 = 0x813A;
    pub const TEXTURE_MAX_LOD: u32 = 0x813B;
    pub const TEXTURE_BASE_LEVEL: u32 = 0x813C;
    pub const TEXTURE_MAX_LEVEL: u32 = 0x813D;
    pub const TEXTURE_COMPARE_MODE: u32 = 0x884C;
    pub const TEXTURE_COMPARE_FUNC: u32 = 0x884D;
    pub const COMPARE_REF_TO_TEXTURE: u32 = 0x884E;
    pub const NONE: u32 = 0;

    /// The stream version a `TextureParam` of `pname` needs: 23 for
    /// `PARAMS`, 24 for `TEXTURE_WRAP_R` and OpenGL ES 3.0's level,
    /// level of detail and comparison parameters, `None` for any other
    /// parameter.
    pub fn param_since(pname: u32) -> Option<u16> {
        if PARAMS.iter().any(|&(p, _)| p == pname) {
            Some(23)
        } else if matches!(
            pname,
            TEXTURE_WRAP_R
                | TEXTURE_BASE_LEVEL
                | TEXTURE_MAX_LEVEL
                | TEXTURE_MIN_LOD
                | TEXTURE_MAX_LOD
                | TEXTURE_COMPARE_MODE
                | TEXTURE_COMPARE_FUNC
        ) {
            Some(24)
        } else {
            None
        }
    }

    /// Whether a sampler object has parameter `pname` (ES 3.0.6 §3.8.2,
    /// Table 3.16): each one a `TextureParam` of version 24 may name but
    /// the base and maximum level, which only a texture object has (so
    /// does WebGL 2.0 §3.7.15's sampler object). A `SamplerParam` names
    /// one of these, with a value `param_valid` accepts.
    pub fn sampler_param(pname: u32) -> bool {
        param_since(pname).is_some() && !matches!(pname, TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL)
    }

    /// Whether a `TextureParam` of `pname` carries a float: its value word
    /// is then the `f32`'s bits. `TEXTURE_MIN_LOD` and `TEXTURE_MAX_LOD`
    /// are the floating-point parameters (Table 3.16), which WebGL 2 sets
    /// with `texParameterf`.
    pub fn param_is_float(pname: u32) -> bool {
        matches!(pname, TEXTURE_MIN_LOD | TEXTURE_MAX_LOD)
    }

    /// Whether `value` is a legal value of parameter `pname` (Table 3.10,
    /// and ES 3.0.6 Table 3.16): a base or maximum level is a
    /// non-negative integer (§3.8.7), a level of detail any float (ES
    /// limits none, and WebGL 2 takes every one), and the comparison mode
    /// and function one of their enums.
    pub fn param_valid(pname: u32, value: u32) -> bool {
        match pname {
            TEXTURE_MIN_FILTER => matches!(
                value,
                NEAREST | LINEAR | NEAREST_MIPMAP_NEAREST | LINEAR_MIPMAP_NEAREST | NEAREST_MIPMAP_LINEAR | LINEAR_MIPMAP_LINEAR
            ),
            TEXTURE_MAG_FILTER => matches!(value, NEAREST | LINEAR),
            TEXTURE_WRAP_S | TEXTURE_WRAP_T | TEXTURE_WRAP_R => {
                matches!(value, REPEAT | CLAMP_TO_EDGE | MIRRORED_REPEAT)
            }
            TEXTURE_BASE_LEVEL | TEXTURE_MAX_LEVEL => value <= i32::MAX as u32,
            TEXTURE_MIN_LOD | TEXTURE_MAX_LOD => true,
            TEXTURE_COMPARE_MODE => matches!(value, NONE | COMPARE_REF_TO_TEXTURE),
            TEXTURE_COMPARE_FUNC => super::draw::COMPARE_FUNCS.contains(&value),
            _ => false,
        }
    }

    /// The most levels `TexStorage` may give a texture of `target` whose
    /// level 0 is `width` x `height` x `depth` (ES 3.0.6 §3.8.4): one more
    /// than log2 of the largest size, of width and height for a 2D, cube
    /// map or 2D array texture (an array's layers never shrink) and of all
    /// three for a 3D texture. 0 for a size that is not positive.
    pub fn storage_max_levels(target: u32, width: i32, height: i32, depth: i32) -> i32 {
        let largest = if target == TEXTURE_3D { width.max(height).max(depth) } else { width.max(height) };
        if largest <= 0 { 0 } else { (largest as u32).ilog2() as i32 + 1 }
    }

    /// The largest level a 2D texture may have: log2 of `MAX_TEXTURE_SIZE`.
    pub const MAX_LEVEL_2D: i32 = super::limits::MAX_TEXTURE_SIZE.trailing_zeros() as i32;
    /// The largest level a cube map may have.
    pub const MAX_LEVEL_CUBE: i32 = super::limits::MAX_CUBE_MAP_TEXTURE_SIZE.trailing_zeros() as i32;
    /// The largest level a 3D texture may have: log2 of
    /// `MAX_3D_TEXTURE_SIZE`. A 2D array texture's levels are a 2D
    /// texture's (ES 3.0.6 §3.8.3).
    pub const MAX_LEVEL_3D: i32 = super::limits::MAX_3D_TEXTURE_SIZE.trailing_zeros() as i32;
    const _: () = assert!((super::limits::MAX_TEXTURE_SIZE as u32).is_power_of_two());
    const _: () = assert!((super::limits::MAX_CUBE_MAP_TEXTURE_SIZE as u32).is_power_of_two());
    const _: () = assert!((super::limits::MAX_3D_TEXTURE_SIZE as u32).is_power_of_two());

    /// The largest width and height an image of `target`'s level `level`
    /// may have, `None` past the last level (§3.7.1; ES 3.0.6 §3.8.3 for
    /// the 3D and 2D array targets).
    pub fn max_size(target: u32, level: i32) -> Option<i32> {
        let (max, last) = match target {
            TEXTURE_CUBE_MAP => (super::limits::MAX_CUBE_MAP_TEXTURE_SIZE, MAX_LEVEL_CUBE),
            TEXTURE_3D => (super::limits::MAX_3D_TEXTURE_SIZE, MAX_LEVEL_3D),
            _ => (super::limits::MAX_TEXTURE_SIZE, MAX_LEVEL_2D),
        };
        (0..=last).contains(&level).then(|| max >> level)
    }

    /// The largest depth an image of `target`'s level `level` may have,
    /// `None` past the last level: a 3D image's shrinks with its level as
    /// its width and height do, a 2D array image may have
    /// `MAX_ARRAY_TEXTURE_LAYERS` layers at every level (ES 3.0.6 §3.8.3),
    /// and a 2D image or a cube face has depth 1.
    pub fn max_depth(target: u32, level: i32) -> Option<i32> {
        let max = max_size(target, level)?;
        Some(match target {
            TEXTURE_3D => max,
            TEXTURE_2D_ARRAY => super::limits::MAX_ARRAY_TEXTURE_LAYERS,
            _ => 1,
        })
    }

    /// The stream version a `TextureCreate` of `target` needs: 23 for the
    /// 2D and cube map targets, 24 for the 3D and 2D array ones, `None`
    /// for any other target.
    pub fn target_since(target: u32) -> Option<u16> {
        match target {
            TEXTURE_2D | TEXTURE_CUBE_MAP => Some(23),
            TEXTURE_3D | TEXTURE_2D_ARRAY => Some(24),
            _ => None,
        }
    }

    /// The texture target an OpenGL ES 3.0 image record's `target` belongs
    /// to: `face_target`'s, or a 3D or 2D array texture's own target,
    /// which names its one image of a level.
    pub fn es3_image_target(target: u32) -> Option<u32> {
        match target {
            TEXTURE_3D | TEXTURE_2D_ARRAY => Some(target),
            _ => face_target(target),
        }
    }

    /// The bytes of one element of an OpenGL ES 3.0 pixel type (Table
    /// 3.4): a packed type's whole word, `FLOAT_32_UNSIGNED_INT_24_8_REV`'s
    /// two words. An offset into a pixel unpack buffer must be a multiple
    /// of it (ES 3.0.6 §3.7.1, as WebGL 2 also requires). `None` for any
    /// other type.
    pub const fn type_unit(type_: u32) -> Option<u32> {
        Some(match type_ {
            UNSIGNED_BYTE | BYTE => 1,
            UNSIGNED_SHORT | SHORT | HALF_FLOAT | HALF_FLOAT_OES | UNSIGNED_SHORT_5_6_5 | UNSIGNED_SHORT_4_4_4_4
            | UNSIGNED_SHORT_5_5_5_1 => 2,
            UNSIGNED_INT | INT | FLOAT | UNSIGNED_INT_2_10_10_10_REV | UNSIGNED_INT_24_8
            | UNSIGNED_INT_10F_11F_11F_REV | UNSIGNED_INT_5_9_9_9_REV => 4,
            FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
            _ => return None,
        })
    }

    /// The end of the store bytes a `TexSubImageFromBuffer` reads, its
    /// offset when it reads none (ES 3.0.6 §3.7.1): `depth` images of
    /// `height` rows from `offset`, each row `row_length` pixels (the width
    /// for 0) padded to `alignment`, each image `image_height` rows (the
    /// height for 0), the last row of the last image `width` pixels. `None`
    /// for a negative size or parameter, an alignment other than 1, 2, 4
    /// or 8, or a pair no image takes.
    pub fn unpack_end(t: &super::TexSubImageFromBuffer) -> Option<u64> {
        let bpp = u64::from(es3_pair_bytes(t.format, t.type_)?);
        let sizes = [t.width, t.height, t.depth, t.row_length, t.image_height];
        if sizes.iter().any(|&v| v < 0) || !matches!(t.alignment, 1 | 2 | 4 | 8) {
            return None;
        }
        if t.width == 0 || t.height == 0 || t.depth == 0 {
            return Some(u64::from(t.offset));
        }
        let pixels = if t.row_length > 0 { t.row_length } else { t.width } as u64;
        let stride = (pixels * bpp).next_multiple_of(u64::from(t.alignment));
        let rows = if t.image_height > 0 { t.image_height } else { t.height } as u64;
        let last = (t.depth as u64 - 1) * rows * stride + (t.height as u64 - 1) * stride + t.width as u64 * bpp;
        Some(u64::from(t.offset) + last)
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

    /// The most sampler objects one context may hold in the executor at
    /// once (stream version 24), as for textures: the executor faults a
    /// stream that exceeds it, and the guest driver answers
    /// `GL_OUT_OF_MEMORY` first.
    pub const MAX_SAMPLERS: usize = 4096;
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
    pub const STREAM_READ: u32 = 0x88E1;
    pub const STREAM_COPY: u32 = 0x88E2;
    pub const STATIC_READ: u32 = 0x88E5;
    pub const STATIC_COPY: u32 = 0x88E6;
    pub const DYNAMIC_READ: u32 = 0x88E9;
    pub const DYNAMIC_COPY: u32 = 0x88EA;
    /// The usages GLES 2.0 defines (§2.9), then the READ and COPY usages
    /// OpenGL ES 3.0 adds (ES 3.0.6 §2.10.2, stream version 24), which
    /// WebGL 2 takes as well. Usage is a hint and changes no behavior.
    pub const USAGES: [u32; 9] =
        [STREAM_DRAW, STATIC_DRAW, DYNAMIC_DRAW, STREAM_READ, STREAM_COPY, STATIC_READ, STATIC_COPY, DYNAMIC_READ, DYNAMIC_COPY];
    /// How many of `USAGES` GLES 2.0 defines.
    pub const ES2_USAGES: usize = 3;

    /// The stream version that added usage `usage`, `None` for no usage.
    pub fn usage_since(usage: u32) -> Option<u16> {
        let index = USAGES.iter().position(|&u| u == usage)?;
        Some(if index < ES2_USAGES { 23 } else { 24 })
    }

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

    /// The renderbuffer formats stream version 24 adds: every other
    /// color-renderable sized format of OpenGL ES 3.0.6 Table 3.13, its
    /// depth and depth-stencil formats (Table 3.14), and the
    /// floating-point formats `GL_EXT_color_buffer_float` makes
    /// color-renderable, which WebGL 2 renders to with
    /// `EXT_color_buffer_float`, one of `REQUIRED_EXTENSIONS`.
    pub const ES3_RENDERBUFFER_FORMATS: [u32; 29] = {
        use super::tex::*;
        [
            RGB10_A2, RGB10_A2UI, SRGB8_ALPHA8, R8I, R8UI, R16I, R16UI, R32I, R32UI, RG8I, RG8UI, RG16I, RG16UI,
            RG32I, RG32UI, RGBA8I, RGBA8UI, RGBA16I, RGBA16UI, RGBA32I, RGBA32UI, DEPTH_COMPONENT24,
            DEPTH_COMPONENT32F, DEPTH24_STENCIL8, DEPTH32F_STENCIL8, R32F, RG32F, RGBA32F, R11F_G11F_B10F,
        ]
    };

    /// The stream version a `RenderbufferStorage` of `format` needs: 23
    /// for `RENDERBUFFER_FORMATS`, 24 for `ES3_RENDERBUFFER_FORMATS`.
    pub fn renderbuffer_format_since(format: u32) -> Option<u16> {
        if RENDERBUFFER_FORMATS.contains(&format) {
            Some(23)
        } else if ES3_RENDERBUFFER_FORMATS.contains(&format) {
            Some(24)
        } else {
            None
        }
    }

    /// Whether a renderbuffer format holds signed or unsigned integers,
    /// which ES 3.0.6 §4.4.2.1 never stores multisampled (WebGL 2 refuses
    /// it too).
    pub fn is_integer(format: u32) -> bool {
        super::tex::sized(format).is_some_and(|s| matches!(s.kind, super::tex::Kind::Int | super::tex::Kind::Uint))
    }

    /// Whether a format is a renderbuffer format of version 24 a renderer
    /// stores multisampled: any that is not integer.
    pub fn multisampled(format: u32) -> bool {
        renderbuffer_format_since(format).is_some() && !is_integer(format)
    }

    /// Whether a renderbuffer format has depth: a depth or depth-stencil
    /// format.
    pub fn has_depth(format: u32) -> bool {
        use super::tex::Kind;
        super::tex::sized(format).is_some_and(|s| matches!(s.kind, Kind::Depth | Kind::DepthStencil))
    }

    /// Whether a renderbuffer format has stencil: `STENCIL_INDEX8` or a
    /// depth-stencil format.
    pub fn has_stencil(format: u32) -> bool {
        format == STENCIL_INDEX8 || super::tex::sized(format).is_some_and(|s| s.kind == super::tex::Kind::DepthStencil)
    }

    /// `BlitFramebuffer.mask`'s bits: `CLEAR_COLOR_BIT`, `CLEAR_DEPTH_BIT`
    /// and `CLEAR_STENCIL_BIT`, GL's buffer bits.
    pub const BLIT_MASK: u32 = super::CLEAR_COLOR_BIT | super::CLEAR_DEPTH_BIT | super::CLEAR_STENCIL_BIT;

    /// `InvalidateFramebuffer.attachments`' bits: bit `i` names point
    /// `ATTACHMENTS[i]`. The bound surface (framebuffer 0) has color 0,
    /// depth and stencil only (`SURFACE_ATTACHMENTS`).
    pub const ATTACHMENT_MASK: u32 = (1 << ATTACHMENTS.len()) - 1;
    pub const SURFACE_ATTACHMENTS: u32 = 0b111;

    /// Whether a renderbuffer format is floating point.
    pub const fn is_float(format: u32) -> bool {
        matches!(format, RGBA16F | R16F | RG16F)
    }

    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const COLOR_ATTACHMENT1: u32 = 0x8CE1;
    pub const COLOR_ATTACHMENT2: u32 = 0x8CE2;
    pub const COLOR_ATTACHMENT3: u32 = 0x8CE3;
    pub const DEPTH_ATTACHMENT: u32 = 0x8D00;
    pub const STENCIL_ATTACHMENT: u32 = 0x8D20;
    /// The color attachments a framebuffer object has: OpenGL ES 3.0's
    /// `MAX_COLOR_ATTACHMENTS` (`limits::MAX_COLOR_ATTACHMENTS`, a
    /// renderer requirement of an OpenGL ES 3.0 context).
    pub const COLOR_ATTACHMENTS: usize = 4;
    /// The attachment points of a framebuffer object, in the order the
    /// executor's attachment table keeps them: GLES 2.0's three, then
    /// OpenGL ES 3.0's further color attachments (stream version 24,
    /// `attachment_since`). `DEPTH_STENCIL_ATTACHMENT` is the guest
    /// driver's alone: it attaches one image at both of its points.
    pub const ATTACHMENTS: [u32; 6] =
        [COLOR_ATTACHMENT0, DEPTH_ATTACHMENT, STENCIL_ATTACHMENT, COLOR_ATTACHMENT1, COLOR_ATTACHMENT2, COLOR_ATTACHMENT3];

    /// The index of `attachment` in `ATTACHMENTS`.
    pub fn attachment_index(attachment: u32) -> Option<usize> {
        ATTACHMENTS.iter().position(|&a| a == attachment)
    }

    /// The stream version that added attachment point `attachment`: 23
    /// for GLES 2.0's three, 24 for color attachments 1 to 3.
    pub fn attachment_since(attachment: u32) -> Option<u16> {
        attachment_index(attachment).map(|i| if i < 3 { 23 } else { 24 })
    }

    /// The index in `ATTACHMENTS` of color attachment `i`, for `i` below
    /// `COLOR_ATTACHMENTS`.
    pub const fn color_point(i: usize) -> usize {
        if i == 0 { 0 } else { 2 + i }
    }

    /// `FramebufferBuffers.read` for no read buffer.
    pub const READ_NONE: u32 = 0;
    /// `FramebufferBuffers.draw`'s known bits: bit `i` draws fragment
    /// color `i` into color attachment `i` (ES 3.0.6 §4.2.1 allows no
    /// other pairing for a framebuffer object).
    pub const DRAW_MASK: u32 = (1 << COLOR_ATTACHMENTS) - 1;

    /// `ClearBuffer.buffer` (ES 3.0.6 §4.2.3): `GL_COLOR`, `GL_DEPTH`,
    /// `GL_STENCIL` and `GL_DEPTH_STENCIL`.
    pub const CLEAR_COLOR: u32 = 0x1800;
    pub const CLEAR_DEPTH: u32 = 0x1801;
    pub const CLEAR_STENCIL: u32 = 0x1802;
    pub const CLEAR_DEPTH_STENCIL: u32 = 0x84F9;
    /// `ClearBuffer.kind` of a color clear: the values are floats,
    /// signed integers or unsigned integers (`glClearBufferfv`, `iv`,
    /// `uiv`), which WebGL 2 matches against the buffer's format.
    pub const CLEAR_FLOAT: u32 = 0;
    pub const CLEAR_INT: u32 = 1;
    pub const CLEAR_UINT: u32 = 2;

    /// The types a `ReadPixels` or `ReadPixelsToBuffer` reads as: RGBA
    /// bytes (a fixed-point color buffer) and RGBA floats (a
    /// floating-point one) from stream version 21, and from version 24
    /// OpenGL ES 3.0's further pairs (ES 3.0.6 §4.3.2): RGBA_INTEGER as
    /// `INT` or `UNSIGNED_INT` (a signed or unsigned integer buffer), and
    /// RGBA as `UNSIGNED_INT_2_10_10_10_REV` (an `RGB10_A2` buffer).
    pub fn read_type_since(type_: u32) -> Option<u16> {
        match type_ {
            super::tex::UNSIGNED_BYTE | super::tex::FLOAT => Some(23),
            super::tex::INT | super::tex::UNSIGNED_INT | super::tex::UNSIGNED_INT_2_10_10_10_REV => Some(24),
            _ => None,
        }
    }

    /// The bytes one pixel of a read of `type_` takes (`read_type_since`).
    pub fn read_pixel_bytes(type_: u32) -> Option<u32> {
        match read_type_since(type_)? {
            _ if matches!(type_, super::tex::UNSIGNED_BYTE | super::tex::UNSIGNED_INT_2_10_10_10_REV) => Some(4),
            _ => Some(16),
        }
    }

    /// The format a read of `type_` names (`read_type_since`).
    pub fn read_format(type_: u32) -> u32 {
        match type_ {
            super::tex::INT | super::tex::UNSIGNED_INT => super::tex::RGBA_INTEGER,
            _ => super::tex::RGBA,
        }
    }

    /// The size of the unit a read of `type_` writes, which a pack
    /// buffer's offset and row stride are multiples of: a byte, or a
    /// 32-bit component or packed pixel.
    pub fn read_unit(type_: u32) -> Option<u32> {
        match read_type_since(type_)? {
            _ if type_ == super::tex::UNSIGNED_BYTE => Some(1),
            _ => Some(4),
        }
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
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const FLOAT: u32 = 0x1406;
    /// GLES 2.0's 16.16 fixed-point type, which WebGL does not support
    /// (WebGL 1.0, "Fixed point support"): never on the wire.
    pub const FIXED: u32 = 0x140C;
    /// OpenGL ES 3.0's half float and packed types (ES 3.0.6 §2.9),
    /// which WebGL 2 shares.
    pub const HALF_FLOAT: u32 = 0x140B;
    pub const INT_2_10_10_10_REV: u32 = 0x8D9F;
    pub const UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;
    /// The types an `AttribPointer` may name: §2.8's, without `FIXED`.
    pub const TYPES: [u32; 5] = [BYTE, UNSIGNED_BYTE, SHORT, UNSIGNED_SHORT, FLOAT];
    /// The types ES 3.0.6 §2.9 adds to `VertexAttribPointer`, which an
    /// `AttribPointer` may name from stream version 24 (`type_since`).
    pub const ES3_TYPES: [u32; 5] = [INT, UNSIGNED_INT, HALF_FLOAT, INT_2_10_10_10_REV, UNSIGNED_INT_2_10_10_10_REV];

    /// The stream version an `AttribPointer` of `type_` needs: 23 for
    /// `TYPES`, 24 for `ES3_TYPES`, `None` for any other type.
    pub fn type_since(type_: u32) -> Option<u16> {
        if TYPES.contains(&type_) {
            Some(23)
        } else if ES3_TYPES.contains(&type_) {
            Some(24)
        } else {
            None
        }
    }

    /// Whether `type_` packs a vertex's four components into one 32-bit
    /// word, which ES 3.0.6 §2.9 allows only with a size of 4.
    pub fn is_packed(type_: u32) -> bool {
        matches!(type_, INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV)
    }
    /// The types an `AttribIPointer` may name (version 24): OpenGL ES
    /// 3.0.6 §2.9's for `VertexAttribIPointer`, which WebGL 2's
    /// `vertexAttribIPointer` shares. The values stay integers.
    pub const INTEGER_TYPES: [u32; 6] = [BYTE, UNSIGNED_BYTE, SHORT, UNSIGNED_SHORT, INT, UNSIGNED_INT];
    /// WebGL's largest stride (WebGL 1.0, "Vertex Attribute Data Stride");
    /// GLES 2.0 has no limit.
    pub const MAX_STRIDE: i32 = 255;
    /// The generic attributes, `GL_MAX_VERTEX_ATTRIBS`.
    pub const MAX_ATTRIBS: u32 = super::limits::MAX_VERTEX_ATTRIBS as u32;

    /// Bytes per component of one of `TYPES` or `ES3_TYPES`, `None` for
    /// any other type. A packed type's unit is its whole 4-byte word, the
    /// size WebGL 2 requires its offset and stride to be multiples of.
    pub fn type_size(type_: u32) -> Option<u32> {
        match type_ {
            BYTE | UNSIGNED_BYTE => Some(1),
            SHORT | UNSIGNED_SHORT | HALF_FLOAT => Some(2),
            FLOAT | INT | UNSIGNED_INT | INT_2_10_10_10_REV | UNSIGNED_INT_2_10_10_10_REV => Some(4),
            _ => None,
        }
    }

    /// Bytes per component of one of `INTEGER_TYPES`, `None` for any
    /// other type.
    pub fn integer_type_size(type_: u32) -> Option<u32> {
        match type_ {
            BYTE | UNSIGNED_BYTE => Some(1),
            SHORT | UNSIGNED_SHORT => Some(2),
            INT | UNSIGNED_INT => Some(4),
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
    // OpenGL ES 3.0's (Table 2.10), version 24. A non-square matrix is
    // `FLOAT_MAT<columns>x<rows>`, as `gl3.h` spells it.
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const UNSIGNED_INT_VEC2: u32 = 0x8DC6;
    pub const UNSIGNED_INT_VEC3: u32 = 0x8DC7;
    pub const UNSIGNED_INT_VEC4: u32 = 0x8DC8;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT2x3: u32 = 0x8B65;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT2x4: u32 = 0x8B66;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT3x2: u32 = 0x8B67;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT3x4: u32 = 0x8B68;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT4x2: u32 = 0x8B69;
    #[allow(non_upper_case_globals)]
    pub const FLOAT_MAT4x3: u32 = 0x8B6A;
    pub const SAMPLER_3D: u32 = 0x8B5F;
    pub const SAMPLER_2D_SHADOW: u32 = 0x8B62;
    pub const SAMPLER_2D_ARRAY: u32 = 0x8DC1;
    pub const SAMPLER_2D_ARRAY_SHADOW: u32 = 0x8DC4;
    pub const SAMPLER_CUBE_SHADOW: u32 = 0x8DC5;
    pub const INT_SAMPLER_2D: u32 = 0x8DCA;
    pub const INT_SAMPLER_3D: u32 = 0x8DCB;
    pub const INT_SAMPLER_CUBE: u32 = 0x8DCC;
    pub const INT_SAMPLER_2D_ARRAY: u32 = 0x8DCF;
    pub const UNSIGNED_INT_SAMPLER_2D: u32 = 0x8DD2;
    pub const UNSIGNED_INT_SAMPLER_3D: u32 = 0x8DD3;
    pub const UNSIGNED_INT_SAMPLER_CUBE: u32 = 0x8DD4;
    pub const UNSIGNED_INT_SAMPLER_2D_ARRAY: u32 = 0x8DD7;

    /// Every uniform type the stream carries, with its value words per
    /// element: GLES 2.0's (the first 17), then those version 24 adds.
    /// A matrix's words are its columns, each `rows` words; a sampler's
    /// one word is its texture unit.
    pub const TYPES: [(u32, u32); 40] = [
        (FLOAT, 1), (FLOAT_VEC2, 2), (FLOAT_VEC3, 3), (FLOAT_VEC4, 4),
        (INT, 1), (INT_VEC2, 2), (INT_VEC3, 3), (INT_VEC4, 4),
        (BOOL, 1), (BOOL_VEC2, 2), (BOOL_VEC3, 3), (BOOL_VEC4, 4),
        (FLOAT_MAT2, 4), (FLOAT_MAT3, 9), (FLOAT_MAT4, 16),
        (SAMPLER_2D, 1), (SAMPLER_CUBE, 1),
        (UNSIGNED_INT, 1), (UNSIGNED_INT_VEC2, 2), (UNSIGNED_INT_VEC3, 3), (UNSIGNED_INT_VEC4, 4),
        (FLOAT_MAT2x3, 6), (FLOAT_MAT2x4, 8), (FLOAT_MAT3x2, 6),
        (FLOAT_MAT3x4, 12), (FLOAT_MAT4x2, 8), (FLOAT_MAT4x3, 12),
        (SAMPLER_3D, 1), (SAMPLER_2D_SHADOW, 1), (SAMPLER_2D_ARRAY, 1),
        (SAMPLER_2D_ARRAY_SHADOW, 1), (SAMPLER_CUBE_SHADOW, 1),
        (INT_SAMPLER_2D, 1), (INT_SAMPLER_3D, 1), (INT_SAMPLER_CUBE, 1), (INT_SAMPLER_2D_ARRAY, 1),
        (UNSIGNED_INT_SAMPLER_2D, 1), (UNSIGNED_INT_SAMPLER_3D, 1),
        (UNSIGNED_INT_SAMPLER_CUBE, 1), (UNSIGNED_INT_SAMPLER_2D_ARRAY, 1),
    ];

    /// What a sampler returns (GLSL ES 3.00 §8.8): floating-point
    /// components, signed or unsigned integer ones, or a depth comparison's
    /// result. WebGL 2 draws a sampler only from a texture of a matching
    /// format, and an incomplete texture samples as a (0, 0, 0, 1) texture
    /// of the sampler's kind (`TextureBindBlack`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SampleKind {
        Float = 0,
        Int = 1,
        Uint = 2,
        Shadow = 3,
    }

    impl SampleKind {
        /// The kind a `TextureBindBlack` names by `v`: any but `Float`,
        /// which `TextureBind`'s texture 0 already is.
        pub const fn of_black(v: u32) -> Option<SampleKind> {
            match v {
                1 => Some(SampleKind::Int),
                2 => Some(SampleKind::Uint),
                3 => Some(SampleKind::Shadow),
                _ => None,
            }
        }
    }

    /// The texture target and kind a sampler of type `ty` reads (ES 3.0.6
    /// Table 2.10), `None` for a type that is no sampler.
    pub const fn sampler(ty: u32) -> Option<(u32, SampleKind)> {
        use super::tex::{TEXTURE_2D, TEXTURE_2D_ARRAY, TEXTURE_3D, TEXTURE_CUBE_MAP};
        use SampleKind::{Float, Int, Shadow, Uint};
        Some(match ty {
            SAMPLER_2D => (TEXTURE_2D, Float),
            SAMPLER_3D => (TEXTURE_3D, Float),
            SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Float),
            SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, Float),
            SAMPLER_2D_SHADOW => (TEXTURE_2D, Shadow),
            SAMPLER_CUBE_SHADOW => (TEXTURE_CUBE_MAP, Shadow),
            SAMPLER_2D_ARRAY_SHADOW => (TEXTURE_2D_ARRAY, Shadow),
            INT_SAMPLER_2D => (TEXTURE_2D, Int),
            INT_SAMPLER_3D => (TEXTURE_3D, Int),
            INT_SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Int),
            INT_SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, Int),
            UNSIGNED_INT_SAMPLER_2D => (TEXTURE_2D, Uint),
            UNSIGNED_INT_SAMPLER_3D => (TEXTURE_3D, Uint),
            UNSIGNED_INT_SAMPLER_CUBE => (TEXTURE_CUBE_MAP, Uint),
            UNSIGNED_INT_SAMPLER_2D_ARRAY => (TEXTURE_2D_ARRAY, Uint),
            _ => return None,
        })
    }

    /// The GLES 2.0 types: `TYPES[..ES2_TYPES]`.
    const ES2_TYPES: usize = 17;

    /// The value words of one element of `ty`, `None` for no uniform type.
    pub fn components(ty: u32) -> Option<u32> {
        TYPES.iter().find(|&&(t, _)| t == ty).map(|&(_, n)| n)
    }

    /// The stream version that added uniform type `ty`, `None` for no
    /// uniform type.
    pub fn since(ty: u32) -> Option<u16> {
        let index = TYPES.iter().position(|&(t, _)| t == ty)?;
        Some(if index < ES2_TYPES { 23 } else { 24 })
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
/// OpenGL ES 3.0's occlusion queries (`QueryBegin`, `QueryEnd`, stream
/// version 24; OpenGL ES 3.0.6 §2.14, §4.1.6).
pub mod query {
    /// `GL_ANY_SAMPLES_PASSED`.
    pub const ANY_SAMPLES_PASSED: u32 = 0x8C2F;
    /// `GL_ANY_SAMPLES_PASSED_CONSERVATIVE`: the implementation may answer
    /// 1 when no sample passed; the executor answers it exactly, as WebGL
    /// 2 lets the platform do.
    pub const ANY_SAMPLES_PASSED_CONSERVATIVE: u32 = 0x8D6A;
    /// The targets a `QueryBegin` or `QueryEnd` names. A query of each
    /// may be active at once (§2.14); a `QueryEnd` names the target whose
    /// query it ends. `GL_TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN` is not
    /// one: the guest driver counts the primitives every capturing draw
    /// writes, which only its model decides.
    pub const TARGETS: [u32; 2] = [ANY_SAMPLES_PASSED, ANY_SAMPLES_PASSED_CONSERVATIVE];
    /// `QueryEnd.dst` for an end whose result nothing reads.
    pub const NO_RESULT: u32 = u32::MAX;
    /// The bytes of a result: a little-endian `u32`, 0 or 1, the type
    /// `glGetQueryObjectuiv` answers.
    pub const RESULT_BYTES: u32 = 4;

    /// `target`'s index in `TARGETS`, if it is one.
    pub fn index(target: u32) -> Option<usize> {
        TARGETS.iter().position(|&t| t == target)
    }
}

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
    /// GLES 2.0.25 Table 4.2, where `SRC_ALPHA_SATURATE` is a source
    /// factor only; ES 3.0.6 Table 4.2 makes it a destination factor too.
    pub const BLEND_FACTORS: [u32; 14] = [
        ZERO, ONE, SRC_COLOR, ONE_MINUS_SRC_COLOR, DST_COLOR, ONE_MINUS_DST_COLOR, SRC_ALPHA,
        ONE_MINUS_SRC_ALPHA, DST_ALPHA, ONE_MINUS_DST_ALPHA, CONSTANT_COLOR, ONE_MINUS_CONSTANT_COLOR,
        CONSTANT_ALPHA, ONE_MINUS_CONSTANT_ALPHA,
    ];
    pub const FUNC_ADD: u32 = 0x8006;
    pub const FUNC_SUBTRACT: u32 = 0x800A;
    pub const FUNC_REVERSE_SUBTRACT: u32 = 0x800B;
    /// ES 3.0's two blend equations past GLES 2.0's (ES 3.0.6 §4.1.7).
    pub const MIN: u32 = 0x8007;
    pub const MAX: u32 = 0x8008;
    /// ES 3.0.6 §4.1.7's blend equations; GLES 2.0 has the first three.
    pub const BLEND_EQUATIONS: [u32; 5] = [FUNC_ADD, FUNC_SUBTRACT, FUNC_REVERSE_SUBTRACT, MIN, MAX];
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
    /// The most instances of an instanced draw (version 24): WebGL 2 takes
    /// `instanceCount` as `GLsizei`.
    pub const MAX_INSTANCES: u32 = i32::MAX as u32;
    /// The transform feedback buffer binding points a `FeedbackDraw`
    /// names (`GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS`, version 24).
    pub const FEEDBACK_POINTS: usize = super::limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS as usize;

    /// Whether `mode` is a primitive mode transform feedback captures:
    /// POINTS, LINES or TRIANGLES (OpenGL ES 3.0.6 §2.15.2). OpenGL ES 3.0
    /// draws only that mode while it captures, so a `FeedbackDraw`'s mode
    /// is both.
    pub const fn feedback_mode_ok(mode: u32) -> bool {
        matches!(mode, 0 | 1 | TRIANGLES)
    }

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
    /// `ProgramCreateEs3`'s buffer modes (OpenGL ES 3.0.6 §2.15.2):
    /// GL's `INTERLEAVED_ATTRIBS` and `SEPARATE_ATTRIBS`, which WebGL 2
    /// shares.
    pub const INTERLEAVED_ATTRIBS: u32 = 0x8C8C;
    pub const SEPARATE_ATTRIBS: u32 = 0x8C8D;
    /// The most varyings one program captures: each takes at least one of
    /// the interleaved mode's `limits::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS`
    /// components, and the separate mode takes fewer.
    pub const MAX_FEEDBACK_VARYINGS: u32 = super::limits::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS as u32;
    /// The most uniform blocks one program reads: its block `i` reads
    /// uniform buffer binding point `i` (`UniformBufferBind`), and there
    /// are `limits::MAX_UNIFORM_BUFFER_BINDINGS` of them, as many as
    /// `limits::MAX_COMBINED_UNIFORM_BLOCKS` lets a program use.
    pub const MAX_BLOCKS: u32 = super::limits::MAX_UNIFORM_BUFFER_BINDINGS as u32;

    /// Whether a program may capture `varyings` varyings in buffer mode
    /// `mode`: one to `MAX_FEEDBACK_VARYINGS` interleaved, or one to
    /// `limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS` separate.
    pub fn feedback_ok(varyings: u32, mode: u32) -> bool {
        let most = match mode {
            INTERLEAVED_ATTRIBS => MAX_FEEDBACK_VARYINGS,
            SEPARATE_ATTRIBS => super::limits::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS as u32,
            _ => return false,
        };
        (1..=most).contains(&varyings)
    }

    /// A program's interface table, `ProgramCreate.interface`: what the
    /// executor binds and looks up by name. Layout, all little-endian:
    ///
    /// ```text
    /// attributes x { location: u32, name: u32 }              by increasing location
    /// uniforms   x { location: u32, name: u32, type_: u32 }  by increasing location
    /// varyings   x { name: u32 }                             in capture order
    /// blocks     x { name: u32 }                             by block index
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
    ///
    /// Version 24's `ProgramCreateEs3` adds the varyings the program
    /// captures in transform feedback (OpenGL ES 3.0.6 §2.15.2), at most
    /// `MAX_FEEDBACK_VARYINGS`, each named as the emitted vertex shader
    /// names it (a built-in such as `gl_Position` as GLSL does), which the
    /// executor gives WebGL before the link. It adds the program's
    /// uniform blocks too (OpenGL ES 3.0.6 §2.12.6), at most `MAX_BLOCKS`,
    /// each named as the emitted program names it (`_kB`, `_kA[1]`) in
    /// the guest driver's block index order: after the link the executor
    /// makes block `i` read uniform buffer binding point `i`, which a
    /// `UniformBufferBind` fills for each draw. A `ProgramCreate` table
    /// has neither, so its layout is version 23's.
    #[derive(Clone, Copy, Debug)]
    pub struct Interface<'a> {
        bytes: &'a [u8],
        attributes: u32,
        uniforms: u32,
        varyings: u32,
        blocks: u32,
    }

    fn name_ok(b: u8) -> bool {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'[' | b']')
    }

    /// The bytes a table of these entries takes, `None` if a name is
    /// empty, too long or holds a byte a table refuses.
    pub fn interface_len(
        attributes: &[(u32, &str)],
        uniforms: &[(u32, &str, u32)],
        varyings: &[&str],
        blocks: &[&str],
    ) -> Option<usize> {
        let mut len = entries_len(attributes.len(), uniforms.len(), varyings.len() + blocks.len());
        let names = attributes
            .iter()
            .map(|&(_, n)| n)
            .chain(uniforms.iter().map(|&(_, n, _)| n))
            .chain(varyings.iter().copied())
            .chain(blocks.iter().copied());
        for name in names {
            if name.is_empty() || name.len() > MAX_NAME || !name.bytes().all(name_ok) {
                return None;
            }
            len += name.len() + 1;
        }
        Some(len.max(1))
    }

    /// The bytes of a table's entries, before its names: a varying's or a
    /// block's entry is one word, so `names` counts both.
    fn entries_len(attributes: usize, uniforms: usize, names: usize) -> usize {
        8 * attributes + 12 * uniforms + 4 * names
    }

    /// Writes the table of these entries into `out`, which holds exactly
    /// `interface_len` bytes.
    pub fn write_interface(
        out: &mut [u8],
        attributes: &[(u32, &str)],
        uniforms: &[(u32, &str, u32)],
        varyings: &[&str],
        blocks: &[&str],
    ) {
        let mut at = entries_len(attributes.len(), uniforms.len(), varyings.len() + blocks.len());
        // Writes a name and its offset at `entry`.
        let mut name = |out: &mut [u8], entry: usize, text: &str| {
            out[entry..entry + 4].copy_from_slice(&(at as u32).to_le_bytes());
            out[at..at + text.len()].copy_from_slice(text.as_bytes());
            out[at + text.len()] = 0;
            at += text.len() + 1;
        };
        for (i, &(location, text)) in attributes.iter().enumerate() {
            out[8 * i..8 * i + 4].copy_from_slice(&location.to_le_bytes());
            name(out, 8 * i + 4, text);
        }
        for (i, &(location, text, type_)) in uniforms.iter().enumerate() {
            let entry = 8 * attributes.len() + 12 * i;
            out[entry..entry + 4].copy_from_slice(&location.to_le_bytes());
            name(out, entry + 4, text);
            out[entry + 8..entry + 12].copy_from_slice(&type_.to_le_bytes());
        }
        for (i, text) in varyings.iter().chain(blocks).enumerate() {
            name(out, 8 * attributes.len() + 12 * uniforms.len() + 4 * i, text);
        }
        if at == 0 {
            out[0] = 0;
        }
    }

    impl<'a> Interface<'a> {
        /// The table in `bytes` with `attributes` and `uniforms` pairs,
        /// `varyings` captured varyings and `blocks` uniform blocks, or
        /// `None` unless every entry and name follows the layout.
        pub fn parse(
            bytes: &'a [u8],
            attributes: u32,
            uniforms: u32,
            varyings: u32,
            blocks: u32,
        ) -> Option<Interface<'a>> {
            if attributes > vtx::MAX_ATTRIBS
                || uniforms > MAX_UNIFORM_LOCATIONS
                || varyings > MAX_FEEDBACK_VARYINGS
                || blocks > MAX_BLOCKS
                || bytes.len() > MAX_INTERFACE_BYTES
            {
                return None;
            }
            let entries = entries_len(attributes as usize, uniforms as usize, (varyings + blocks) as usize);
            if bytes.len() < entries.max(1) {
                return None;
            }
            let table = Interface { bytes, attributes, uniforms, varyings, blocks };
            let name_ok_at = |at: usize| {
                let rest = bytes.get(at..).filter(|_| at >= entries)?;
                let len = rest.iter().position(|&b| b == 0)?;
                (len > 0 && len <= MAX_NAME && rest[..len].iter().all(|&b| name_ok(b))).then_some(())
            };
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
                    name_ok_at(u32_at(bytes, entry + 4) as usize)?;
                }
            }
            for i in 0..varyings + blocks {
                name_ok_at(u32_at(bytes, table.varying_entry(i)) as usize)?;
            }
            Some(table)
        }

        /// The byte offset of attribute or uniform entry `i`.
        fn entry(&self, uniform: bool, i: u32) -> usize {
            if uniform { 8 * self.attributes as usize + 12 * i as usize } else { 8 * i as usize }
        }

        /// The byte offset of varying entry `i`; block entry `i` is varying
        /// entry `varyings + i`.
        fn varying_entry(&self, i: u32) -> usize {
            entries_len(self.attributes as usize, self.uniforms as usize, i as usize)
        }

        /// The name whose offset is the word at `at`.
        fn text(&self, at: usize) -> &'a str {
            let rest = &self.bytes[u32_at(self.bytes, at) as usize..];
            let len = rest.iter().position(|&b| b == 0).expect("parse found the NUL");
            core::str::from_utf8(&rest[..len]).expect("parse checked the bytes are ASCII")
        }

        fn name(&self, entry: usize) -> (u32, &'a str) {
            (u32_at(self.bytes, entry), self.text(entry + 4))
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

        /// The captured varyings' emitted names, in capture order.
        pub fn varyings(&self) -> impl Iterator<Item = &'a str> + '_ {
            (0..self.varyings).map(|i| self.text(self.varying_entry(i)))
        }

        /// The uniform blocks' emitted names, by block index.
        pub fn blocks(&self) -> impl Iterator<Item = &'a str> + '_ {
            (self.varyings..self.varyings + self.blocks).map(|i| self.text(self.varying_entry(i)))
        }

        /// The stream version a table needs: 24 if it names a uniform type
        /// version 24 added (`uni::since`), captures varyings or names
        /// blocks, else 23. A reader refuses the table in an older stream.
        pub fn since(&self) -> u16 {
            let types = self.uniforms().filter_map(|(_, _, ty)| uni::since(ty)).max().unwrap_or(23);
            if self.varyings > 0 || self.blocks > 0 { 24 } else { types }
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

/// The renderer limits behind an OpenGL ES 3.0 context's fixed values
/// beyond `REQUIRED_LIMITS`. A renderer that meets `REQUIRED_LIMITS` but
/// not these still serves OpenGL ES 2.0: the driver asks for them with
/// `Op::RequireEs3Limits`, at its display probe, and offers ES 3.0 only
/// where they are met.
pub const REQUIRED_LIMITS_ES3: &[Limit] = {
    use limits::*;
    &[
        at_least(
            GL_MAX_VERTEX_UNIFORM_VECTORS,
            0,
            MAX_VERTEX_UNIFORM_VECTORS_ES3 + RESERVED_VERTEX_UNIFORM_VECTORS + SWIZZLE_UNIFORM_VECTORS,
        ),
        at_least(
            GL_MAX_FRAGMENT_UNIFORM_VECTORS,
            0,
            MAX_FRAGMENT_UNIFORM_VECTORS_ES3 + RESERVED_FRAGMENT_UNIFORM_VECTORS + SWIZZLE_UNIFORM_VECTORS,
        ),
        at_least(GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, 0, MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS),
        at_least(GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS, 0, MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS),
        at_least(GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, 0, MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS),
        at_least(GL_MAX_UNIFORM_BUFFER_BINDINGS, 0, MAX_UNIFORM_BUFFER_BINDINGS),
        Limit {
            pname: GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT,
            index: 0,
            bound: Bound::AtMost,
            value: UNIFORM_BUFFER_OFFSET_ALIGNMENT,
        },
        at_least(GL_MAX_DRAW_BUFFERS, 0, MAX_DRAW_BUFFERS),
        at_least(GL_MAX_COLOR_ATTACHMENTS, 0, MAX_COLOR_ATTACHMENTS),
        at_least(GL_MAX_SAMPLES, 0, MAX_SAMPLES),
        at_least(GL_MAX_VERTEX_UNIFORM_BLOCKS, 0, MAX_VERTEX_UNIFORM_BLOCKS),
        at_least(GL_MAX_FRAGMENT_UNIFORM_BLOCKS, 0, MAX_FRAGMENT_UNIFORM_BLOCKS),
        at_least(GL_MAX_COMBINED_UNIFORM_BLOCKS, 0, MAX_COMBINED_UNIFORM_BLOCKS),
        at_least(GL_MAX_UNIFORM_BLOCK_SIZE, 0, MAX_UNIFORM_BLOCK_SIZE),
        at_least(GL_MAX_TEXTURE_LOD_BIAS, 0, MAX_TEXTURE_LOD_BIAS),
        // A shader's own uniforms beside the vectors every emitted shader
        // of an ES 3.0 context declares (as for the vectors above).
        at_least(
            GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS,
            0,
            MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS + 4 * (RESERVED_VERTEX_UNIFORM_VECTORS + SWIZZLE_UNIFORM_VECTORS),
        ),
        at_least(
            GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS,
            0,
            MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS
                + 4 * (RESERVED_FRAGMENT_UNIFORM_VECTORS + SWIZZLE_UNIFORM_VECTORS),
        ),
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
    /// `tex::TEXTURE_CUBE_MAP`, and from version 24 `tex::TEXTURE_3D` or
    /// `tex::TEXTURE_2D_ARRAY`: `tex::target_since`), with no images and
    /// the initial parameters.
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
    /// Set one of `tex::PARAMS`, or from version 24 `tex::TEXTURE_WRAP_R`
    /// (`tex::param_since`).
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
    /// The context needs the renderer to meet `REQUIRED_LIMITS_ES3`;
    /// otherwise it is lost with `ENOTSUP` (version 24, no payload).
    RequireEs3Limits = 52,
    /// Make generic attribute `index`'s array read `size` integer
    /// components of `type_` (one of `vtx::INTEGER_TYPES`) from buffer
    /// `buffer`, as `AttribPointer` places them; a draw reads them as
    /// integers (version 24).
    AttribIPointer = 53,
    /// Set generic attribute `index`'s current value to four signed or
    /// unsigned integers (version 24).
    AttribCurrentI = 54,
    /// Make generic attribute `index`'s array advance once every
    /// `divisor` instances instead of once a vertex; 0: once a vertex
    /// (version 24).
    AttribDivisor = 55,
    /// `Draw` repeated for `instances` instances (version 24).
    DrawInstanced = 56,
    /// `DrawIndexed` repeated for `instances` instances (version 24).
    DrawIndexedInstanced = 57,
    /// `ProgramCreate` of a program that captures `varyings` vertex
    /// outputs in transform feedback, in buffer mode `mode`
    /// (`prog::feedback_ok`), or none (both 0), and reads `blocks` uniform
    /// blocks, named by its interface table (version 24).
    ProgramCreateEs3 = 58,
    /// Copy `size` bytes at `read_offset` of buffer `read`'s store to
    /// `write_offset` of buffer `write`'s; the two regions lie inside their
    /// stores and, in one buffer, do not overlap (version 24).
    BufferCopy = 60,
    /// Read a rectangle of the bound target as `ReadPixels` does, into
    /// buffer `buffer`'s store instead of the buffer table
    /// (`ReadPixelsToBuffer`, version 24).
    ReadPixelsToBuffer = 61,
    /// Specify an image as `TextureImage` does, of any OpenGL ES 3.0
    /// internal format, sized or unsized, and with a depth: of a 2D or cube
    /// map texture's face, or a 3D or 2D array texture's level (version
    /// 24). Texels of `tex::FLOAT_32_UNSIGNED_INT_24_8_REV`, which WebGL 2
    /// takes no data of, are drawn into the image (`tex::webgl_takes_data`).
    TexImage = 70,
    /// Replace a region of an image as `TextureSubImage` does, with any
    /// OpenGL ES 3.0 pair and a z range (version 24), drawing texels of
    /// `tex::FLOAT_32_UNSIGNED_INT_24_8_REV` as `TexImage` does.
    TexSubImage = 71,
    /// Make texture unit `unit` sample a (0, 0, 0, 1) texture of `target`
    /// of `kind` (a `uni::SampleKind` other than `Float`) in later draws,
    /// as `TextureBind`'s texture 0 does for a floating-point sampler: an
    /// incomplete texture's, read by an integer or shadow sampler
    /// (version 24).
    TextureBindBlack = 72,
    /// Replace a `width`x`height` region at (`xoffset`, `yoffset`) of
    /// layer `zoffset` of a 3D or 2D array image from the bound target's
    /// color buffer, as `TextureCopySub` does for a 2D image or a cube
    /// face (`TexCopySub`, version 24).
    TexCopySub = 73,
    /// Replace a region of an image as `TexSubImage` does, from the store
    /// of buffer `buffer` laid out by OpenGL ES 3.0's unpack parameters
    /// (`TexSubImageFromBuffer`, `tex::unpack_end`; a pixel unpack buffer,
    /// version 24).
    TexSubImageFromBuffer = 74,
    /// Give a texture all `levels` of its images at once, of one sized
    /// internal format, and make it immutable (`TexStorage`, ES 3.0.6
    /// §3.8.4, version 24).
    TexStorage = 75,
    /// Create sampler object `sampler` (nonzero, not live) with the
    /// initial parameters of ES 3.0.6 Table 6.10, which are also a new
    /// WebGL 2 sampler's (version 24).
    SamplerCreate = 76,
    /// Destroy sampler `sampler`; every unit that samples with it samples
    /// with its texture's own parameters again (§3.8.2, version 24).
    SamplerDestroy = 77,
    /// Set parameter `pname` of sampler `sampler` (`tex::sampler_param`)
    /// to `value`, a float's bits for a level of detail
    /// (`tex::param_is_float`), as `TextureParam` does (version 24).
    SamplerParam = 78,
    /// Make unit `unit` sample with sampler `sampler` in later draws,
    /// whatever texture it holds; sampler 0 makes it sample with that
    /// texture's own parameters (§3.8.2, version 24).
    SamplerBind = 79,
    /// Attach layer `layer` of level `level` of 3D or 2D array texture
    /// `texture` to one attachment point of a framebuffer object
    /// (`FramebufferAttachLayer`, ES 3.0.6 §4.4.2.4, version 24).
    FramebufferAttachLayer = 80,
    /// Set which color attachments a framebuffer object's fragment colors
    /// are drawn into and which one reads come from
    /// (`FramebufferBuffers`, ES 3.0.6 §4.2.1, §4.3.1, version 24).
    FramebufferBuffers = 81,
    /// Clear one buffer of the bound target to the values given, as
    /// `Clear` does under the clear state (`ClearBuffer`, ES 3.0.6
    /// §4.2.3, version 24).
    ClearBuffer = 82,
    /// Copy a rectangle of one framebuffer's read buffer, depth or
    /// stencil into a rectangle of another's draw buffers, depth or
    /// stencil (`BlitFramebuffer`, ES 3.0.6 §4.3.3, version 24).
    BlitFramebuffer = 83,
    /// Make the contents of attachments of a framebuffer undefined in a
    /// rectangle (`InvalidateFramebuffer`, ES 3.0.6 §4.5, version 24).
    InvalidateFramebuffer = 84,
    /// Give a renderbuffer multisampled storage
    /// (`RenderbufferStorageMultisample`, ES 3.0.6 §4.4.2.1, version 24).
    RenderbufferStorageMultisample = 85,
    /// Make uniform buffer binding point `index` (below
    /// `limits::MAX_UNIFORM_BUFFER_BINDINGS`) read `size` bytes at `offset`
    /// (a multiple of `limits::UNIFORM_BUFFER_OFFSET_ALIGNMENT`) of buffer
    /// `buffer`'s store, a range inside it, for the next draw record only:
    /// the draw releases every point it bound. The program in use reads
    /// its uniform block `i` from point `i` (`prog::Interface`), so the
    /// guest driver sends one for each block the program reads before each
    /// draw record (version 24).
    UniformBufferBind = 86,
    /// Make generic attribute `index`'s array read no buffer (version 24),
    /// so the array holds no binding to a buffer a `FeedbackDraw` writes:
    /// WebGL 2 refuses a capture into a buffer bound anywhere else. The
    /// array is disabled; a later draw that reads it sends its array
    /// again.
    AttribDetach = 90,
    /// `Draw` (`instances` 1) or `DrawInstanced` of `mode` while capturing
    /// the program's transform feedback varyings into the ranges of
    /// `FeedbackDraw` (OpenGL ES 3.0.6 §2.15.2, version 24).
    FeedbackDraw = 91,
    /// Make an occlusion query of `target` (`query::TARGETS`) active: the
    /// draws until the matching `QueryEnd` count toward its result
    /// (OpenGL ES 3.0.6 §2.14, §4.1.6, version 24). At most one query of
    /// each target is active.
    QueryBegin = 92,
    /// End the active query of `target` and write its result, 1 if any
    /// sample of its draws passed the depth test (§4.1.6) and else 0,
    /// as `query::RESULT_BYTES` little-endian bytes at the start of WRITE
    /// entry `dst`, before the submission retires; `query::NO_RESULT`
    /// writes it nowhere (a query deleted while active, version 24).
    QueryEnd = 93,
    /// `SurfaceBo` of a multisampled window (OpenGL ES 3.0.6 §3.3, EGL
    /// 1.5 §3.4's `EGL_SAMPLE_BUFFERS`, version 24): its color, depth and
    /// stencil are `samples` (1 to `limits::MAX_SAMPLES`) samples per
    /// pixel, device storage keyed by (the anchor's BO, the bits, the
    /// count) at the anchor's size, color of the anchor's format. Draws and
    /// clears with the window bound go to that storage; its color BO holds
    /// what the last `SurfaceResolve` left.
    SurfaceBoMultisample = 94,
    /// Resolve multisampled window `surface`'s samples into its color BO,
    /// rectangle for rectangle (version 24). Reads and copies of the
    /// window read the color BO, so the guest driver resolves before
    /// them, and before a swap hands the BO over.
    SurfaceResolve = 95,
    /// Give every sample of each pixel of a framebuffer's images the texel
    /// of an upload (`FramebufferTexels`, version 25).
    FramebufferTexels = 96,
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
            52 => Some(Op::RequireEs3Limits),
            53 => Some(Op::AttribIPointer),
            54 => Some(Op::AttribCurrentI),
            55 => Some(Op::AttribDivisor),
            56 => Some(Op::DrawInstanced),
            57 => Some(Op::DrawIndexedInstanced),
            58 => Some(Op::ProgramCreateEs3),
            60 => Some(Op::BufferCopy),
            61 => Some(Op::ReadPixelsToBuffer),
            70 => Some(Op::TexImage),
            71 => Some(Op::TexSubImage),
            72 => Some(Op::TextureBindBlack),
            73 => Some(Op::TexCopySub),
            74 => Some(Op::TexSubImageFromBuffer),
            75 => Some(Op::TexStorage),
            76 => Some(Op::SamplerCreate),
            77 => Some(Op::SamplerDestroy),
            78 => Some(Op::SamplerParam),
            79 => Some(Op::SamplerBind),
            80 => Some(Op::FramebufferAttachLayer),
            81 => Some(Op::FramebufferBuffers),
            82 => Some(Op::ClearBuffer),
            83 => Some(Op::BlitFramebuffer),
            84 => Some(Op::InvalidateFramebuffer),
            85 => Some(Op::RenderbufferStorageMultisample),
            86 => Some(Op::UniformBufferBind),
            90 => Some(Op::AttribDetach),
            91 => Some(Op::FeedbackDraw),
            92 => Some(Op::QueryBegin),
            93 => Some(Op::QueryEnd),
            94 => Some(Op::SurfaceBoMultisample),
            95 => Some(Op::SurfaceResolve),
            96 => Some(Op::FramebufferTexels),
            _ => None,
        }
    }

    /// The first stream version with this record.
    pub fn since(self) -> u16 {
        match self {
            Op::RequireEs3Limits
            | Op::AttribIPointer
            | Op::AttribCurrentI
            | Op::AttribDivisor
            | Op::DrawInstanced
            | Op::DrawIndexedInstanced
            | Op::ProgramCreateEs3
            | Op::BufferCopy
            | Op::ReadPixelsToBuffer
            | Op::TexImage
            | Op::TexSubImage
            | Op::TextureBindBlack
            | Op::TexCopySub
            | Op::TexSubImageFromBuffer
            | Op::TexStorage
            | Op::SamplerCreate
            | Op::SamplerDestroy
            | Op::SamplerParam
            | Op::SamplerBind
            | Op::FramebufferAttachLayer
            | Op::FramebufferBuffers
            | Op::ClearBuffer
            | Op::BlitFramebuffer
            | Op::InvalidateFramebuffer
            | Op::RenderbufferStorageMultisample
            | Op::AttribDetach
            | Op::FeedbackDraw
            | Op::UniformBufferBind
            | Op::QueryBegin
            | Op::QueryEnd
            | Op::SurfaceBoMultisample
            | Op::SurfaceResolve => 24,
            Op::FramebufferTexels => 25,
            _ => 23,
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
            Op::RequireEs3Limits => 0,
            Op::AttribIPointer => ATTRIB_I_POINTER_PAYLOAD_SIZE,
            Op::AttribCurrentI => ATTRIB_CURRENT_I_PAYLOAD_SIZE,
            Op::AttribDivisor => ATTRIB_DIVISOR_PAYLOAD_SIZE,
            Op::DrawInstanced => DRAW_INSTANCED_PAYLOAD_SIZE,
            Op::DrawIndexedInstanced => DRAW_INDEXED_INSTANCED_PAYLOAD_SIZE,
            Op::ProgramCreateEs3 => PROGRAM_CREATE_ES3_PAYLOAD_SIZE,
            Op::BufferCopy => BUFFER_COPY_PAYLOAD_SIZE,
            Op::ReadPixelsToBuffer => READ_PIXELS_TO_BUFFER_PAYLOAD_SIZE,
            Op::TexImage => TEX_IMAGE_PAYLOAD_SIZE,
            Op::TexSubImage => TEX_SUB_IMAGE_PAYLOAD_SIZE,
            Op::TextureBindBlack => TEXTURE_BIND_BLACK_PAYLOAD_SIZE,
            Op::TexCopySub => TEX_COPY_SUB_PAYLOAD_SIZE,
            Op::TexSubImageFromBuffer => TEX_SUB_IMAGE_FROM_BUFFER_PAYLOAD_SIZE,
            Op::TexStorage => TEX_STORAGE_PAYLOAD_SIZE,
            Op::SamplerCreate => SAMPLER_CREATE_PAYLOAD_SIZE,
            Op::SamplerDestroy => SAMPLER_DESTROY_PAYLOAD_SIZE,
            Op::SamplerParam => SAMPLER_PARAM_PAYLOAD_SIZE,
            Op::SamplerBind => SAMPLER_BIND_PAYLOAD_SIZE,
            Op::FramebufferAttachLayer => FRAMEBUFFER_ATTACH_LAYER_PAYLOAD_SIZE,
            Op::FramebufferBuffers => FRAMEBUFFER_BUFFERS_PAYLOAD_SIZE,
            Op::ClearBuffer => CLEAR_BUFFER_PAYLOAD_SIZE,
            Op::BlitFramebuffer => BLIT_FRAMEBUFFER_PAYLOAD_SIZE,
            Op::InvalidateFramebuffer => INVALIDATE_FRAMEBUFFER_PAYLOAD_SIZE,
            Op::RenderbufferStorageMultisample => RENDERBUFFER_STORAGE_MULTISAMPLE_PAYLOAD_SIZE,
            Op::UniformBufferBind => UNIFORM_BUFFER_BIND_PAYLOAD_SIZE,
            Op::AttribDetach => ATTRIB_DETACH_PAYLOAD_SIZE,
            Op::FeedbackDraw => FEEDBACK_DRAW_PAYLOAD_SIZE,
            Op::QueryBegin => QUERY_BEGIN_PAYLOAD_SIZE,
            Op::QueryEnd => QUERY_END_PAYLOAD_SIZE,
            Op::SurfaceBoMultisample => SURFACE_BO_MULTISAMPLE_PAYLOAD_SIZE,
            Op::SurfaceResolve => SURFACE_RESOLVE_PAYLOAD_SIZE,
            Op::FramebufferTexels => FRAMEBUFFER_TEXELS_PAYLOAD_SIZE,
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
    /// pixel, from a floating-point one), or from version 24 another of
    /// `fb::read_type_since` (`fb::read_pixel_bytes` per pixel).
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
    /// Two words, then the two bit counts as bytes and two zero bytes; a
    /// `samples` other than 0 (version 24) is `Op::SurfaceBoMultisample`,
    /// whose byte 10 is the count.
    SurfaceBo { surface: u32, anchor: u32, depth_bits: u8, stencil_bits: u8, samples: u8 },
    /// One word (version 24).
    SurfaceResolve { surface: u32 },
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
    /// No payload.
    RequireEs3Limits,
    AttribIPointer(AttribIPointer),
    /// `index`, `unsigned` as 0 or 1, then the four components' words.
    AttribCurrentI { index: u32, unsigned: bool, value: [u32; 4] },
    /// Two words in this order.
    AttribDivisor { index: u32, divisor: u32 },
    /// Four words in this order.
    DrawInstanced { mode: u32, first: u32, count: u32, instances: u32 },
    /// Six words in this order.
    DrawIndexedInstanced { mode: u32, count: u32, type_: u32, buffer: u32, offset: u32, instances: u32 },
    /// Five words in this order.
    BufferCopy { read: u32, write: u32, read_offset: u32, write_offset: u32, size: u32 },
    ReadPixelsToBuffer(ReadPixelsToBuffer),
    TexImage(TexImage),
    TexSubImage(TexSubImage),
    /// Three words in this order.
    TextureBindBlack { unit: u32, target: u32, kind: u32 },
    TexCopySub(TexCopySub),
    TexSubImageFromBuffer(TexSubImageFromBuffer),
    TexStorage(TexStorage),
    SamplerCreate { sampler: u32 },
    SamplerDestroy { sampler: u32 },
    /// Three words in this order.
    SamplerParam { sampler: u32, pname: u32, value: u32 },
    /// Two words in this order.
    SamplerBind { unit: u32, sampler: u32 },
    FramebufferAttachLayer(FramebufferAttachLayer),
    /// Three words in this order: `draw` is a mask of `fb::DRAW_MASK`
    /// bits, `read` `fb::READ_NONE` or a color attachment point.
    FramebufferBuffers { framebuffer: u32, draw: u32, read: u32 },
    ClearBuffer(ClearBuffer),
    BlitFramebuffer(BlitFramebuffer),
    InvalidateFramebuffer(InvalidateFramebuffer),
    RenderbufferStorageMultisample(RenderbufferStorageMultisample),
    FramebufferTexels(FramebufferTexels),
    /// Four words in this order.
    UniformBufferBind { index: u32, buffer: u32, offset: u32, size: u32 },
    /// One word.
    AttribDetach { index: u32 },
    FeedbackDraw(FeedbackDraw),
    /// One word.
    QueryBegin { target: u32 },
    /// Two words in this order.
    QueryEnd { target: u32, dst: u32 },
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

    pub fn from_words(p: &[u8]) -> DrawState {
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
///
/// `varyings`, `mode` and `blocks` are `ProgramCreateEs3`'s three further
/// words: the interface table's captured varyings, the transform feedback
/// buffer mode (0 with no varyings) and the table's uniform blocks. A
/// program with none of them has 0 for all three and is a `ProgramCreate`
/// record, so the encoder writes the record its fields describe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramCreate {
    pub program: u32,
    pub vertex: u32,
    pub fragment: u32,
    pub interface: u32,
    pub attributes: u32,
    pub uniforms: u32,
    pub varyings: u32,
    pub mode: u32,
    pub blocks: u32,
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

/// `AttribIPointer`'s payload: six words in this order. As
/// `AttribPointer` without `normalized`: integer components are never
/// normalized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttribIPointer {
    pub index: u32,
    pub buffer: u32,
    pub size: i32,
    pub type_: u32,
    pub stride: i32,
    pub offset: u32,
}

/// `FeedbackDraw`'s payload: `mode`, `first`, `count`, `instances`,
/// `discard` as 0 or 1, then each range's `buffer`, `offset` and `size`.
///
/// The draw is `Draw`'s (`instances` 1) or `DrawInstanced`'s, of a mode
/// `draw::feedback_mode_ok` takes, while the program in use captures its
/// transform feedback varyings: binding point `i` writes `ranges[i]`, the
/// `size` bytes at `offset` of buffer `buffer`'s store, from its start.
/// The points used are a prefix of `ranges`, one for each buffer the
/// program's buffer mode writes; an unused point has buffer 0 and offset
/// and size 0. `discard` draws with `GL_RASTERIZER_DISCARD`: the
/// primitives are captured and never rasterized.
///
/// The guest driver models the session OpenGL ES 3.0 keeps open across
/// draws (`glBeginTransformFeedback` to `glEndTransformFeedback`, with
/// pauses): each capturing draw is a record of its own whose ranges start
/// where the session's writes reached, so no WebGL transform feedback
/// state lives between records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedbackDraw {
    pub mode: u32,
    pub first: u32,
    pub count: u32,
    pub instances: u32,
    pub discard: bool,
    pub ranges: [FeedbackRange; draw::FEEDBACK_POINTS],
}

/// One binding point of a `FeedbackDraw`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeedbackRange {
    pub buffer: u32,
    pub offset: u32,
    pub size: u32,
}

impl FeedbackDraw {
    /// The binding points the draw writes: those before the first with
    /// buffer 0.
    pub fn points(&self) -> usize {
        self.ranges.iter().position(|r| r.buffer == 0).unwrap_or(self.ranges.len())
    }
}

/// `ReadPixelsToBuffer`'s payload: nine words in this order, `flip` 0 or
/// 1. The rectangle is `ReadPixels`'s (`w`x`h` at (`x`, `y`) of the bound
/// target, as the target stores it) and so is `type_`, `tex::UNSIGNED_BYTE`
/// (RGBA bytes) or `tex::FLOAT` (RGBA floats, of a floating-point color
/// buffer). Row `j` of the rectangle, from its bottom, lands at
/// `offset + j * stride` of buffer `buffer`'s store, or with `flip` at
/// `offset + (h - 1 - j) * stride`: a window surface is stored top row
/// first, and GL's rows run bottom up. Bytes between rows keep their
/// values, so the rows may follow the caller's `GL_PACK_ALIGNMENT` or a
/// clipped rectangle may land inside a larger one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadPixelsToBuffer {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub type_: u32,
    pub buffer: u32,
    pub offset: u32,
    pub stride: u32,
    pub flip: bool,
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

/// `FramebufferAttachLayer`'s payload (stream version 24): five words in
/// this order. `texture` is a 3D or 2D array texture, `level` one of its
/// target's levels (`tex::max_size`) and `layer` a slice or layer within
/// that level's largest depth (`tex::max_depth`), or `texture` is 0 with
/// `level` and `layer` 0, which detaches the point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferAttachLayer {
    pub framebuffer: u32,
    pub attachment: u32,
    pub texture: u32,
    pub level: i32,
    pub layer: i32,
}

/// `ClearBuffer`'s payload (stream version 24): nine words in this order,
/// `value` as a color's four words (a float's bits for `fb::CLEAR_FLOAT`)
/// and `depth` as a float's bits. `buffer` is one of `fb::CLEAR_COLOR`
/// (`drawbuffer` below `fb::COLOR_ATTACHMENTS`, with `kind` and `value`),
/// `fb::CLEAR_DEPTH` (`depth`), `fb::CLEAR_STENCIL` (`stencil`) or
/// `fb::CLEAR_DEPTH_STENCIL` (both); a word the buffer does not read is
/// 0, as `drawbuffer` is for all but a color clear (`valid`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearBuffer {
    pub buffer: u32,
    pub drawbuffer: i32,
    pub kind: u32,
    pub value: [u32; 4],
    pub depth: f32,
    pub stencil: i32,
}

impl ClearBuffer {
    /// Whether the record is one a renderer can be given: the words its
    /// buffer reads are in range (a depth in [0, 1], which ES 3.0.6 §4.2.3
    /// clamps it to and the guest driver sends clamped), and the others 0.
    pub fn valid(&self) -> bool {
        let depth_ok = self.depth.is_finite() && (0.0..=1.0).contains(&self.depth);
        let no_color = self.kind == 0 && self.value == [0; 4];
        match self.buffer {
            fb::CLEAR_COLOR => {
                (0..fb::COLOR_ATTACHMENTS as i32).contains(&self.drawbuffer)
                    && self.kind <= fb::CLEAR_UINT
                    && self.depth.to_bits() == 0
                    && self.stencil == 0
            }
            fb::CLEAR_DEPTH => self.drawbuffer == 0 && no_color && depth_ok && self.stencil == 0,
            fb::CLEAR_STENCIL => self.drawbuffer == 0 && no_color && self.depth.to_bits() == 0,
            fb::CLEAR_DEPTH_STENCIL => self.drawbuffer == 0 && no_color && depth_ok,
            _ => false,
        }
    }
}

/// `BlitFramebuffer`'s payload (stream version 24): seventeen words in
/// this order. `read` and `draw` are framebuffer objects, or 0 for the
/// bound surface; `src` and `dst` are each rectangle's x0, y0, x1 and y1
/// in the framebuffers' storage (the guest driver has flipped a window
/// surface's y); `mask` is a nonzero set of `fb::BLIT_MASK` bits and
/// `filter` `tex::NEAREST`, or `tex::LINEAR` for color alone; `resolve`'s
/// five words follow (`valid`). The read framebuffer's read buffer is
/// read, and the draw framebuffer's draw buffers written, as
/// `FramebufferBuffers` set them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlitFramebuffer {
    pub read: u32,
    pub draw: u32,
    pub src: [i32; 4],
    pub dst: [i32; 4],
    pub mask: u32,
    pub filter: u32,
    pub resolve: BlitResolve,
}

/// How a blit reaches its destination through a copy: all zero for a
/// direct blit. Two blits WebGL 2 refuses go through one. A window
/// surface is stored top row first, so a resolve onto it whose
/// rectangles are the same in GL coordinates (ES 3.0.6 §4.3.3) is
/// mirrored in storage, which a multisampled read refuses; and WebGL 2
/// refuses a blit whose read and draw buffers are one image, which ES 3.0
/// allows. The part of the read framebuffer from its origin, `width` by
/// `height`, is copied first into single-sampled images of these formats
/// (a resolve, from a multisampled one), and that copy is blitted `src`
/// onto `dst`. `color` is the read buffer's renderbuffer format, `depth`
/// and `stencil` the read framebuffer's at those points, each nonzero
/// exactly when `mask` has its bit; a depth and a stencil format both
/// given are one depth-stencil format, one image at both points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlitResolve {
    pub width: i32,
    pub height: i32,
    pub color: u32,
    pub depth: u32,
    pub stencil: u32,
}

impl BlitFramebuffer {
    /// Whether the record is one a renderer can be given (ES 3.0.6
    /// §4.3.3's mask and filter rules, and a copy whose images are
    /// renderbuffer formats). Whether the two framebuffers'
    /// buffers and sample counts fit each other the guest driver decides.
    pub fn valid(&self) -> bool {
        let mask_ok = self.mask != 0 && self.mask & !fb::BLIT_MASK == 0;
        let filter_ok = self.filter == tex::NEAREST || (self.filter == tex::LINEAR && self.mask == CLEAR_COLOR_BIT);
        mask_ok && filter_ok && (self.resolve == BlitResolve::default() || self.resolve_valid())
    }

    fn resolve_valid(&self) -> bool {
        let r = &self.resolve;
        let size = 1..=limits::MAX_RENDERBUFFER_SIZE;
        // The format given for each bit `mask` has, and none for the others.
        let named = |bit: u32, format: u32, fits: fn(u32) -> bool| {
            if self.mask & bit != 0 { fits(format) && fb::renderbuffer_format_since(format).is_some() } else { format == 0 }
        };
        let color = |f: u32| !fb::has_depth(f) && !fb::has_stencil(f);
        let one_image = r.depth == 0 || r.stencil == 0 || r.depth == r.stencil;
        size.contains(&r.width)
            && size.contains(&r.height)
            && named(CLEAR_COLOR_BIT, r.color, color)
            && named(CLEAR_DEPTH_BIT, r.depth, fb::has_depth)
            && named(CLEAR_STENCIL_BIT, r.stencil, fb::has_stencil)
            && one_image
    }
}

/// `InvalidateFramebuffer`'s payload (stream version 24): six words in this
/// order. `framebuffer` is a framebuffer object, or 0 for the bound
/// surface; `attachments` a nonzero set of `fb::ATTACHMENT_MASK` bits
/// (`fb::SURFACE_ATTACHMENTS` of the surface); `x`, `y`, `w` and `h` the
/// rectangle in the framebuffer's storage, with `w` and `h` non-negative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidateFramebuffer {
    pub framebuffer: u32,
    pub attachments: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl InvalidateFramebuffer {
    /// Whether the record is one a renderer can be given.
    pub fn valid(&self) -> bool {
        let points = if self.framebuffer == 0 { fb::SURFACE_ATTACHMENTS } else { fb::ATTACHMENT_MASK };
        self.attachments != 0 && self.attachments & !points == 0 && self.w >= 0 && self.h >= 0
    }
}

/// `RenderbufferStorageMultisample`'s payload (stream version 24): five
/// words in this order. `samples` is 1 to `limits::MAX_SAMPLES`, and
/// `internalformat` a renderbuffer format of version 24 that is not an
/// integer one (`valid`); the executor checks the size as for
/// `RenderbufferStorage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderbufferStorageMultisample {
    pub renderbuffer: u32,
    pub samples: i32,
    pub internalformat: u32,
    pub width: i32,
    pub height: i32,
}

impl RenderbufferStorageMultisample {
    /// Whether the sample count and format are ones a renderer stores.
    pub fn valid(&self) -> bool {
        (1..=limits::MAX_SAMPLES).contains(&self.samples)
            && fb::renderbuffer_format_since(self.internalformat).is_some()
            && !fb::is_integer(self.internalformat)
    }
}

/// `FramebufferTexels`'s payload (stream version 25): seven words in this
/// order. `framebuffer` is a framebuffer object, or 0 for the bound
/// surface. Entry `buffer` holds, from `buffer_offset`, `width` by `height`
/// texels of `format` and `type_` in tight rows, bottom row first: the
/// pixels of the framebuffer from its origin. `RGBA` texels go to every
/// sample of the color that its draw buffer 0 names, `DEPTH_COMPONENT`
/// texels to every sample of its depth, and `DEPTH_STENCIL` texels to every
/// sample of its depth and of its stencil, and `STENCIL_INDEX` texels to
/// every sample of its stencil. No fragment operation applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramebufferTexels {
    pub framebuffer: u32,
    pub format: u32,
    pub type_: u32,
    pub width: i32,
    pub height: i32,
    pub buffer: u32,
    pub buffer_offset: u32,
}

impl FramebufferTexels {
    /// The bytes of one texel: 4 of `RGBA` bytes, 1 of a `STENCIL_INDEX`
    /// byte, or those of the pair of a depth or a depth-stencil format (ES
    /// 3.0.6 Table 3.2). `None` for a pair that the record does not take.
    pub fn texel_bytes(&self) -> Option<u32> {
        match (self.format, self.type_) {
            (tex::RGBA, tex::UNSIGNED_BYTE) => return Some(4),
            (tex::STENCIL_INDEX, tex::UNSIGNED_BYTE) => return Some(1),
            _ => {}
        }
        let depth = |&&(internalformat, format, type_, _): &&(u32, u32, u32, u32)| {
            fb::has_depth(internalformat) && (format, type_) == (self.format, self.type_)
        };
        tex::SIZED_PAIRS.iter().find(depth).map(|pair| pair.3)
    }

    /// Whether the size and the pair are ones a renderer can be given.
    pub fn valid(&self) -> bool {
        let size = 1..=limits::MAX_RENDERBUFFER_SIZE;
        size.contains(&self.width) && size.contains(&self.height) && self.texel_bytes().is_some()
    }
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

/// `TexImage`'s payload (stream version 24): eleven words in this order.
/// The OpenGL ES 3.0 form of `TextureImage`: `internalformat` is a sized
/// internal format with (`format`, `type_`) a row of ES 3.0.6 Table 3.2
/// for it, or an unsized one with a row of Table 3.3
/// (`tex::es3_pixel_bytes`); the data is `depth` images of tight rows.
/// A 2D image or a cube face has `depth` 1; a 3D or 2D array image's
/// depth is at most `tex::max_depth`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexImage {
    pub texture: u32,
    /// `tex::TEXTURE_2D`, a cube face, `tex::TEXTURE_3D` or
    /// `tex::TEXTURE_2D_ARRAY` (`tex::es3_image_target`).
    pub target: u32,
    pub level: i32,
    pub internalformat: u32,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    pub format: u32,
    pub type_: u32,
    /// A buffer table index, or `tex::NO_BUFFER`.
    pub buffer: u32,
    /// Where the tight rows start in entry `buffer` (0 with
    /// `tex::NO_BUFFER`).
    pub buffer_offset: u32,
}

/// `TexSubImage`'s payload (stream version 24): thirteen words in this
/// order. The OpenGL ES 3.0 form of `TextureSubImage`: (`format`,
/// `type_`) is a row of ES 3.0.6 Table 3.2 or 3.3 for the image's internal
/// format, and the region is `width`x`height`x`depth` at (`x`, `y`, `z`);
/// a 2D image or a cube face has `z` 0 and `depth` 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexSubImage {
    pub texture: u32,
    pub target: u32,
    pub level: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    pub format: u32,
    pub type_: u32,
    pub buffer: u32,
    pub buffer_offset: u32,
}

/// `TexCopySub`'s payload (stream version 24): fourteen words in this
/// order. `TextureCopySub`'s for one layer of a 3D or 2D array image:
/// `target` is `tex::TEXTURE_3D` or `tex::TEXTURE_2D_ARRAY`, the image's,
/// and `zoffset` the layer the rectangle lands in. The pairs and the
/// rectangle obey `TextureCopySub`'s rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexCopySub {
    pub texture: u32,
    pub target: u32,
    pub level: i32,
    pub xoffset: i32,
    pub yoffset: i32,
    pub zoffset: i32,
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

/// `TexSubImageFromBuffer`'s payload (stream version 24): sixteen words in
/// this order. A `TexSubImage` whose pixels come from buffer `buffer`'s
/// store (a buffer name, not a buffer table entry) instead of a READ
/// entry: `depth` images from byte `offset`, each `image_height` rows (0:
/// `height`) of `row_length` pixels (0: `width`), each row padded to
/// `alignment` (`tex::unpack_end`). The unpack skips are part of
/// `offset`, as OpenGL ES 3.0 applies them before the first pixel (ES
/// 3.0.6 §3.7.1). `offset` is a multiple of the type's element
/// (`tex::type_unit`), and the bytes lie inside the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexSubImageFromBuffer {
    pub texture: u32,
    pub target: u32,
    pub level: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
    pub format: u32,
    pub type_: u32,
    pub buffer: u32,
    pub offset: u32,
    pub row_length: i32,
    pub image_height: i32,
    pub alignment: u32,
}

/// `TexStorage`'s payload (stream version 24): seven words in this order.
/// Texture `texture` of `target`, its own target, gets images 0 through
/// `levels - 1` of sized internal format `internalformat` (`tex::sized`),
/// each half the size of the one before and at least 1 (a 2D array's
/// layer count, `depth`, at every level), with unspecified contents; it
/// is then immutable (ES 3.0.6 §3.8.4). A 2D or cube map texture's
/// `depth` is 1, and a cube map's level 0 is square. `levels` is at least
/// 1 and at most `tex::storage_max_levels`; every size is positive and
/// within level 0's `tex::max_size` and `tex::max_depth`; a 3D texture is
/// of no depth or depth-stencil format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TexStorage {
    pub texture: u32,
    pub target: u32,
    pub levels: i32,
    pub internalformat: u32,
    pub width: i32,
    pub height: i32,
    pub depth: i32,
}

impl TexStorage {
    /// Whether the record's sizes, levels and format are ones the
    /// payload's rules allow, for a texture of its `target`.
    pub fn valid(&self) -> bool {
        let Some(sized) = tex::sized(self.internalformat) else { return false };
        let (Some(max), Some(max_depth)) = (tex::max_size(self.target, 0), tex::max_depth(self.target, 0)) else {
            return false;
        };
        let target_ok = tex::target_since(self.target).is_some();
        let square = self.target != tex::TEXTURE_CUBE_MAP || self.width == self.height;
        let depth_ok = if matches!(self.target, tex::TEXTURE_3D | tex::TEXTURE_2D_ARRAY) {
            (1..=max_depth).contains(&self.depth)
        } else {
            self.depth == 1
        };
        let max_levels = tex::storage_max_levels(self.target, self.width, self.height, self.depth);
        target_ok
            && (1..=max).contains(&self.width)
            && (1..=max).contains(&self.height)
            && depth_ok
            && square
            && (1..=max_levels).contains(&self.levels)
            && !(self.target == tex::TEXTURE_3D && sized.depth_bits + sized.stencil_bits > 0)
    }
}

/// `TextureCopy`'s payload: eight words in this order. `x, y, width,
/// height` is the source rectangle in the bound surface. `internalformat`
/// is one of `tex::FORMATS`, or (stream version 24) a sized color format
/// (`tex::sized`) whose component sizes the guest driver has matched to
/// the color buffer's (ES 3.0.6 §3.8.5); with `COPY_FLIP_Y`, whose
/// source is an RGBA8 window surface, only `tex::R8`, `tex::RG8`,
/// `tex::RGB8` or `tex::RGBA8`.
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
/// pairs, the source's of RGB or RGBA; or (stream version 24), for a copy
/// into a sized image without `COPY_FLIP_Y`, both are the same
/// `tex::ES3_COPY_PAIRS` pair. The rectangle lies inside the bound color
/// buffer.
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
    /// A record newer than the stream's version (`Op::since`).
    RecordTooNew { op: u16 },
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
            Command::FramebufferAttachLayer(a) => self.words(
                Op::FramebufferAttachLayer,
                &[a.framebuffer, a.attachment, a.texture, a.level as u32, a.layer as u32],
            ),
            Command::FramebufferBuffers { framebuffer, draw, read } => {
                self.words(Op::FramebufferBuffers, &[framebuffer, draw, read])
            }
            Command::ClearBuffer(c) => self.words(
                Op::ClearBuffer,
                &[
                    c.buffer, c.drawbuffer as u32, c.kind, c.value[0], c.value[1], c.value[2], c.value[3],
                    c.depth.to_bits(), c.stencil as u32,
                ],
            ),
            Command::BlitFramebuffer(b) => {
                let [s0, s1, s2, s3] = b.src.map(|v| v as u32);
                let [d0, d1, d2, d3] = b.dst.map(|v| v as u32);
                let r = &b.resolve;
                self.words(
                    Op::BlitFramebuffer,
                    &[
                        b.read, b.draw, s0, s1, s2, s3, d0, d1, d2, d3, b.mask, b.filter, r.width as u32,
                        r.height as u32, r.color, r.depth, r.stencil,
                    ],
                )
            }
            Command::InvalidateFramebuffer(i) => self.words(
                Op::InvalidateFramebuffer,
                &[i.framebuffer, i.attachments, i.x as u32, i.y as u32, i.w as u32, i.h as u32],
            ),
            Command::RenderbufferStorageMultisample(r) => self.words(
                Op::RenderbufferStorageMultisample,
                &[r.renderbuffer, r.samples as u32, r.internalformat, r.width as u32, r.height as u32],
            ),
            Command::FramebufferTexels(t) => self.words(
                Op::FramebufferTexels,
                &[t.framebuffer, t.format, t.type_, t.width as u32, t.height as u32, t.buffer, t.buffer_offset],
            ),
            Command::AttribDetach { index } => self.words(Op::AttribDetach, &[index]),
            Command::QueryBegin { target } => self.words(Op::QueryBegin, &[target]),
            Command::QueryEnd { target, dst } => self.words(Op::QueryEnd, &[target, dst]),
            Command::FeedbackDraw(f) => {
                let mut words = [0u32; FEEDBACK_DRAW_PAYLOAD_SIZE as usize / 4];
                words[..5].copy_from_slice(&[f.mode, f.first, f.count, f.instances, u32::from(f.discard)]);
                for (i, r) in f.ranges.iter().enumerate() {
                    words[5 + 3 * i..8 + 3 * i].copy_from_slice(&[r.buffer, r.offset, r.size]);
                }
                self.words(Op::FeedbackDraw, &words)
            }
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
            Command::ProgramCreate(p) if (p.varyings, p.mode, p.blocks) == (0, 0, 0) => self.words(
                Op::ProgramCreate,
                &[p.program, p.vertex, p.fragment, p.interface, p.attributes, p.uniforms],
            ),
            Command::ProgramCreate(p) => self.words(
                Op::ProgramCreateEs3,
                &[p.program, p.vertex, p.fragment, p.interface, p.attributes, p.uniforms, p.varyings, p.mode, p.blocks],
            ),
            Command::UniformBufferBind { index, buffer, offset, size } => {
                self.words(Op::UniformBufferBind, &[index, buffer, offset, size])
            }
            Command::ProgramDestroy { program } => self.words(Op::ProgramDestroy, &[program]),
            Command::ProgramUse { program } => self.words(Op::ProgramUse, &[program]),
            Command::DrawState(d) => self.words(Op::DrawState, &d.to_words()),
            Command::TextureBind { unit, target, texture } => self.words(Op::TextureBind, &[unit, target, texture]),
            Command::Draw { mode, first, count } => self.words(Op::Draw, &[mode, first, count]),
            Command::DrawIndexed { mode, count, type_, buffer, offset } => {
                self.words(Op::DrawIndexed, &[mode, count, type_, buffer, offset])
            }
            Command::SurfaceBo { surface, anchor, depth_bits, stencil_bits, samples } => {
                let bits = u32::from(depth_bits) | u32::from(stencil_bits) << 8 | u32::from(samples) << 16;
                let op = if samples == 0 { Op::SurfaceBo } else { Op::SurfaceBoMultisample };
                self.words(op, &[surface, anchor, bits])
            }
            Command::SurfaceResolve { surface } => self.words(Op::SurfaceResolve, &[surface]),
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
            Command::RequireEs3Limits => self.words(Op::RequireEs3Limits, &[]),
            Command::AttribIPointer(a) => self.words(
                Op::AttribIPointer,
                &[a.index, a.buffer, a.size as u32, a.type_, a.stride as u32, a.offset],
            ),
            Command::AttribCurrentI { index, unsigned, value: [x, y, z, w] } => {
                self.words(Op::AttribCurrentI, &[index, u32::from(unsigned), x, y, z, w])
            }
            Command::AttribDivisor { index, divisor } => self.words(Op::AttribDivisor, &[index, divisor]),
            Command::DrawInstanced { mode, first, count, instances } => {
                self.words(Op::DrawInstanced, &[mode, first, count, instances])
            }
            Command::DrawIndexedInstanced { mode, count, type_, buffer, offset, instances } => {
                self.words(Op::DrawIndexedInstanced, &[mode, count, type_, buffer, offset, instances])
            }
            Command::BufferCopy { read, write, read_offset, write_offset, size } => {
                self.words(Op::BufferCopy, &[read, write, read_offset, write_offset, size])
            }
            Command::TexImage(t) => self.words(
                Op::TexImage,
                &[
                    t.texture, t.target, t.level as u32, t.internalformat, t.width as u32, t.height as u32,
                    t.depth as u32, t.format, t.type_, t.buffer, t.buffer_offset,
                ],
            ),
            Command::TexSubImage(t) => self.words(
                Op::TexSubImage,
                &[
                    t.texture, t.target, t.level as u32, t.x as u32, t.y as u32, t.z as u32, t.width as u32,
                    t.height as u32, t.depth as u32, t.format, t.type_, t.buffer, t.buffer_offset,
                ],
            ),
            Command::TextureBindBlack { unit, target, kind } => {
                self.words(Op::TextureBindBlack, &[unit, target, kind])
            }
            Command::TexCopySub(t) => self.words_flags(
                Op::TexCopySub,
                if t.flip_y { COPY_FLIP_Y } else { 0 },
                &[
                    t.texture, t.target, t.level as u32, t.xoffset as u32, t.yoffset as u32, t.zoffset as u32,
                    t.x as u32, t.y as u32, t.width as u32, t.height as u32, t.format, t.type_, t.source_format,
                    t.source_type,
                ],
            ),
            Command::TexStorage(t) => self.words(
                Op::TexStorage,
                &[
                    t.texture, t.target, t.levels as u32, t.internalformat, t.width as u32, t.height as u32,
                    t.depth as u32,
                ],
            ),
            Command::SamplerCreate { sampler } => self.words(Op::SamplerCreate, &[sampler]),
            Command::SamplerDestroy { sampler } => self.words(Op::SamplerDestroy, &[sampler]),
            Command::SamplerParam { sampler, pname, value } => self.words(Op::SamplerParam, &[sampler, pname, value]),
            Command::SamplerBind { unit, sampler } => self.words(Op::SamplerBind, &[unit, sampler]),
            Command::TexSubImageFromBuffer(t) => self.words(
                Op::TexSubImageFromBuffer,
                &[
                    t.texture, t.target, t.level as u32, t.x as u32, t.y as u32, t.z as u32, t.width as u32,
                    t.height as u32, t.depth as u32, t.format, t.type_, t.buffer, t.offset, t.row_length as u32,
                    t.image_height as u32, t.alignment,
                ],
            ),
            Command::ReadPixelsToBuffer(r) => self.words(
                Op::ReadPixelsToBuffer,
                &[r.x as u32, r.y as u32, r.w as u32, r.h as u32, r.type_, r.buffer, r.offset, r.stride, u32::from(r.flip)],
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
    /// The header's version, within the accepted range.
    pub version: u16,
    pub records: RecordIter<'a>,
}

#[derive(Clone)]
pub struct RecordIter<'a> {
    rest: &'a [u8],
    version: u16,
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
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if !(KGPU_STREAM_MIN_VERSION..=KGPU_STREAM_VERSION).contains(&version) {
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
    Ok(Decoded { context, version, records: RecordIter { rest: &bytes[STREAM_HEADER_SIZE..end], version } })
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
        // A program linked before a record existed never writes it, so one
        // in an older stream is malformed, not a request to honour.
        if known.since() > self.version {
            return Err(StreamError::RecordTooNew { op });
        }
        if known.payload_size() != len {
            return Err(StreamError::BadLength { op, len });
        }
        let p = &b[RECORD_HEADER_SIZE..total];
        // Version 18: only the copies take a flag, and only COPY_FLIP_Y.
        let allowed =
            if matches!(known, Op::TextureCopy | Op::TextureCopySub | Op::TexCopySub) { COPY_FLIP_Y } else { 0 };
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
                if !fb::read_type_since(type_).is_some_and(|since| since <= self.version) {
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
            Op::FramebufferAttachLayer => Command::FramebufferAttachLayer(FramebufferAttachLayer {
                framebuffer: u32_at(p, 0),
                attachment: u32_at(p, 4),
                texture: u32_at(p, 8),
                level: i32_at(p, 12),
                layer: i32_at(p, 16),
            }),
            Op::FramebufferBuffers => {
                Command::FramebufferBuffers { framebuffer: u32_at(p, 0), draw: u32_at(p, 4), read: u32_at(p, 8) }
            }
            Op::ClearBuffer => Command::ClearBuffer(ClearBuffer {
                buffer: u32_at(p, 0),
                drawbuffer: i32_at(p, 4),
                kind: u32_at(p, 8),
                value: [u32_at(p, 12), u32_at(p, 16), u32_at(p, 20), u32_at(p, 24)],
                depth: f32_at(p, 28),
                stencil: i32_at(p, 32),
            }),
            Op::BlitFramebuffer => Command::BlitFramebuffer(BlitFramebuffer {
                read: u32_at(p, 0),
                draw: u32_at(p, 4),
                src: [i32_at(p, 8), i32_at(p, 12), i32_at(p, 16), i32_at(p, 20)],
                dst: [i32_at(p, 24), i32_at(p, 28), i32_at(p, 32), i32_at(p, 36)],
                mask: u32_at(p, 40),
                filter: u32_at(p, 44),
                resolve: BlitResolve {
                    width: i32_at(p, 48),
                    height: i32_at(p, 52),
                    color: u32_at(p, 56),
                    depth: u32_at(p, 60),
                    stencil: u32_at(p, 64),
                },
            }),
            Op::InvalidateFramebuffer => Command::InvalidateFramebuffer(InvalidateFramebuffer {
                framebuffer: u32_at(p, 0),
                attachments: u32_at(p, 4),
                x: i32_at(p, 8),
                y: i32_at(p, 12),
                w: i32_at(p, 16),
                h: i32_at(p, 20),
            }),
            Op::RenderbufferStorageMultisample => {
                Command::RenderbufferStorageMultisample(RenderbufferStorageMultisample {
                    renderbuffer: u32_at(p, 0),
                    samples: i32_at(p, 4),
                    internalformat: u32_at(p, 8),
                    width: i32_at(p, 12),
                    height: i32_at(p, 16),
                })
            }
            Op::AttribDetach => Command::AttribDetach { index: u32_at(p, 0) },
            Op::FeedbackDraw => {
                let range = |i: usize| FeedbackRange {
                    buffer: u32_at(p, 20 + 12 * i),
                    offset: u32_at(p, 24 + 12 * i),
                    size: u32_at(p, 28 + 12 * i),
                };
                Command::FeedbackDraw(FeedbackDraw {
                    mode: u32_at(p, 0),
                    first: u32_at(p, 4),
                    count: u32_at(p, 8),
                    instances: u32_at(p, 12),
                    discard: flag_at(p, 16).ok_or(StreamError::BadField { op })?,
                    ranges: core::array::from_fn(range),
                })
            }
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
            Op::ProgramCreate | Op::ProgramCreateEs3 => {
                let es3 = known == Op::ProgramCreateEs3;
                let (varyings, mode, blocks) =
                    if es3 { (u32_at(p, 24), u32_at(p, 28), u32_at(p, 32)) } else { (0, 0, 0) };
                // An ES 3.0 record captures something in a GL buffer mode
                // or nothing in none, and has something to capture or
                // read, which keeps it apart from a `ProgramCreate`. The
                // counts' bounds are the executor's (`EINVAL`).
                let captures = match (varyings, mode) {
                    (0, 0) => false,
                    (1.., prog::INTERLEAVED_ATTRIBS | prog::SEPARATE_ATTRIBS) => true,
                    _ => return Err(StreamError::BadField { op }),
                };
                if es3 && !captures && blocks == 0 {
                    return Err(StreamError::BadField { op });
                }
                Command::ProgramCreate(ProgramCreate {
                    program: u32_at(p, 0),
                    vertex: u32_at(p, 4),
                    fragment: u32_at(p, 8),
                    interface: u32_at(p, 12),
                    attributes: u32_at(p, 16),
                    uniforms: u32_at(p, 20),
                    varyings,
                    mode,
                    blocks,
                })
            }
            Op::QueryBegin => Command::QueryBegin { target: u32_at(p, 0) },
            Op::QueryEnd => Command::QueryEnd { target: u32_at(p, 0), dst: u32_at(p, 4) },
            Op::UniformBufferBind => Command::UniformBufferBind {
                index: u32_at(p, 0),
                buffer: u32_at(p, 4),
                offset: u32_at(p, 8),
                size: u32_at(p, 12),
            },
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
                Command::SurfaceBo {
                    surface: u32_at(p, 0),
                    anchor: u32_at(p, 4),
                    depth_bits: p[8],
                    stencil_bits: p[9],
                    samples: 0,
                }
            }
            // A count of 0 is `SurfaceBo`'s encoding, never this one's.
            Op::SurfaceBoMultisample => {
                if p[10] == 0 || p[11] != 0 {
                    return Err(StreamError::BadField { op });
                }
                Command::SurfaceBo {
                    surface: u32_at(p, 0),
                    anchor: u32_at(p, 4),
                    depth_bits: p[8],
                    stencil_bits: p[9],
                    samples: p[10],
                }
            }
            Op::SurfaceResolve => Command::SurfaceResolve { surface: u32_at(p, 0) },
            Op::FramebufferTexels => Command::FramebufferTexels(FramebufferTexels {
                framebuffer: u32_at(p, 0),
                format: u32_at(p, 4),
                type_: u32_at(p, 8),
                width: i32_at(p, 12),
                height: i32_at(p, 16),
                buffer: u32_at(p, 20),
                buffer_offset: u32_at(p, 24),
            }),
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
            Op::RequireEs3Limits => Command::RequireEs3Limits,
            Op::AttribIPointer => Command::AttribIPointer(AttribIPointer {
                index: u32_at(p, 0),
                buffer: u32_at(p, 4),
                size: i32_at(p, 8),
                type_: u32_at(p, 12),
                stride: i32_at(p, 16),
                offset: u32_at(p, 20),
            }),
            Op::AttribCurrentI => Command::AttribCurrentI {
                index: u32_at(p, 0),
                unsigned: flag_at(p, 4).ok_or(StreamError::BadField { op })?,
                value: [u32_at(p, 8), u32_at(p, 12), u32_at(p, 16), u32_at(p, 20)],
            },
            Op::AttribDivisor => Command::AttribDivisor { index: u32_at(p, 0), divisor: u32_at(p, 4) },
            Op::DrawInstanced => Command::DrawInstanced {
                mode: u32_at(p, 0),
                first: u32_at(p, 4),
                count: u32_at(p, 8),
                instances: u32_at(p, 12),
            },
            Op::DrawIndexedInstanced => Command::DrawIndexedInstanced {
                mode: u32_at(p, 0),
                count: u32_at(p, 4),
                type_: u32_at(p, 8),
                buffer: u32_at(p, 12),
                offset: u32_at(p, 16),
                instances: u32_at(p, 20),
            },
            Op::BufferCopy => Command::BufferCopy {
                read: u32_at(p, 0),
                write: u32_at(p, 4),
                read_offset: u32_at(p, 8),
                write_offset: u32_at(p, 12),
                size: u32_at(p, 16),
            },
            Op::TexImage => Command::TexImage(TexImage {
                texture: u32_at(p, 0),
                target: u32_at(p, 4),
                level: i32_at(p, 8),
                internalformat: u32_at(p, 12),
                width: i32_at(p, 16),
                height: i32_at(p, 20),
                depth: i32_at(p, 24),
                format: u32_at(p, 28),
                type_: u32_at(p, 32),
                buffer: u32_at(p, 36),
                buffer_offset: u32_at(p, 40),
            }),
            Op::TexSubImage => Command::TexSubImage(TexSubImage {
                texture: u32_at(p, 0),
                target: u32_at(p, 4),
                level: i32_at(p, 8),
                x: i32_at(p, 12),
                y: i32_at(p, 16),
                z: i32_at(p, 20),
                width: i32_at(p, 24),
                height: i32_at(p, 28),
                depth: i32_at(p, 32),
                format: u32_at(p, 36),
                type_: u32_at(p, 40),
                buffer: u32_at(p, 44),
                buffer_offset: u32_at(p, 48),
            }),
            Op::TextureBindBlack => {
                Command::TextureBindBlack { unit: u32_at(p, 0), target: u32_at(p, 4), kind: u32_at(p, 8) }
            }
            Op::TexCopySub => Command::TexCopySub(TexCopySub {
                texture: u32_at(p, 0),
                target: u32_at(p, 4),
                level: i32_at(p, 8),
                xoffset: i32_at(p, 12),
                yoffset: i32_at(p, 16),
                zoffset: i32_at(p, 20),
                x: i32_at(p, 24),
                y: i32_at(p, 28),
                width: i32_at(p, 32),
                height: i32_at(p, 36),
                format: u32_at(p, 40),
                type_: u32_at(p, 44),
                source_format: u32_at(p, 48),
                source_type: u32_at(p, 52),
                flip_y,
            }),
            Op::TexStorage => Command::TexStorage(TexStorage {
                texture: u32_at(p, 0),
                target: u32_at(p, 4),
                levels: i32_at(p, 8),
                internalformat: u32_at(p, 12),
                width: i32_at(p, 16),
                height: i32_at(p, 20),
                depth: i32_at(p, 24),
            }),
            Op::SamplerCreate => Command::SamplerCreate { sampler: u32_at(p, 0) },
            Op::SamplerDestroy => Command::SamplerDestroy { sampler: u32_at(p, 0) },
            Op::SamplerParam => {
                Command::SamplerParam { sampler: u32_at(p, 0), pname: u32_at(p, 4), value: u32_at(p, 8) }
            }
            Op::SamplerBind => Command::SamplerBind { unit: u32_at(p, 0), sampler: u32_at(p, 4) },
            Op::TexSubImageFromBuffer => Command::TexSubImageFromBuffer(TexSubImageFromBuffer {
                texture: u32_at(p, 0),
                target: u32_at(p, 4),
                level: i32_at(p, 8),
                x: i32_at(p, 12),
                y: i32_at(p, 16),
                z: i32_at(p, 20),
                width: i32_at(p, 24),
                height: i32_at(p, 28),
                depth: i32_at(p, 32),
                format: u32_at(p, 36),
                type_: u32_at(p, 40),
                buffer: u32_at(p, 44),
                offset: u32_at(p, 48),
                row_length: i32_at(p, 52),
                image_height: i32_at(p, 56),
                alignment: u32_at(p, 60),
            }),
            Op::ReadPixelsToBuffer => Command::ReadPixelsToBuffer(ReadPixelsToBuffer {
                x: i32_at(p, 0),
                y: i32_at(p, 4),
                w: i32_at(p, 8),
                h: i32_at(p, 12),
                type_: u32_at(p, 16),
                buffer: u32_at(p, 20),
                offset: u32_at(p, 24),
                stride: u32_at(p, 28),
                flip: flag_at(p, 32).ok_or(StreamError::BadField { op })?,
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
    fn es3_limits_add_the_reserved_uniform_vectors() {
        // An ES 3.0 context reports ES 3.0's minimums, and the emitted
        // shaders' driver uniforms need four vectors beyond each: two
        // reserved in both APIs and two for the swizzle uniform, which
        // only ES 3.0 has; the ES 2.0 requirement stays WebGL 2's own
        // minimums. Transform feedback's
        // limits are ES 3.0's minimums as reported, which WebGL 2 shares.
        let need: Vec<_> = REQUIRED_LIMITS_ES3.iter().map(|l| (l.pname, l.bound, l.value)).collect();
        assert_eq!(
            need,
            [
                (limits::GL_MAX_VERTEX_UNIFORM_VECTORS, Bound::AtLeast, 260),
                (limits::GL_MAX_FRAGMENT_UNIFORM_VECTORS, Bound::AtLeast, 228),
                (limits::GL_MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS, Bound::AtLeast, 64),
                (limits::GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS, Bound::AtLeast, 4),
                (limits::GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS, Bound::AtLeast, 4),
                (limits::GL_MAX_UNIFORM_BUFFER_BINDINGS, Bound::AtLeast, 24),
                (limits::GL_UNIFORM_BUFFER_OFFSET_ALIGNMENT, Bound::AtMost, 256),
                (limits::GL_MAX_DRAW_BUFFERS, Bound::AtLeast, 4),
                (limits::GL_MAX_COLOR_ATTACHMENTS, Bound::AtLeast, 4),
                (limits::GL_MAX_SAMPLES, Bound::AtLeast, 4),
                (limits::GL_MAX_VERTEX_UNIFORM_BLOCKS, Bound::AtLeast, 12),
                (limits::GL_MAX_FRAGMENT_UNIFORM_BLOCKS, Bound::AtLeast, 12),
                (limits::GL_MAX_COMBINED_UNIFORM_BLOCKS, Bound::AtLeast, 24),
                (limits::GL_MAX_UNIFORM_BLOCK_SIZE, Bound::AtLeast, 16384),
                // The bias the emitted shaders clamp to, which the
                // renderer must not clamp below.
                (limits::GL_MAX_TEXTURE_LOD_BIAS, Bound::AtLeast, 14),
                // Table 6.32's formula, and the four vectors as above.
                (limits::GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS, Bound::AtLeast, 50176 + 16),
                (limits::GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS, Bound::AtLeast, 50048 + 16),
            ]
        );
        for es3 in &REQUIRED_LIMITS_ES3[..2] {
            let es2 = REQUIRED_LIMITS.iter().find(|l| (l.pname, l.index) == (es3.pname, es3.index)).unwrap();
            assert_eq!(es3.value - es2.value, 2 + limits::SWIZZLE_UNIFORM_VECTORS);
        }
        for es3 in &REQUIRED_LIMITS_ES3[2..] {
            assert!(!REQUIRED_LIMITS.iter().any(|l| l.pname == es3.pname));
        }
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
        assert_eq!(buf::USAGES[..buf::ES2_USAGES], [buf::STREAM_DRAW, buf::STATIC_DRAW, buf::DYNAMIC_DRAW]);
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
        // (§4.4.2), then OpenGL ES 3.0's further color attachments.
        assert_eq!(fb::RENDERBUFFER_FORMATS, [0x8056, 0x8057, 0x8D62, 0x81A5, 0x8D48, 0x8051, 0x8058, 0x881A, 0x8229, 0x822B, 0x822D, 0x822F]);
        assert_eq!(fb::ATTACHMENTS, [0x8CE0, 0x8D00, 0x8D20, 0x8CE1, 0x8CE2, 0x8CE3]);
        assert_eq!(fb::attachment_index(fb::STENCIL_ATTACHMENT), Some(2));
        assert_eq!(fb::attachment_index(0x8CE1), Some(3));
        assert_eq!(fb::attachment_index(0x8CE4), None);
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
        // An OpenGL ES 3.0 copy pair is one copy only when both sides name
        // it: it says nothing of sizes, which the driver has matched.
        for pair in ES3_COPY_PAIRS {
            assert!(!copy_converts(pair, pair));
            assert!(copy_converts(surface, pair));
            assert!(copy_converts(pair, surface));
        }
        assert!(copy_converts((RGBA_INTEGER, INT), (RGBA_INTEGER, UNSIGNED_INT)));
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
        assert_eq!(vtx::ES3_TYPES, [0x1404, 0x1405, 0x140B, 0x8D9F, 0x8368]);
        assert_eq!(vtx::ES3_TYPES.map(|t| vtx::type_size(t).unwrap()), [4, 4, 2, 4, 4]);
        assert_eq!(vtx::TYPES.map(vtx::type_since), [Some(23); 5]);
        assert_eq!(vtx::ES3_TYPES.map(vtx::type_since), [Some(24); 5]);
        assert_eq!(vtx::type_since(vtx::FIXED), None);
        assert_eq!(vtx::ES3_TYPES.map(vtx::is_packed), [false, false, false, true, true]);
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
        let create = ProgramCreate {
            program: 3,
            vertex: 0,
            fragment: 1,
            interface: 2,
            attributes: 2,
            uniforms: 1,
            varyings: 0,
            mode: 0,
            blocks: 0,
        };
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
        let len = prog::interface_len(&attributes, &uniforms, &[], &[]).unwrap();
        let mut bytes = vec![0u8; len];
        prog::write_interface(&mut bytes, &attributes, &uniforms, &[], &[]);
        let table = prog::Interface::parse(&bytes, 2, 2, 0, 0).unwrap();
        assert_eq!(table.attributes().collect::<Vec<_>>(), attributes);
        assert_eq!(table.uniforms().collect::<Vec<_>>(), uniforms);
        assert_eq!(table.varyings().count(), 0);
        assert_eq!(table.since(), 23);
        // A table naming an OpenGL ES 3.0 type needs a version 24 stream.
        let es3 = [(0, "_ku", uni::UNSIGNED_INT_VEC2), (1, "_km", uni::FLOAT_MAT4x3)];
        let mut es3_bytes = vec![0u8; prog::interface_len(&[], &es3, &[], &[]).unwrap()];
        prog::write_interface(&mut es3_bytes, &[], &es3, &[], &[]);
        assert_eq!(prog::Interface::parse(&es3_bytes, 0, 2, 0, 0).unwrap().since(), 24);
        // An empty table still has a byte, so its buffer entry is not empty.
        assert_eq!(prog::interface_len(&[], &[], &[], &[]), Some(1));
        assert!(prog::Interface::parse(&[0], 0, 0, 0, 0).is_some());
        // Too short for its pairs; an offset into the pairs or past the
        // end; a name without its NUL, empty, or of a byte no GLSL path
        // has; locations out of order or out of range.
        let refused = |edit: &dyn Fn(&mut Vec<u8>), attributes: u32, uniforms: u32| {
            let mut b = bytes.clone();
            edit(&mut b);
            prog::Interface::parse(&b, attributes, uniforms, 0, 0).is_none()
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
        let len = prog::interface_len(&[(0, &long)], &[], &[], &[]).unwrap();
        let mut b = vec![0u8; len];
        prog::write_interface(&mut b, &[(0, &long)], &[], &[], &[]);
        assert!(prog::Interface::parse(&b, 1, 0, 0, 0).is_some());
        let longer = "_".repeat(prog::MAX_NAME + 1);
        assert_eq!(prog::interface_len(&[(0, &longer)], &[], &[], &[]), None);
        assert_eq!(prog::interface_len(&[], &[], &[&longer], &[]), None);
        assert_eq!(prog::interface_len(&[], &[], &[""], &[]), None);
    }

    #[test]
    fn interfaces_carry_captured_varyings_after_the_uniforms() {
        // The captured varyings follow the uniform entries, one name word
        // each, in capture order; a table with any needs version 24.
        let attributes = [(0, "_kpos")];
        let uniforms = [(0, "_ku", uni::FLOAT_VEC4)];
        let varyings = ["gl_Position", "_kv[1]", "_l0"];
        let len = prog::interface_len(&attributes, &uniforms, &varyings, &[]).unwrap();
        assert_eq!(len, 8 + 12 + 3 * 4 + "_kpos _ku gl_Position _kv[1] _l0 ".len());
        let mut bytes = vec![0u8; len];
        prog::write_interface(&mut bytes, &attributes, &uniforms, &varyings, &[]);
        let table = prog::Interface::parse(&bytes, 1, 1, 3, 0).unwrap();
        assert_eq!(table.attributes().collect::<Vec<_>>(), attributes);
        assert_eq!(table.uniforms().collect::<Vec<_>>(), uniforms);
        assert_eq!(table.varyings().collect::<Vec<_>>(), varyings);
        assert_eq!(table.since(), 24);
        // Read with fewer varyings, the table is still well formed (the
        // record's count bounds what is read); with more, a name word
        // falls in the names, or past the end.
        assert_eq!(prog::Interface::parse(&bytes, 1, 1, 2, 0).unwrap().varyings().count(), 2);
        assert!(prog::Interface::parse(&bytes, 1, 1, 4, 0).is_none());
        // A varying's name word into the entries, or to a byte no name
        // has, is refused.
        let mut b = bytes.clone();
        b[20..24].copy_from_slice(&4u32.to_le_bytes());
        assert!(prog::Interface::parse(&b, 1, 1, 3, 0).is_none());
        let mut b = bytes.clone();
        let at = u32::from_le_bytes([b[24], b[25], b[26], b[27]]) as usize;
        b[at] = b'-';
        assert!(prog::Interface::parse(&b, 1, 1, 3, 0).is_none());
        // At most MAX_FEEDBACK_VARYINGS.
        let names: Vec<String> = (0..=prog::MAX_FEEDBACK_VARYINGS).map(|i| format!("_kv{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut b = vec![0u8; prog::interface_len(&[], &[], &names, &[]).unwrap()];
        prog::write_interface(&mut b, &[], &[], &names, &[]);
        assert!(prog::Interface::parse(&b, 0, 0, prog::MAX_FEEDBACK_VARYINGS, 0).is_some());
        assert!(prog::Interface::parse(&b, 0, 0, prog::MAX_FEEDBACK_VARYINGS + 1, 0).is_none());
        // The modes' counts (ES 3.0.6 §2.15.2).
        assert_eq!(prog::MAX_FEEDBACK_VARYINGS, 64);
        assert!(prog::feedback_ok(1, prog::INTERLEAVED_ATTRIBS) && prog::feedback_ok(64, prog::INTERLEAVED_ATTRIBS));
        assert!(!prog::feedback_ok(65, prog::INTERLEAVED_ATTRIBS) && !prog::feedback_ok(0, prog::INTERLEAVED_ATTRIBS));
        assert!(prog::feedback_ok(4, prog::SEPARATE_ATTRIBS) && !prog::feedback_ok(5, prog::SEPARATE_ATTRIBS));
        assert!(!prog::feedback_ok(1, 0) && !prog::feedback_ok(1, 0x8C8E));
    }

    #[test]
    fn program_create_feedback_round_trips_in_version_24_only() {
        // A program that captures varyings is a ProgramCreateEs3 record:
        // ProgramCreate's words, then the count, the mode and the blocks.
        let create = ProgramCreate {
            program: 3,
            vertex: 0,
            fragment: 1,
            interface: 2,
            attributes: 1,
            uniforms: 4,
            varyings: 2,
            mode: prog::SEPARATE_ATTRIBS,
            blocks: 0,
        };
        let op = Op::ProgramCreateEs3;
        assert_eq!((op as u16, op.since(), op.payload_size()), (58, 24, 36));
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::ProgramCreate(create)).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 36);
        assert_eq!(u16::from_le_bytes([buf[STREAM_HEADER_SIZE], buf[STREAM_HEADER_SIZE + 1]]), 58);
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::ProgramCreate(create))]);
        // A version 23 stream predates it.
        let mut v23 = buf[..n].to_vec();
        v23[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&v23).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: 58 })]);
        // A count of 0 with a mode, a mode that is no buffer mode, or no
        // mode with a count, is malformed.
        let payload = STREAM_HEADER_SIZE + RECORD_HEADER_SIZE;
        for (at, value) in [(24, 0), (28, 0), (28, 0x8C8E)] {
            let mut bad = buf[..n].to_vec();
            bad[payload + at..payload + at + 4].copy_from_slice(&(value as u32).to_le_bytes());
            let got: Vec<_> = decode(&bad).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::BadField { op: 58 })], "{at}");
        }
        // One that captures nothing and reads blocks is one too; one that
        // does neither is malformed.
        let blocks = ProgramCreate { varyings: 0, mode: 0, blocks: 3, ..create };
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::ProgramCreate(blocks)).unwrap();
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::ProgramCreate(blocks))]);
        buf[payload + 32..payload + 36].copy_from_slice(&0u32.to_le_bytes());
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::BadField { op: 58 })]);
        // One that does neither is a ProgramCreate, valid in version 23.
        let plain = ProgramCreate { varyings: 0, mode: 0, blocks: 0, ..create };
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::ProgramCreate(plain)).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + PROGRAM_CREATE_PAYLOAD_SIZE as usize);
        buf[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::ProgramCreate(plain))]);
    }

    #[test]
    fn interface_tables_name_uniform_blocks_after_varyings() {
        // Version 24's blocks follow the varyings, one name word each, by
        // block index; a table with any needs version 24.
        let uniforms = [(0, "_ku", uni::FLOAT)];
        let (varyings, blocks) = (["gl_Position"], ["_kB", "_kA[1]"]);
        let len = prog::interface_len(&[], &uniforms, &varyings, &blocks).unwrap();
        assert_eq!(len, 12 + 3 * 4 + "_ku gl_Position _kB _kA[1] ".len());
        let mut bytes = vec![0u8; len];
        prog::write_interface(&mut bytes, &[], &uniforms, &varyings, &blocks);
        let table = prog::Interface::parse(&bytes, 0, 1, 1, 2).unwrap();
        assert_eq!(table.varyings().collect::<Vec<_>>(), varyings);
        assert_eq!(table.blocks().collect::<Vec<_>>(), blocks);
        assert_eq!(table.since(), 24);
        let only_blocks = ["_kB"];
        let mut b = vec![0u8; prog::interface_len(&[], &[], &[], &only_blocks).unwrap()];
        prog::write_interface(&mut b, &[], &[], &[], &only_blocks);
        let table = prog::Interface::parse(&b, 0, 0, 0, 1).unwrap();
        assert_eq!((table.blocks().collect::<Vec<_>>(), table.since()), (vec!["_kB"], 24));
        // More blocks than the table holds, or than MAX_BLOCKS, is refused.
        assert!(prog::Interface::parse(&b, 0, 0, 0, 2).is_none());
        let names: Vec<String> = (0..=prog::MAX_BLOCKS).map(|i| format!("_kB{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut b = vec![0u8; prog::interface_len(&[], &[], &[], &names).unwrap()];
        prog::write_interface(&mut b, &[], &[], &[], &names);
        assert!(prog::Interface::parse(&b, 0, 0, 0, prog::MAX_BLOCKS).is_some());
        assert!(prog::Interface::parse(&b, 0, 0, 0, prog::MAX_BLOCKS + 1).is_none());
        assert_eq!(prog::MAX_BLOCKS as i32, limits::MAX_COMBINED_UNIFORM_BLOCKS);
    }

    #[test]
    fn uniform_buffer_bind_round_trips_in_version_24_only() {
        let bind = Command::UniformBufferBind { index: 3, buffer: 7, offset: 256, size: 64 };
        let op = Op::UniformBufferBind;
        assert_eq!((op as u16, op.since(), op.payload_size()), (86, 24, 16));
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&bind).unwrap();
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(bind)]);
        buf[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: 86 })]);
    }

    #[test]
    fn es3_uniform_block_limits_follow_table_6_32() {
        use limits::*;
        assert_eq!(MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS, 12 * 16384 / 4 + 1024);
        assert_eq!(MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS, 12 * 16384 / 4 + 896);
        for (pname, value) in [
            (GL_MAX_VERTEX_UNIFORM_BLOCKS, 12),
            (GL_MAX_FRAGMENT_UNIFORM_BLOCKS, 12),
            (GL_MAX_COMBINED_UNIFORM_BLOCKS, 24),
            (GL_MAX_UNIFORM_BLOCK_SIZE, 16384),
            (GL_MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS, 50176 + 16),
            (GL_MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS, 50048 + 16),
        ] {
            assert!(REQUIRED_LIMITS_ES3.iter().any(|l| l.pname == pname && l.value == value), "{pname:#x}");
        }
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
        assert_eq!(uni::TYPES.len(), 40);
        assert_eq!(uni::components(0x1406 + 1), None);
        // OpenGL ES 3.0's types, from version 24: a matrix is its columns.
        for (ty, n) in [
            (uni::UNSIGNED_INT, 1), (uni::UNSIGNED_INT_VEC4, 4),
            (uni::FLOAT_MAT2x3, 6), (uni::FLOAT_MAT3x2, 6), (uni::FLOAT_MAT2x4, 8),
            (uni::FLOAT_MAT4x2, 8), (uni::FLOAT_MAT3x4, 12), (uni::FLOAT_MAT4x3, 12),
        ] {
            assert_eq!((uni::components(ty), uni::since(ty)), (Some(n), Some(24)), "{ty:#x}");
        }
        assert_eq!(uni::since(uni::SAMPLER_CUBE), Some(23));
        // Its sampler types, one texture unit each, from version 24, with
        // the target and kind each reads (ES 3.0.6 Table 2.10).
        use tex::{TEXTURE_2D, TEXTURE_2D_ARRAY, TEXTURE_3D, TEXTURE_CUBE_MAP};
        use uni::SampleKind::{Float, Int, Shadow, Uint};
        for (ty, target, kind) in [
            (uni::SAMPLER_3D, TEXTURE_3D, Float),
            (uni::SAMPLER_2D_SHADOW, TEXTURE_2D, Shadow),
            (uni::SAMPLER_2D_ARRAY, TEXTURE_2D_ARRAY, Float),
            (uni::SAMPLER_2D_ARRAY_SHADOW, TEXTURE_2D_ARRAY, Shadow),
            (uni::SAMPLER_CUBE_SHADOW, TEXTURE_CUBE_MAP, Shadow),
            (uni::INT_SAMPLER_2D, TEXTURE_2D, Int),
            (uni::INT_SAMPLER_3D, TEXTURE_3D, Int),
            (uni::INT_SAMPLER_CUBE, TEXTURE_CUBE_MAP, Int),
            (uni::INT_SAMPLER_2D_ARRAY, TEXTURE_2D_ARRAY, Int),
            (uni::UNSIGNED_INT_SAMPLER_2D, TEXTURE_2D, Uint),
            (uni::UNSIGNED_INT_SAMPLER_3D, TEXTURE_3D, Uint),
            (uni::UNSIGNED_INT_SAMPLER_CUBE, TEXTURE_CUBE_MAP, Uint),
            (uni::UNSIGNED_INT_SAMPLER_2D_ARRAY, TEXTURE_2D_ARRAY, Uint),
        ] {
            assert_eq!((uni::components(ty), uni::since(ty)), (Some(1), Some(24)), "{ty:#x}");
            assert_eq!(uni::sampler(ty), Some((target, kind)), "{ty:#x}");
        }
        assert_eq!(uni::sampler(uni::SAMPLER_2D), Some((TEXTURE_2D, Float)));
        assert_eq!(uni::sampler(uni::SAMPLER_CUBE), Some((TEXTURE_CUBE_MAP, Float)));
        assert_eq!(uni::sampler(uni::INT), None);
        assert_eq!(uni::TYPES.iter().filter(|&&(ty, _)| uni::sampler(ty).is_some()).count(), 15);
        assert_eq!(uni::since(0x1407), None);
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
            Command::SurfaceBo { surface: 3, anchor: 0, depth_bits: 24, stencil_bits: 8, samples: 0 },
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
        assert_eq!((KGPU_STREAM_MIN_VERSION, KGPU_STREAM_VERSION), (23, 25));
    }

    #[test]
    fn decodes_every_accepted_version() {
        // Programs linked before version 24 keep writing version 23.
        let mut buf = [0u8; 256];
        let n = sample(&mut buf);
        assert_eq!(decode(&buf[..n]).unwrap().version, KGPU_STREAM_VERSION);
        for version in KGPU_STREAM_MIN_VERSION..=KGPU_STREAM_VERSION {
            let mut v = buf[..n].to_vec();
            v[4..6].copy_from_slice(&version.to_le_bytes());
            let d = decode(&v).unwrap();
            assert_eq!(d.version, version);
            let fresh: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(d.records.collect::<Vec<_>>(), fresh);
        }
        for version in [0, KGPU_STREAM_MIN_VERSION - 1, KGPU_STREAM_VERSION + 1, u16::MAX] {
            let mut v = buf[..n].to_vec();
            v[4..6].copy_from_slice(&version.to_le_bytes());
            assert_eq!(decode(&v).err(), Some(StreamError::BadVersion), "{version}");
        }
    }

    #[test]
    fn records_carry_their_first_version() {
        // Every record before OpenGL ES 3.0 is from version 23; a version 24
        // record in a version 23 stream is malformed and ends the decode.
        for op in 1..=51 {
            assert_eq!(Op::from_u16(op).unwrap().since(), 23, "{op}");
        }
        assert_eq!(Op::RequireEs3Limits.since(), 24);
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::RequireEs3Limits).unwrap();
        e.clear(CLEAR_COLOR_BIT).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + 2 * RECORD_HEADER_SIZE + CLEAR_PAYLOAD_SIZE as usize);
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::RequireEs3Limits), Ok(Command::Clear { mask: CLEAR_COLOR_BIT })]);
        let mut v23 = buf[..n].to_vec();
        v23[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&v23).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: Op::RequireEs3Limits as u16 })]);
    }

    #[test]
    fn instancing_records_round_trip_in_version_24_only() {
        // OpenGL ES 3.0's integer arrays and current values, divisors and
        // instanced draws: each round-trips at its payload size, and each
        // in a version 23 stream ends the decode.
        let pointer = AttribIPointer { index: 15, buffer: 9, size: 3, type_: vtx::UNSIGNED_INT, stride: 12, offset: 8 };
        let commands = [
            (Command::AttribIPointer(pointer), Op::AttribIPointer, 24),
            (
                Command::AttribCurrentI { index: 2, unsigned: false, value: [u32::MAX, 0, 7, 1 << 31] },
                Op::AttribCurrentI,
                24,
            ),
            (Command::AttribCurrentI { index: 3, unsigned: true, value: [1, 2, 3, 4] }, Op::AttribCurrentI, 24),
            (Command::AttribDivisor { index: 4, divisor: u32::MAX }, Op::AttribDivisor, 8),
            (
                Command::DrawInstanced { mode: draw::TRIANGLES, first: 3, count: 6, instances: 100 },
                Op::DrawInstanced,
                16,
            ),
            (
                Command::DrawIndexedInstanced {
                    mode: 5,
                    count: 9,
                    type_: draw::UNSIGNED_SHORT,
                    buffer: 4,
                    offset: 2,
                    instances: 7,
                },
                Op::DrawIndexedInstanced,
                24,
            ),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }

        // `unsigned` is a boolean word, 0 or 1.
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::AttribCurrentI { index: 0, unsigned: true, value: [0; 4] }).unwrap();
        let n = e.finish().unwrap();
        buf[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 4] = 2;
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::BadField { op: Op::AttribCurrentI as u16 })]);
    }

    #[test]
    fn query_records_round_trip_in_version_24_only() {
        // An occlusion query's begin and end each round-trip at their
        // payload size, and each in a version 23 stream ends the decode.
        let commands = [
            (Command::QueryBegin { target: query::ANY_SAMPLES_PASSED }, Op::QueryBegin, 4),
            (Command::QueryEnd { target: query::ANY_SAMPLES_PASSED_CONSERVATIVE, dst: 5 }, Op::QueryEnd, 8),
            (Command::QueryEnd { target: query::ANY_SAMPLES_PASSED, dst: query::NO_RESULT }, Op::QueryEnd, 8),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::QueryBegin as u16, Op::QueryEnd as u16), (92, 93));
        assert_eq!(query::TARGETS.map(query::index), [Some(0), Some(1)]);
        // The transform feedback query is the guest driver's alone.
        assert_eq!(query::index(0x8C88), None);
    }

    #[test]
    fn multisampled_window_records_round_trip_in_version_24_only() {
        // A window with a sample count encodes as `SurfaceBoMultisample`,
        // its resolve as `SurfaceResolve`; each round-trips at its payload
        // size, and each in a version 23 stream ends the decode.
        let commands = [
            (
                Command::SurfaceBo { surface: 3, anchor: 1, depth_bits: 24, stencil_bits: 8, samples: 4 },
                Op::SurfaceBoMultisample,
                12,
            ),
            (Command::SurfaceResolve { surface: 3 }, Op::SurfaceResolve, 4),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            assert_eq!(u16::from_le_bytes([buf[STREAM_HEADER_SIZE], buf[STREAM_HEADER_SIZE + 1]]), op as u16);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::SurfaceBoMultisample as u16, Op::SurfaceResolve as u16), (94, 95));
        // A single-sampled window keeps `SurfaceBo`'s encoding.
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::SurfaceBo { surface: 3, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 0 }).unwrap();
        e.finish().unwrap();
        assert_eq!(u16::from_le_bytes([buf[STREAM_HEADER_SIZE], buf[STREAM_HEADER_SIZE + 1]]), Op::SurfaceBo as u16);
        // A count of 0, or a nonzero last byte, is malformed.
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::SurfaceBo { surface: 3, anchor: 1, depth_bits: 0, stencil_bits: 0, samples: 4 }).unwrap();
        let n = e.finish().unwrap();
        for (byte, value) in [(10, 0), (11, 1)] {
            let mut bad = buf[..n].to_vec();
            bad[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + byte] = value;
            let got: Vec<_> = decode(&bad).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::BadField { op: Op::SurfaceBoMultisample as u16 })], "byte {byte}");
        }
    }

    #[test]
    fn feedback_records_round_trip_in_version_24_only() {
        // A capturing draw and an array detach: each round-trips at its
        // payload size, and each in a version 23 stream ends the decode.
        let mut ranges = [FeedbackRange::default(); draw::FEEDBACK_POINTS];
        ranges[0] = FeedbackRange { buffer: 3, offset: 16, size: 48 };
        ranges[1] = FeedbackRange { buffer: 9, offset: 0, size: u32::MAX };
        let feedback =
            FeedbackDraw { mode: draw::TRIANGLES, first: 2, count: 6, instances: 5, discard: true, ranges };
        assert_eq!(feedback.points(), 2);
        let commands = [
            (Command::FeedbackDraw(feedback), Op::FeedbackDraw, 68),
            (Command::FeedbackDraw(FeedbackDraw { discard: false, ..feedback }), Op::FeedbackDraw, 68),
            (Command::AttribDetach { index: 15 }, Op::AttribDetach, 4),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 128];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::AttribDetach as u16, Op::FeedbackDraw as u16), (90, 91));
        assert!([0, 1, 4].into_iter().all(draw::feedback_mode_ok));
        assert!(![2, 3, 5, 6, 7].into_iter().any(draw::feedback_mode_ok));

        // `discard` is a boolean word, 0 or 1.
        let mut buf = [0u8; 128];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::FeedbackDraw(feedback)).unwrap();
        let n = e.finish().unwrap();
        buf[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 16] = 2;
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::BadField { op: Op::FeedbackDraw as u16 })]);
    }

    #[test]
    fn buffer_copy_and_pack_reads_round_trip_in_version_24_only() {
        // OpenGL ES 3.0's buffer copies and reads into a pixel pack buffer:
        // each round-trips at its payload size, and each in a version 23
        // stream ends the decode.
        let read = ReadPixelsToBuffer {
            x: -3,
            y: 7,
            w: 640,
            h: 480,
            type_: tex::FLOAT,
            buffer: 12,
            offset: 1 << 20,
            stride: 640 * 16,
            flip: true,
        };
        let commands = [
            (
                Command::BufferCopy { read: 1, write: 2, read_offset: 3, write_offset: 4, size: u32::MAX },
                Op::BufferCopy,
                20,
            ),
            (Command::ReadPixelsToBuffer(read), Op::ReadPixelsToBuffer, 36),
            (Command::ReadPixelsToBuffer(ReadPixelsToBuffer { flip: false, ..read }), Op::ReadPixelsToBuffer, 36),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::BufferCopy as u16, Op::ReadPixelsToBuffer as u16), (60, 61));

        // `flip` is a boolean word, 0 or 1.
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::ReadPixelsToBuffer(read)).unwrap();
        let n = e.finish().unwrap();
        buf[STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 32] = 2;
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::BadField { op: Op::ReadPixelsToBuffer as u16 })]);
    }

    #[test]
    fn es3_images_round_trip_in_version_24_only() {
        // OpenGL ES 3.0's image specifications: each round-trips at its
        // payload size, and each in a version 23 stream ends the decode.
        let image = TexImage {
            texture: 3,
            target: tex::CUBE_MAP_NEGATIVE_Z,
            level: 2,
            internalformat: tex::RGBA32F,
            width: 4,
            height: 4,
            depth: 1,
            format: tex::RGBA,
            type_: tex::FLOAT,
            buffer: 1,
            buffer_offset: 64,
        };
        let sub = TexSubImage {
            texture: 3,
            target: tex::TEXTURE_2D,
            level: 1,
            x: -1,
            y: 2,
            z: 0,
            width: 5,
            height: 6,
            depth: 1,
            format: tex::RGBA_INTEGER,
            type_: tex::UNSIGNED_INT,
            buffer: 2,
            buffer_offset: 8,
        };
        let commands =
            [(Command::TexImage(image), Op::TexImage, 44), (Command::TexSubImage(sub), Op::TexSubImage, 52)];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 96];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::TexImage as u16, Op::TexSubImage as u16), (70, 71));
    }

    #[test]
    fn texture_bind_black_round_trips_in_version_24_only() {
        // An integer or shadow sampler's black texture: three words.
        let command = Command::TextureBindBlack { unit: 31, target: tex::TEXTURE_CUBE_MAP, kind: 3 };
        let op = Op::TextureBindBlack;
        assert_eq!((op as u16, op.since(), op.payload_size()), (72, 24, 12));
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&command).unwrap();
        let n = e.finish().unwrap();
        assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + 12);
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(command)]);
        let mut v23 = buf[..n].to_vec();
        v23[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&v23).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        // Its kinds are every one but Float, which TextureBind's texture 0
        // already names.
        use uni::SampleKind;
        assert_eq!(SampleKind::of_black(0), None);
        for kind in [SampleKind::Int, SampleKind::Uint, SampleKind::Shadow] {
            assert_eq!(SampleKind::of_black(kind as u32), Some(kind));
        }
        assert_eq!(SampleKind::of_black(4), None);
    }

    #[test]
    fn sampler_records_round_trip_in_version_24_only() {
        let commands = [
            (Command::SamplerCreate { sampler: 7 }, Op::SamplerCreate, 76, 4),
            (Command::SamplerDestroy { sampler: 7 }, Op::SamplerDestroy, 77, 4),
            (
                Command::SamplerParam { sampler: 7, pname: tex::TEXTURE_MAX_LOD, value: 2.5f32.to_bits() },
                Op::SamplerParam,
                78,
                12,
            ),
            (Command::SamplerBind { unit: 31, sampler: 7 }, Op::SamplerBind, 79, 8),
        ];
        for (command, op, number, size) in commands {
            assert_eq!((op as u16, op.since(), op.payload_size()), (number, 24, size));
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + size as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        // A sampler has every ES 3.0 parameter but the level range.
        for &(pname, _) in &tex::PARAMS {
            assert!(tex::sampler_param(pname), "{pname:#x}");
        }
        for pname in [
            tex::TEXTURE_WRAP_R,
            tex::TEXTURE_MIN_LOD,
            tex::TEXTURE_MAX_LOD,
            tex::TEXTURE_COMPARE_MODE,
            tex::TEXTURE_COMPARE_FUNC,
        ] {
            assert!(tex::sampler_param(pname), "{pname:#x}");
        }
        assert!(!tex::sampler_param(tex::TEXTURE_BASE_LEVEL));
        assert!(!tex::sampler_param(tex::TEXTURE_MAX_LEVEL));
        assert!(!tex::sampler_param(0x8E42));
    }

    #[test]
    fn framebuffer_records_round_trip_in_version_24_only() {
        let clear = ClearBuffer {
            buffer: fb::CLEAR_COLOR,
            drawbuffer: 3,
            kind: fb::CLEAR_INT,
            value: [1, (-2i32) as u32, 3, 4],
            depth: 0.0,
            stencil: 0,
        };
        let commands = [
            (
                Command::FramebufferAttachLayer(FramebufferAttachLayer {
                    framebuffer: 2,
                    attachment: fb::COLOR_ATTACHMENT3,
                    texture: 5,
                    level: 1,
                    layer: 7,
                }),
                Op::FramebufferAttachLayer,
                80,
                20,
            ),
            (Command::FramebufferBuffers { framebuffer: 2, draw: 0b1010, read: fb::COLOR_ATTACHMENT1 }, Op::FramebufferBuffers, 81, 12),
            (Command::ClearBuffer(clear), Op::ClearBuffer, 82, 36),
        ];
        for (command, op, number, size) in commands {
            assert_eq!((op as u16, op.since(), op.payload_size()), (number, 24, size));
            let mut buf = [0u8; 128];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + size as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        // The attachment table keeps GLES 2.0's three points first.
        assert_eq!(fb::attachment_index(fb::COLOR_ATTACHMENT0), Some(0));
        assert_eq!(fb::attachment_since(fb::STENCIL_ATTACHMENT), Some(23));
        assert_eq!(fb::attachment_since(fb::COLOR_ATTACHMENT2), Some(24));
        assert_eq!(fb::attachment_since(0x8CE4), None);
        assert_eq!((0..4).map(fb::color_point).map(|i| fb::ATTACHMENTS[i]).collect::<Vec<_>>(),
            [fb::COLOR_ATTACHMENT0, fb::COLOR_ATTACHMENT1, fb::COLOR_ATTACHMENT2, fb::COLOR_ATTACHMENT3]);
        assert_eq!(fb::renderbuffer_format_since(fb::RGBA8), Some(23));
        assert_eq!(fb::renderbuffer_format_since(tex::RGBA32UI), Some(24));
        assert_eq!(fb::renderbuffer_format_since(tex::RGB32F), None);
        for f in fb::ES3_RENDERBUFFER_FORMATS {
            assert!(!fb::RENDERBUFFER_FORMATS.contains(&f), "{f:#x}");
        }
    }

    #[test]
    fn clear_buffer_validity() {
        let color = ClearBuffer { buffer: fb::CLEAR_COLOR, drawbuffer: 0, kind: fb::CLEAR_FLOAT, value: [1; 4], depth: 0.0, stencil: 0 };
        assert!(color.valid());
        assert!(!ClearBuffer { drawbuffer: 4, ..color }.valid());
        assert!(!ClearBuffer { drawbuffer: -1, ..color }.valid());
        assert!(!ClearBuffer { kind: 3, ..color }.valid());
        assert!(!ClearBuffer { stencil: 1, ..color }.valid());
        let depth = ClearBuffer { buffer: fb::CLEAR_DEPTH, drawbuffer: 0, kind: 0, value: [0; 4], depth: 0.5, stencil: 0 };
        assert!(depth.valid());
        assert!(!ClearBuffer { depth: 1.5, ..depth }.valid());
        assert!(!ClearBuffer { depth: f32::NAN, ..depth }.valid());
        assert!(!ClearBuffer { drawbuffer: 1, ..depth }.valid());
        assert!(!ClearBuffer { value: [1, 0, 0, 0], ..depth }.valid());
        let stencil = ClearBuffer { buffer: fb::CLEAR_STENCIL, stencil: 7, depth: 0.0, ..depth };
        assert!(stencil.valid());
        assert!(!ClearBuffer { depth: 0.5, ..stencil }.valid());
        let both = ClearBuffer { buffer: fb::CLEAR_DEPTH_STENCIL, depth: 1.0, stencil: -1, ..depth };
        assert!(both.valid());
        assert!(!ClearBuffer { buffer: 0x1803, ..both }.valid());
    }

    #[test]
    fn blit_invalidate_and_multisample_records_round_trip_in_version_24_only() {
        let blit = BlitFramebuffer {
            read: 2,
            draw: 0,
            src: [0, 0, 16, -16],
            dst: [i32::MIN, 3, i32::MAX, 9],
            mask: CLEAR_COLOR_BIT | CLEAR_STENCIL_BIT,
            filter: tex::NEAREST,
            resolve: BlitResolve { width: 16, height: 2, color: fb::RGBA8, depth: 0, stencil: tex::DEPTH24_STENCIL8 },
        };
        let invalidate = InvalidateFramebuffer { framebuffer: 4, attachments: 0b101001, x: -1, y: 2, w: 3, h: 0 };
        let storage =
            RenderbufferStorageMultisample { renderbuffer: 7, samples: 4, internalformat: fb::RGBA8, width: 9, height: 1 };
        let commands = [
            (Command::BlitFramebuffer(blit), Op::BlitFramebuffer, 83, 68),
            (Command::InvalidateFramebuffer(invalidate), Op::InvalidateFramebuffer, 84, 24),
            (Command::RenderbufferStorageMultisample(storage), Op::RenderbufferStorageMultisample, 85, 20),
        ];
        for (command, op, number, size) in commands {
            assert_eq!((op as u16, op.since(), op.payload_size()), (number, 24, size));
            let mut buf = [0u8; 96];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + size as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
    }

    #[test]
    fn a_framebuffer_texels_record_round_trips_in_version_25_only() {
        let texels = FramebufferTexels {
            framebuffer: 4, format: tex::DEPTH_STENCIL, type_: tex::UNSIGNED_INT_24_8, width: 9, height: 1, buffer: 2,
            buffer_offset: 12,
        };
        let op = Op::FramebufferTexels;
        assert_eq!((op as u16, op.since(), op.payload_size()), (96, 25, 28));
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::FramebufferTexels(texels)).unwrap();
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::FramebufferTexels(texels))]);
        let mut v24 = buf[..n].to_vec();
        v24[4..6].copy_from_slice(&24u16.to_le_bytes());
        let got: Vec<_> = decode(&v24).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: 96 })]);
    }

    #[test]
    fn a_framebuffer_texels_record_takes_rgba_bytes_stencil_bytes_and_the_pairs_of_depth() {
        let texels = FramebufferTexels {
            framebuffer: 0, format: tex::RGBA, type_: tex::UNSIGNED_BYTE, width: 1, height: 1, buffer: 0, buffer_offset: 0,
        };
        let bytes = |format, type_| FramebufferTexels { format, type_, ..texels }.texel_bytes();
        assert_eq!(bytes(tex::RGBA, tex::UNSIGNED_BYTE), Some(4));
        assert_eq!(bytes(tex::STENCIL_INDEX, tex::UNSIGNED_BYTE), Some(1));
        assert_eq!(bytes(tex::STENCIL_INDEX, tex::UNSIGNED_INT_24_8), None);
        assert_eq!(bytes(tex::DEPTH_COMPONENT, tex::UNSIGNED_SHORT), Some(2));
        assert_eq!(bytes(tex::DEPTH_COMPONENT, tex::UNSIGNED_INT), Some(4));
        assert_eq!(bytes(tex::DEPTH_COMPONENT, tex::FLOAT), Some(4));
        assert_eq!(bytes(tex::DEPTH_STENCIL, tex::UNSIGNED_INT_24_8), Some(4));
        assert_eq!(bytes(tex::DEPTH_STENCIL, tex::FLOAT_32_UNSIGNED_INT_24_8_REV), Some(8));
        assert_eq!(bytes(tex::RGB, tex::UNSIGNED_BYTE), None);
        assert_eq!(bytes(tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4), None);
        assert_eq!(bytes(tex::DEPTH_COMPONENT, tex::UNSIGNED_BYTE), None);
        assert!(texels.valid());
        assert!(!FramebufferTexels { width: 0, ..texels }.valid());
        assert!(!FramebufferTexels { height: limits::MAX_RENDERBUFFER_SIZE + 1, ..texels }.valid());
        assert!(!FramebufferTexels { format: tex::RGB, ..texels }.valid());
    }

    #[test]
    fn blit_invalidate_and_multisample_validity() {
        // ES 3.0.6 §4.3.3: a nonzero mask of the three buffer bits, and
        // LINEAR only for color.
        let blit = BlitFramebuffer {
            read: 1,
            draw: 2,
            src: [0; 4],
            dst: [0; 4],
            mask: fb::BLIT_MASK,
            filter: tex::NEAREST,
            resolve: BlitResolve::default(),
        };
        assert!(blit.valid());
        assert!(!BlitFramebuffer { mask: 0, ..blit }.valid());
        assert!(!BlitFramebuffer { mask: 0x8000, ..blit }.valid());
        assert!(!BlitFramebuffer { filter: tex::LINEAR, ..blit }.valid());
        assert!(BlitFramebuffer { filter: tex::LINEAR, mask: CLEAR_COLOR_BIT, ..blit }.valid());
        assert!(!BlitFramebuffer { filter: tex::NEAREST_MIPMAP_NEAREST, mask: CLEAR_COLOR_BIT, ..blit }.valid());
        // A copy names a renderbuffer format for each bit of the mask,
        // one depth-stencil image for both depth and stencil, and a size
        // a renderbuffer can have.
        let r = BlitResolve {
            width: 4,
            height: 4,
            color: fb::RGBA8,
            depth: tex::DEPTH24_STENCIL8,
            stencil: tex::DEPTH24_STENCIL8,
        };
        assert!(BlitFramebuffer { resolve: r, ..blit }.valid());
        let only_color = BlitResolve { depth: 0, stencil: 0, ..r };
        assert!(BlitFramebuffer { resolve: only_color, mask: CLEAR_COLOR_BIT, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: only_color, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: r, mask: CLEAR_COLOR_BIT, ..blit }.valid());
        let separate = BlitResolve { depth: tex::DEPTH_COMPONENT24, stencil: fb::STENCIL_INDEX8, ..r };
        assert!(!BlitFramebuffer { resolve: separate, ..blit }.valid());
        let depth_only = BlitResolve { color: 0, depth: tex::DEPTH_COMPONENT24, stencil: 0, ..r };
        assert!(BlitFramebuffer { resolve: depth_only, mask: CLEAR_DEPTH_BIT, ..blit }.valid());
        let stencil = BlitResolve { color: 0, depth: 0, stencil: fb::STENCIL_INDEX8, ..r };
        assert!(BlitFramebuffer { resolve: stencil, mask: CLEAR_STENCIL_BIT, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: BlitResolve { color: fb::DEPTH_COMPONENT16, ..r }, ..blit }.valid());
        // An integer image is copied within one image too.
        assert!(BlitFramebuffer { resolve: BlitResolve { color: tex::RGBA8UI, ..r }, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: BlitResolve { color: tex::RGB9_E5, ..r }, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: BlitResolve { depth: fb::STENCIL_INDEX8, ..r }, ..blit }.valid());
        assert!(!BlitFramebuffer { resolve: BlitResolve { width: 0, ..r }, ..blit }.valid());
        let big = limits::MAX_RENDERBUFFER_SIZE + 1;
        assert!(!BlitFramebuffer { resolve: BlitResolve { height: big, ..r }, ..blit }.valid());
        // A framebuffer object has six points; the surface three.
        let inv = InvalidateFramebuffer { framebuffer: 3, attachments: fb::ATTACHMENT_MASK, x: 0, y: 0, w: 1, h: 1 };
        assert!(inv.valid());
        assert!(!InvalidateFramebuffer { attachments: 0, ..inv }.valid());
        assert!(!InvalidateFramebuffer { attachments: 1 << 6, ..inv }.valid());
        assert!(!InvalidateFramebuffer { w: -1, ..inv }.valid());
        assert!(!InvalidateFramebuffer { h: -1, ..inv }.valid());
        assert!(!InvalidateFramebuffer { framebuffer: 0, ..inv }.valid());
        assert!(InvalidateFramebuffer { framebuffer: 0, attachments: fb::SURFACE_ATTACHMENTS, ..inv }.valid());
        // 1 to MAX_SAMPLES samples of a format that is not integer.
        let ms = RenderbufferStorageMultisample { renderbuffer: 1, samples: 4, internalformat: tex::DEPTH24_STENCIL8, width: 1, height: 1 };
        assert!(ms.valid());
        assert!(RenderbufferStorageMultisample { samples: 1, internalformat: fb::RGBA16F, ..ms }.valid());
        assert!(!RenderbufferStorageMultisample { samples: 0, ..ms }.valid());
        assert!(!RenderbufferStorageMultisample { samples: 5, ..ms }.valid());
        assert!(!RenderbufferStorageMultisample { internalformat: tex::RGBA8UI, ..ms }.valid());
        assert!(!RenderbufferStorageMultisample { internalformat: tex::RGB10_A2UI, ..ms }.valid());
        assert!(!RenderbufferStorageMultisample { internalformat: tex::RGB32F, ..ms }.valid());
        assert!(fb::is_integer(tex::R8I) && !fb::is_integer(tex::SRGB8_ALPHA8) && !fb::is_integer(fb::RGBA4));
    }

    #[test]
    fn es3_read_types_need_version_24() {
        for (type_, bytes) in [(tex::INT, 16), (tex::UNSIGNED_INT, 16), (tex::UNSIGNED_INT_2_10_10_10_REV, 4)] {
            assert_eq!(fb::read_pixel_bytes(type_), Some(bytes));
            let command = Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_, buffer: 0 };
            let mut buf = [0u8; 64];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::BadField { op: Op::ReadPixels as u16 })]);
        }
        assert_eq!(fb::read_format(tex::UNSIGNED_INT), tex::RGBA_INTEGER);
        assert_eq!(fb::read_format(tex::UNSIGNED_INT_2_10_10_10_REV), tex::RGBA);
        assert_eq!(fb::read_type_since(tex::UNSIGNED_SHORT), None);
    }

    #[test]
    fn volume_texture_records_round_trip_in_version_24_only() {
        // A copy into a layer, flipped, and an upload from a buffer object:
        // each round-trips at its payload size, and each in a version 23
        // stream ends the decode.
        let copy = TexCopySub {
            texture: 4,
            target: tex::TEXTURE_2D_ARRAY,
            level: 1,
            xoffset: 1,
            yoffset: 2,
            zoffset: 3,
            x: -4,
            y: 5,
            width: 6,
            height: 7,
            format: tex::RGBA,
            type_: tex::UNSIGNED_BYTE,
            source_format: tex::RGB,
            source_type: tex::UNSIGNED_SHORT_5_6_5,
            flip_y: true,
        };
        let upload = TexSubImageFromBuffer {
            texture: 4,
            target: tex::TEXTURE_3D,
            level: 2,
            x: 1,
            y: 2,
            z: 3,
            width: 4,
            height: 5,
            depth: 6,
            format: tex::RGB,
            type_: tex::UNSIGNED_BYTE,
            buffer: 9,
            offset: 67,
            row_length: 27,
            image_height: 26,
            alignment: 4,
        };
        let commands = [
            (Command::TexCopySub(copy), Op::TexCopySub, 56),
            (Command::TexCopySub(TexCopySub { flip_y: false, ..copy }), Op::TexCopySub, 56),
            (Command::TexSubImageFromBuffer(upload), Op::TexSubImageFromBuffer, 64),
        ];
        for (command, op, payload) in commands {
            assert_eq!((op.since(), op.payload_size()), (24, payload), "{op:?}");
            let mut buf = [0u8; 96];
            let mut e = Encoder::new(&mut buf, 3);
            e.command(&command).unwrap();
            let n = e.finish().unwrap();
            assert_eq!(n, STREAM_HEADER_SIZE + RECORD_HEADER_SIZE + payload as usize);
            let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
            assert_eq!(got, [Ok(command)]);
            let mut v23 = buf[..n].to_vec();
            v23[4..6].copy_from_slice(&23u16.to_le_bytes());
            let got: Vec<_> = decode(&v23).unwrap().records.collect();
            assert_eq!(got, [Err(StreamError::RecordTooNew { op: op as u16 })]);
        }
        assert_eq!((Op::TexCopySub as u16, Op::TexSubImageFromBuffer as u16), (73, 74));
        // Only the copy takes the flip flag.
        let mut buf = [0u8; 96];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::TexSubImageFromBuffer(upload)).unwrap();
        let n = e.finish().unwrap();
        buf[STREAM_HEADER_SIZE + 2..STREAM_HEADER_SIZE + 4].copy_from_slice(&COPY_FLIP_Y.to_le_bytes());
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::BadField { op: Op::TexSubImageFromBuffer as u16 })]);
    }

    #[test]
    fn volume_targets_follow_es3_limits() {
        use limits::{MAX_3D_TEXTURE_SIZE, MAX_ARRAY_TEXTURE_LAYERS, MAX_TEXTURE_SIZE};
        // A 3D texture's levels halve all three sizes from 256; a 2D array's
        // are a 2D texture's, with 256 layers at every level (ES 3.0.6
        // §3.8.3, Table 6.30).
        assert_eq!((MAX_3D_TEXTURE_SIZE, MAX_ARRAY_TEXTURE_LAYERS), (256, 256));
        assert_eq!(tex::MAX_LEVEL_3D, 8);
        assert_eq!(tex::max_size(tex::TEXTURE_3D, 0), Some(256));
        assert_eq!(tex::max_size(tex::TEXTURE_3D, 8), Some(1));
        assert_eq!(tex::max_size(tex::TEXTURE_3D, 9), None);
        assert_eq!(tex::max_depth(tex::TEXTURE_3D, 3), Some(32));
        assert_eq!(tex::max_size(tex::TEXTURE_2D_ARRAY, 0), Some(MAX_TEXTURE_SIZE));
        assert_eq!(tex::max_size(tex::TEXTURE_2D_ARRAY, tex::MAX_LEVEL_2D), Some(1));
        assert_eq!(tex::max_depth(tex::TEXTURE_2D_ARRAY, tex::MAX_LEVEL_2D), Some(256));
        assert_eq!(tex::max_depth(tex::TEXTURE_2D_ARRAY, tex::MAX_LEVEL_2D + 1), None);
        assert_eq!(tex::max_depth(tex::TEXTURE_2D, 0), Some(1));
        assert_eq!(tex::max_depth(tex::CUBE_MAP_POSITIVE_X, 0), Some(1));
        // Their targets are version 24's; an image record names them as
        // they are, and a 2D one as its face.
        for (target, since) in [
            (tex::TEXTURE_2D, Some(23)),
            (tex::TEXTURE_CUBE_MAP, Some(23)),
            (tex::TEXTURE_3D, Some(24)),
            (tex::TEXTURE_2D_ARRAY, Some(24)),
            (tex::CUBE_MAP_POSITIVE_X, None),
        ] {
            assert_eq!(tex::target_since(target), since, "{target:#x}");
        }
        assert_eq!(tex::es3_image_target(tex::TEXTURE_3D), Some(tex::TEXTURE_3D));
        assert_eq!(tex::es3_image_target(tex::TEXTURE_2D_ARRAY), Some(tex::TEXTURE_2D_ARRAY));
        assert_eq!(tex::es3_image_target(tex::CUBE_MAP_NEGATIVE_Z), Some(tex::TEXTURE_CUBE_MAP));
        assert_eq!(tex::es3_image_target(tex::TEXTURE_CUBE_MAP), None);
        assert_eq!(tex::face_target(tex::TEXTURE_3D), None);
        // TEXTURE_WRAP_R is version 24's parameter, with the wrap values.
        assert_eq!(tex::param_since(tex::TEXTURE_WRAP_R), Some(24));
        assert_eq!(tex::param_since(tex::PARAMS[3].0), Some(23));
        assert_eq!(tex::param_since(0x8E42), None);
        assert!(tex::param_valid(tex::TEXTURE_WRAP_R, tex::MIRRORED_REPEAT));
        assert!(!tex::param_valid(tex::TEXTURE_WRAP_R, tex::LINEAR));
    }

    #[test]
    fn es3_texture_params_are_version_24s_with_their_values() {
        for pname in [
            tex::TEXTURE_BASE_LEVEL,
            tex::TEXTURE_MAX_LEVEL,
            tex::TEXTURE_MIN_LOD,
            tex::TEXTURE_MAX_LOD,
            tex::TEXTURE_COMPARE_MODE,
            tex::TEXTURE_COMPARE_FUNC,
        ] {
            assert_eq!(tex::param_since(pname), Some(24), "{pname:#x}");
        }
        // Levels are non-negative GLints.
        assert!(tex::param_valid(tex::TEXTURE_BASE_LEVEL, 0));
        assert!(tex::param_valid(tex::TEXTURE_MAX_LEVEL, i32::MAX as u32));
        assert!(!tex::param_valid(tex::TEXTURE_MAX_LEVEL, -1i32 as u32));
        // Levels of detail are any float's bits, and only they are floats.
        for lod in [-1000.0f32, 0.5, f32::INFINITY, f32::NAN] {
            assert!(tex::param_valid(tex::TEXTURE_MIN_LOD, lod.to_bits()));
        }
        assert!(tex::param_is_float(tex::TEXTURE_MAX_LOD));
        assert!(!tex::param_is_float(tex::TEXTURE_BASE_LEVEL));
        assert!(tex::param_valid(tex::TEXTURE_COMPARE_MODE, tex::COMPARE_REF_TO_TEXTURE));
        assert!(tex::param_valid(tex::TEXTURE_COMPARE_MODE, tex::NONE));
        assert!(!tex::param_valid(tex::TEXTURE_COMPARE_MODE, tex::LINEAR));
        assert!(tex::param_valid(tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS));
        assert!(!tex::param_valid(tex::TEXTURE_COMPARE_FUNC, draw::ALWAYS + 1));
    }

    #[test]
    fn tex_storage_round_trips_in_version_24_only_and_checks_its_shape() {
        let storage = TexStorage {
            texture: 3,
            target: tex::TEXTURE_2D_ARRAY,
            levels: 4,
            internalformat: tex::RGBA8,
            width: 8,
            height: 16,
            depth: 256,
        };
        assert_eq!((Op::TexStorage as u16, Op::TexStorage.since(), Op::TexStorage.payload_size()), (75, 24, 28));
        let mut buf = [0u8; 64];
        let mut e = Encoder::new(&mut buf, 3);
        e.command(&Command::TexStorage(storage)).unwrap();
        let n = e.finish().unwrap();
        let got: Vec<_> = decode(&buf[..n]).unwrap().records.collect();
        assert_eq!(got, [Ok(Command::TexStorage(storage))]);
        let mut v23 = buf[..n].to_vec();
        v23[4..6].copy_from_slice(&23u16.to_le_bytes());
        let got: Vec<_> = decode(&v23).unwrap().records.collect();
        assert_eq!(got, [Err(StreamError::RecordTooNew { op: Op::TexStorage as u16 })]);
        // ES 3.0.6 §3.8.4: at most log2 of the largest size plus one
        // levels, an array's layers not counted and a 3D texture's depth
        // counted.
        assert!(storage.valid());
        assert_eq!(tex::storage_max_levels(tex::TEXTURE_2D_ARRAY, 8, 16, 256), 5);
        assert_eq!(tex::storage_max_levels(tex::TEXTURE_3D, 8, 16, 64), 7);
        assert_eq!(tex::storage_max_levels(tex::TEXTURE_2D, 1, 1, 1), 1);
        assert!(!TexStorage { levels: 6, ..storage }.valid());
        assert!(!TexStorage { levels: 0, ..storage }.valid());
        assert!(!TexStorage { depth: 257, ..storage }.valid());
        assert!(!TexStorage { internalformat: tex::RGBA, ..storage }.valid());
        let cube = TexStorage { target: tex::TEXTURE_CUBE_MAP, depth: 1, ..storage };
        assert!(!cube.valid());
        assert!(TexStorage { width: 16, ..cube }.valid());
        assert!(!TexStorage { depth: 2, width: 16, ..cube }.valid());
        // A 3D texture holds no depth format; a 2D array may.
        let depth = TexStorage { internalformat: tex::DEPTH_COMPONENT16, ..storage };
        assert!(depth.valid());
        assert!(!TexStorage { target: tex::TEXTURE_3D, depth: 4, ..depth }.valid());
        assert!(TexStorage { target: tex::TEXTURE_3D, depth: 4, ..storage }.valid());
        assert!(!TexStorage { target: tex::CUBE_MAP_POSITIVE_X, ..storage }.valid());
    }

    #[test]
    fn unpack_end_follows_es3_unpack_layout() {
        // dEQP's rgb8 cases: 23x19x8 RGB8 with UNPACK_ALIGNMENT 4.
        let t = TexSubImageFromBuffer {
            texture: 1,
            target: tex::TEXTURE_3D,
            level: 0,
            x: 0,
            y: 0,
            z: 0,
            width: 23,
            height: 19,
            depth: 8,
            format: tex::RGB,
            type_: tex::UNSIGNED_BYTE,
            buffer: 1,
            offset: 0,
            row_length: 0,
            image_height: 0,
            alignment: 4,
        };
        // A row is 69 bytes padded to 72; the last row of the last image
        // is only its pixels.
        assert_eq!(tex::unpack_end(&t), Some(7 * 19 * 72 + 18 * 72 + 69));
        // Longer rows and taller images move the rows apart.
        let long = TexSubImageFromBuffer { row_length: 27, image_height: 26, offset: 67, ..t };
        assert_eq!(tex::unpack_end(&long), Some(67 + 7 * 26 * 84 + 18 * 84 + 69));
        // An empty region reads nothing past its offset.
        assert_eq!(tex::unpack_end(&TexSubImageFromBuffer { depth: 0, offset: 5, ..t }), Some(5));
        // RGB floats are 12 bytes, whose rows need no padding.
        let float = TexSubImageFromBuffer { type_: tex::FLOAT, ..t };
        assert_eq!(tex::unpack_end(&float), Some(7 * 19 * 276 + 18 * 276 + 276));
        // Negative sizes, a bad alignment and an unknown pair name no layout.
        assert_eq!(tex::unpack_end(&TexSubImageFromBuffer { row_length: -1, ..t }), None);
        assert_eq!(tex::unpack_end(&TexSubImageFromBuffer { alignment: 3, ..t }), None);
        assert_eq!(tex::unpack_end(&TexSubImageFromBuffer { format: tex::DEPTH_STENCIL, ..t }), None);
        // An offset is a multiple of the type's element.
        assert_eq!(tex::type_unit(tex::UNSIGNED_BYTE), Some(1));
        assert_eq!(tex::type_unit(tex::UNSIGNED_SHORT_5_6_5), Some(2));
        assert_eq!(tex::type_unit(tex::UNSIGNED_INT_5_9_9_9_REV), Some(4));
        assert_eq!(tex::type_unit(tex::FLOAT_32_UNSIGNED_INT_24_8_REV), Some(8));
        assert_eq!(tex::type_unit(tex::RGBA), None);
    }

    #[test]
    fn sized_formats_follow_es3_tables_3_2_3_13_and_3_14() {
        // Every sized internal format once, each Table 3.2 row naming one,
        // and every row's bytes the pair's: components times the type's
        // size, or the packed type's.
        for (i, s) in tex::SIZED.iter().enumerate() {
            assert!(tex::SIZED[..i].iter().all(|t| t.internalformat != s.internalformat), "{s:?}");
            assert_eq!(tex::sized(s.internalformat), Some(s));
            assert!(tex::SIZED_PAIRS.iter().any(|p| p.0 == s.internalformat), "{s:?} has no pair");
        }
        let components = |f: u32| match f {
            tex::RED | tex::RED_INTEGER | tex::DEPTH_COMPONENT => 1,
            tex::RG | tex::RG_INTEGER => 2,
            tex::RGB | tex::RGB_INTEGER => 3,
            _ => 4,
        };
        for (i, &(internalformat, format, type_, bytes)) in tex::SIZED_PAIRS.iter().enumerate() {
            assert!(!tex::SIZED_PAIRS[..i].iter().any(|p| (p.0, p.1, p.2) == (internalformat, format, type_)));
            let s = tex::sized(internalformat).unwrap();
            // A row's format is its internal format's base format, or the
            // integer form of it for integer formats.
            let base = match format {
                tex::RED_INTEGER => tex::RED,
                tex::RG_INTEGER => tex::RG,
                tex::RGB_INTEGER => tex::RGB,
                tex::RGBA_INTEGER => tex::RGBA,
                f => f,
            };
            assert_eq!(base, s.base, "{internalformat:#x}");
            assert_eq!(base != format, matches!(s.kind, tex::Kind::Int | tex::Kind::Uint), "{internalformat:#x}");
            let size = match type_ {
                tex::UNSIGNED_BYTE | tex::BYTE => components(format),
                tex::UNSIGNED_SHORT | tex::SHORT | tex::HALF_FLOAT => 2 * components(format),
                tex::UNSIGNED_INT | tex::INT | tex::FLOAT => 4 * components(format),
                tex::FLOAT_32_UNSIGNED_INT_24_8_REV => 8,
                tex::UNSIGNED_SHORT_5_6_5 | tex::UNSIGNED_SHORT_4_4_4_4 | tex::UNSIGNED_SHORT_5_5_5_1 => 2,
                _ => 4,
            };
            assert_eq!(bytes, size, "{internalformat:#x} {format:#x} {type_:#x}");
            assert!(tex::ES3_FORMATS.contains(&format) && tex::ES3_TYPES.contains(&type_));
            assert_eq!(tex::es3_pixel_bytes(internalformat, format, type_), Some(bytes));
            assert_eq!(tex::es3_pair_bytes(format, type_), Some(bytes));
        }
        // Table 3.3: GLES 2.0's eight unsized pairs, internal format equal
        // to format.
        assert_eq!(&tex::PIXEL_FORMATS[..tex::UNSIZED_PAIRS], &tex::PIXEL_FORMATS[..8]);
        for &(format, type_, bytes) in &tex::PIXEL_FORMATS[..tex::UNSIZED_PAIRS] {
            assert_ne!(type_, tex::HALF_FLOAT_OES);
            assert_eq!(tex::es3_pixel_bytes(format, format, type_), Some(bytes));
        }
        // Neither table pairs an unsized format with a sized type, nor a
        // sized format with another's row.
        assert_eq!(tex::es3_pixel_bytes(tex::RGBA, tex::RGBA, tex::FLOAT), None);
        assert_eq!(tex::es3_pixel_bytes(tex::RGBA8, tex::RGBA, tex::FLOAT), None);
        assert_eq!(tex::es3_pixel_bytes(tex::LUMINANCE, tex::LUMINANCE, tex::HALF_FLOAT_OES), None);
        assert_eq!(tex::es3_pair_bytes(tex::RGB_INTEGER, tex::UNSIGNED_INT_2_10_10_10_REV), None);
        assert_eq!(tex::es3_tight_bytes(3, 2, 1, tex::DEPTH_STENCIL, tex::FLOAT_32_UNSIGNED_INT_24_8_REV), Some(48));
        assert_eq!(tex::es3_tight_bytes(-1, 2, 1, tex::RGBA, tex::UNSIGNED_BYTE), None);

        // Table 3.13's columns, read row by row.
        let renderable: Vec<u32> =
            tex::SIZED.iter().filter(|s| s.color_renderable).map(|s| s.internalformat).collect();
        use tex::*;
        assert_eq!(
            renderable,
            [
                R8, RG8, RGB8, RGB565, RGBA4, RGB5_A1, RGBA8, RGB10_A2, RGB10_A2UI, SRGB8_ALPHA8, R8I, R8UI, R16I,
                R16UI, R32I, R32UI, RG8I, RG8UI, RG16I, RG16UI, RG32I, RG32UI, RGBA8I, RGBA8UI, RGBA16I, RGBA16UI,
                RGBA32I, RGBA32UI
            ]
        );
        let unfilterable: Vec<u32> = tex::SIZED
            .iter()
            .filter(|s| !s.filterable && !matches!(s.kind, Kind::Depth | Kind::DepthStencil))
            .map(|s| s.internalformat)
            .collect();
        let integer: Vec<u32> =
            tex::SIZED.iter().filter(|s| matches!(s.kind, Kind::Int | Kind::Uint)).map(|s| s.internalformat).collect();
        assert_eq!(unfilterable[..5], [RGB10_A2UI, R32F, RG32F, RGB32F, RGBA32F]);
        assert_eq!(unfilterable[5..], integer[1..]);
        let srgb: Vec<u32> = tex::SIZED.iter().filter(|s| s.srgb).map(|s| s.internalformat).collect();
        assert_eq!(srgb, [SRGB8, SRGB8_ALPHA8]);
        let depth: Vec<(u32, u8, u8)> = tex::SIZED
            .iter()
            .filter(|s| s.depth_bits > 0)
            .map(|s| (s.internalformat, s.depth_bits, s.stencil_bits))
            .collect();
        assert_eq!(
            depth,
            [
                (DEPTH_COMPONENT16, 16, 0),
                (DEPTH_COMPONENT24, 24, 0),
                (DEPTH_COMPONENT32F, 32, 0),
                (DEPTH24_STENCIL8, 24, 8),
                (DEPTH32F_STENCIL8, 32, 8)
            ]
        );
        // The executor's earlier sized spellings of GLES 2.0 images are
        // these formats.
        assert_eq!(
            [(RGBA, HALF_FLOAT_OES), (RED, UNSIGNED_BYTE), (RG, UNSIGNED_BYTE), (RED, HALF_FLOAT_OES)]
                .map(|(f, t)| internal_format(f, t)),
            [RGBA16F, R8, RG8, R16F]
        );
        assert_eq!(internal_format(RG, HALF_FLOAT_OES), RG16F);
        // Table 3.12.
        assert_eq!(effective_internal_format(RGBA, UNSIGNED_SHORT_4_4_4_4), Some(RGBA4));
        assert_eq!(effective_internal_format(RGB, UNSIGNED_SHORT_5_6_5), Some(RGB565));
        assert_eq!(effective_internal_format(LUMINANCE, UNSIGNED_BYTE), None);
        assert!(!webgl_takes_data(FLOAT_32_UNSIGNED_INT_24_8_REV) && webgl_takes_data(UNSIGNED_INT_24_8));
    }

    #[test]
    fn es3_usages_are_version_24() {
        // ES 3.0.6 §2.10.2's nine usages, which WebGL 2 shares: GLES 2.0's
        // three from version 23, the READ and COPY ones from version 24.
        assert_eq!(buf::USAGES, [0x88E0, 0x88E4, 0x88E8, 0x88E1, 0x88E2, 0x88E5, 0x88E6, 0x88E9, 0x88EA]);
        for (i, &usage) in buf::USAGES.iter().enumerate() {
            assert_eq!(buf::usage_since(usage), Some(if i < buf::ES2_USAGES { 23 } else { 24 }), "{usage:#x}");
        }
        assert_eq!(buf::usage_since(0x88E3), None);
    }

    #[test]
    fn integer_vertex_types_follow_webgl_2() {
        // vertexAttribIPointer's types (OpenGL ES 3.0.6 §2.9, WebGL 2.0
        // §3.7.8): no FLOAT, FIXED or HALF_FLOAT.
        assert_eq!(vtx::INTEGER_TYPES, [0x1400, 0x1401, 0x1402, 0x1403, 0x1404, 0x1405]);
        assert_eq!(vtx::INTEGER_TYPES.map(|t| vtx::integer_type_size(t).unwrap()), [1, 1, 2, 2, 4, 4]);
        assert_eq!(vtx::integer_type_size(vtx::FLOAT), None);
        assert_eq!(vtx::type_size(vtx::HALF_FLOAT), Some(2));
        assert_eq!(vtx::integer_type_size(vtx::HALF_FLOAT), None);
        assert_eq!(draw::MAX_INSTANCES, i32::MAX as u32);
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
