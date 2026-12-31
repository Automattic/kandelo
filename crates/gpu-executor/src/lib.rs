//! The kgpu executor: the GPU-side half of the kernel's `kgpu` device.
//!
//! Ownership: the kernel owns contexts, sequence numbers, pins and waits
//! (`crates/runtime-core/src/dri/kgpu`); the GPU worker shell owns transport
//! (rings, doorbells, copying bytes). This crate owns everything in between:
//! it decodes each submission record and its command stream, decides whether
//! they are valid for the context that submitted them, drives a `Backend`,
//! and answers each record with exactly one completion record.
//!
//! When a submit is answered (kernel-executor protocol 2, slice 5 ruling
//! G3): a control record, or a submit that faults, is answered at once by
//! `handle_record`. A submit that ran is answered `Retired` only once the
//! GPU has completed it, so the kernel's waits, and `glFinish` with them,
//! mean completion (ES 2.0.25 §5.1). The shell calls `flush` at the end of
//! each pump: the submits run since the last flush form one batch, covered
//! by one backend fence, and `poll` answers one `Retired` per context per
//! signaled batch, with the batch's highest seqno for it, oldest batch
//! first. A batch whose last executed command was a synchronous readback
//! (`ReadPixels`, or a `BufferRead` that read) gets no fence: the read has
//! already returned. That does not prove the GPU has finished every
//! earlier command (WebGL's `getBufferSubData` waits only for writes to its
//! buffer), but nothing an early `Retired` releases can tell: every upload
//! and stream was copied out of guest memory when it was issued, the read's
//! own bytes have arrived, and every other consumer of GPU results is
//! ordered on the one renderer context. So it and every earlier batch
//! retire at the flush, and the difference shows only in timing. A context that faults loses its unanswered
//! retirements to its `ContextLost`, which covers them; a destroyed context
//! keeps them, since the kernel unpins its work only on them. A fence the
//! renderer reports lost, or one it cannot make, faults every live context
//! (and every destroyed one with work pending) with `EIO`.
//!
//! Display records (slice 5 Task 8a, kgpu display machines): the kernel
//! queues each KMS effect (`DisplayOp`) in the same ring as GPU work, so a
//! flip follows the rendering it shows. The executor answers none of them
//! at once; it checks each against the device (its BO, its buffer entry,
//! the display sequence, the CRTC: a record the kernel could not have sent
//! faults the device) and keeps it until the shell's next vblank, which
//! applies every record since the last to the device CRTC state
//! (`Executor::display`) and answers one `Vblank` completion with the
//! highest display sequence applied. The kernel latches flips from it.
//! The presenter that draws the state is Task 8b.
//!
//! Error checks (slice 5 ruling G4): every context shares one platform GL
//! context, so a refusal's error flag must be read before any other
//! owner's work. The executor tracks the current run (the work of one
//! context, or of the device itself, since the last check) and calls
//! `Backend::check` when the next record has another owner, before
//! `flush` returns, around device work (fences), and after each call whose
//! result it branches on (reads, the blit probe, program creation). A
//! failed context run faults that context with the drained errno
//! (`backend::drain_errors`) and one diagnostic naming its seqno and
//! command range; its readbacks are dropped (`run_checked`). Every context
//! run ends with `release_bindings` (review C1), so a refused bind leaves
//! nothing of another context bound. A failed device run sets
//! `device_faulted`, and the shell resets the device (review I1).
//!
//! WHY a separate Rust module: the command stream is guest-written and the
//! kernel validates only its header, so the code that interprets records is
//! the code that must treat them as hostile. Doing that once, in Rust, keeps
//! the rules identical on every host and keeps GL-shaped decisions out of
//! TypeScript (`docs/plans/2026-11-27-rust-gpu-driver-design.md`).
//!
//! Validation rules, all enforced before any command of a stream runs, so a
//! rejected stream has no partial effect:
//!
//! - The record decodes exactly (`wasm_posix_shared::kgpu`), and the stream
//!   bytes the shell copied match the record's stream extents in length.
//! - The stream header decodes, its `reserved` field is zero, its
//!   `record_bytes` covers the whole stream, and its `context` is the
//!   record's context. Every record decodes, and its `flags` are zero but
//!   for `COPY_FLIP_Y` on the two copies (stream version 18), so an
//!   executor never silently misreads a future flag.
//! - Dimensions are non-negative and clear masks name only known bits.
//! - `ReadPixels.buffer` indexes a WRITE buffer of at least the bytes the
//!   read writes (`w*h*4`, or `w*h*16` for floats and integers).
//! - Surface commands keep the context's surface table consistent, checked
//!   in stream order against the table as earlier commands leave it: a
//!   context starts with no surface; `SurfaceCreate` names a free nonzero
//!   name (`EEXIST` if taken, `EINVAL` for 0), with both dimensions in
//!   `1..=MAX_SURFACE_DIM` (`EINVAL`) and room in the table
//!   (`MAX_SURFACES_PER_CONTEXT`, else `ENOSPC`); `SurfaceDestroy` and a
//!   nonzero `SurfaceBind` name a live surface (`ENOENT`); `Clear` and
//!   `ReadPixels` need a bound surface (`EINVAL`). Destroying the bound
//!   surface leaves none bound. The table changes only when the whole
//!   stream has run.
//! - A surface's depth and stencil bits are one of the guest driver's
//!   configs (`kgpu_stream::SURFACE_DEPTH_STENCIL`), else `EINVAL`.
//! - `SetState` gives a non-negative scissor size and a clear depth in
//!   [0, 1] (the driver clamps it, as GLES requires), else `EINVAL`.
//! - Texture commands keep the context's texture table consistent, in
//!   stream order as for surfaces: `TextureCreate` names a free nonzero
//!   name (`EEXIST`, `EINVAL` for 0) of a 2D or cube target (or from
//!   stream version 24 a 3D or 2D array one, `tex::target_since`), with room in
//!   the table (`MAX_TEXTURES_PER_CONTEXT`, else `ENOSPC`); every other
//!   texture command names a live texture (`ENOENT`). A face must belong
//!   to the texture's target; a level and size must fit
//!   `kgpu_stream::tex::max_size` (a cube face is square); formats must be
//!   a `tex::PIXEL_FORMATS` pair with the internal format equal to the
//!   format; offsets and sizes are non-negative; a parameter value must be
//!   legal (`tex::param_valid`); upload data must be a READ buffer holding
//!   at least the image's tight bytes; a copy needs a bound surface and
//!   names an unsized format or (stream version 24,
//!   `tex::SIZED_COPIES_SINCE`) a sized color one (`copy_format_ok`); and
//!   a sub-copy names its destination image's pair and a color buffer's
//!   (RGB or RGBA) as `tex::PIXEL_FORMATS` pairs, or (version 24) one
//!   unflipped `tex::ES3_COPY_PAIRS` pair for both. A `TexImage` (stream
//!   version 24) obeys `TextureImage`'s rules with an internal format,
//!   format and type of ES 3.0.6 Table 3.2 or 3.3 (`tex::es3_pixel_bytes`)
//!   and depth 1; a `TexSubImage` obeys `TextureSubImage`'s with a pair
//!   some image takes (`tex::es3_pair_bytes`), z 0 and depth 1. Of a 3D
//!   or 2D array texture, either names the texture's own target, and its
//!   depth, or its z range, lies within the level's `tex::max_depth`. A
//!   `TexCopySub` names a 3D or 2D array texture's target, a layer of the
//!   level and `TextureCopySub`'s pairs. A `TexSubImageFromBuffer` obeys
//!   `TexSubImage`'s rules, with an unpack layout `tex::unpack_end` takes
//!   and an offset that is a multiple of its type's element
//!   (`tex::type_unit`), and its bytes lie inside the named buffer's
//!   store. A `TextureParam` of `tex::TEXTURE_WRAP_R` or of OpenGL ES
//!   3.0's level, level of detail and comparison parameters needs stream
//!   version 24 (`tex::param_since`); a level of detail reaches the
//!   backend as a float (`tex::param_is_float`). A `TexStorage` names its
//!   texture's own target and obeys `TexStorage::valid`. None of these
//!   carries data of a type WebGL 2 takes none of
//!   (`tex::webgl_takes_data`). Each violation is `EINVAL`. Whether a
//!   region fits an image, a sub-image's pair its image's internal
//!   format, or a texture is immutable, the executor does not track: the
//!   guest driver models images, and a platform refusal faults the
//!   context at its run's check (`EPROTO`).
//! - Sampler commands (stream version 24) keep the context's sampler
//!   table consistent the same way: `SamplerCreate` names a free nonzero
//!   name (`EEXIST`, `EINVAL` for 0) with room
//!   (`MAX_SAMPLERS_PER_CONTEXT`, else `ENOSPC`); `SamplerDestroy` and
//!   `SamplerParam` name a live sampler, and `SamplerBind` one or 0
//!   (`ENOENT`). A `SamplerParam` names a parameter a sampler object has
//!   (`tex::sampler_param`) with a legal value (`tex::param_valid`), and a
//!   level of detail reaches the backend as a float; a `SamplerBind`
//!   names a unit below `draw::UNITS`. Each violation is `EINVAL`. Which
//!   unit samples with which sampler, or with its texture's own
//!   parameters, is the guest driver's decision (ES 3.0.6 §3.8.2); the
//!   executor does not re-derive it.
//! - Buffer commands keep the context's buffer table (name -> store size)
//!   consistent the same way: `BufferCreate` names a free nonzero name
//!   (`EEXIST`, `EINVAL` for 0) with room (`MAX_BUFFERS_PER_CONTEXT`, else
//!   `ENOSPC`); every other buffer command names a live buffer (`ENOENT`).
//!   `BufferData` has a usage of `buf::USAGES` the stream's version has
//!   (`buf::usage_since`), a size of at most
//!   `kgpu_stream::buf::MAX_SIZE` and a target hint of `buf::TARGETS`;
//!   `BufferSubData`'s and `BufferRead`'s regions lie inside the store the
//!   latest `BufferData` gave; a source is a READ buffer holding at least
//!   the size, and a `BufferRead` destination a WRITE buffer holding at
//!   least the size. A `BufferCopy` (stream version 24) names two live
//!   buffers whose regions lie inside their stores and, in one buffer, do
//!   not overlap (ES 3.0.6 §2.10.5, which WebGL 2 enforces). A
//!   `ReadPixelsToBuffer` (stream version 24) needs a bound target as
//!   `ReadPixels` does, reads `tex::UNSIGNED_BYTE` or `tex::FLOAT` with an
//!   offset and a stride that are multiples of the type's size and a
//!   stride of at least a row, and its rows lie inside the store. Each
//!   violation is `EINVAL`. The executor tracks
//!   store sizes because a region outside one is not a platform refusal it
//!   could report truthfully afterwards.
//! - Vertex attribute records name an index below `vtx::MAX_ATTRIBS`; an
//!   `AttribPointer` names a live buffer (`ENOENT`) and a layout WebGL 2
//!   accepts: a size of 1 to 4, a type of `vtx::TYPES` (or `vtx::ES3_TYPES`
//!   from stream version 24, a packed one of size 4), a stride of at most
//!   `vtx::MAX_STRIDE`, and a stride and offset that are multiples of the
//!   type's size. Each other violation is `EINVAL`. The guest driver
//!   lowers every GLES 2.0 array outside these rules before encoding it.
//!   An `AttribIPointer` (stream version 24) obeys the same rules with a
//!   type of `vtx::INTEGER_TYPES`; an `AttribDivisor` takes any divisor.
//! - Renderbuffer and framebuffer commands keep the context's renderbuffer
//!   table and framebuffer table (name -> what each of the three attachment
//!   points holds, and which framebuffer is bound) consistent the same way:
//!   creates name a free nonzero name (`EEXIST`, `EINVAL` for 0) with room
//!   (`MAX_RENDERBUFFERS_PER_CONTEXT`, `MAX_FRAMEBUFFERS_PER_CONTEXT`, else
//!   `ENOSPC`); every other command names live objects (`ENOENT`), a
//!   nonzero `FramebufferBind` included. Storage has a format of
//!   `kgpu_stream::fb::RENDERBUFFER_FORMATS` (or from stream version 24
//!   `fb::ES3_RENDERBUFFER_FORMATS`) and dimensions in
//!   `0..=MAX_RENDERBUFFER_SIZE`; an attachment is one of the three points
//!   (from version 24 also color attachments 1 to 3), with a renderbuffer
//!   (target `fb::RENDERBUFFER`), a texture (a face of its target) or
//!   nothing (name and target 0), at level 0 (from version 24 a level of
//!   the target, and level 0 for an EGLImage sibling, which has no other).
//!   A `FramebufferAttachLayer` names a layer of a 3D or 2D array
//!   texture's level within its largest depth, or texture 0 to detach; a
//!   `FramebufferBuffers` a draw mask of `fb::DRAW_MASK` and a read buffer
//!   of `fb::READ_NONE` or a color attachment; a `ClearBuffer` obeys
//!   `ClearBuffer::valid` and needs a bound target, as `Clear` does. A
//!   `RenderbufferStorageMultisample` names a live renderbuffer and obeys
//!   `RenderbufferStorageMultisample::valid` (1 to `limits::MAX_SAMPLES`
//!   samples, no integer format) and the storage size rule. A
//!   `BlitFramebuffer` obeys `BlitFramebuffer::valid` (with its
//!   `BlitResolve`, if any, a multisample format for each buffer the mask
//!   names and a renderbuffer's size) and an
//!   `InvalidateFramebuffer` `InvalidateFramebuffer::valid`; each names
//!   live framebuffer objects, or 0 for the bound surface, which must
//!   then exist. A blit reads every color BO of its read framebuffer and
//!   writes every one of its draw framebuffer; an invalidation writes its
//!   framebuffer's. A `FramebufferTexels` (stream version 25) obeys
//!   `FramebufferTexels::valid`, names a live framebuffer object or the
//!   bound surface, reads its texels from a READ entry that holds them,
//!   and writes its framebuffer's color BOs as an invalidation does.
//!   Whether a blit's buffers, sample counts and
//!   rectangles fit each other (ES 3.0.6 §4.3.3) the guest driver
//!   decides, as it decides completeness. A
//!   `ReadPixels` or `ReadPixelsToBuffer` of OpenGL ES 3.0's integer or
//!   `RGB10_A2` types (`fb::read_type_since`) needs version 24, and its
//!   sizes follow `fb::read_pixel_bytes`. Each violation is `EINVAL`. The
//!   BO rules count every sibling at any color point of a bound
//!   framebuffer, whatever its draw and read buffers select. Destroying a renderbuffer or texture first detaches it
//!   from every framebuffer that holds it (the planned stream gains those
//!   detaches), since the executor's objects die at once; destroying the
//!   bound framebuffer makes the surface the target again. With a
//!   framebuffer object bound, clears, reads and copies target it and need
//!   no surface. Whether a framebuffer is complete the executor does not
//!   decide: the guest driver models completeness, and a platform refusal
//!   faults the context at its run's check (`EPROTO`).
//!
//! - Program commands keep the context's program table (names, and the
//!   program in use) consistent the same way: `ProgramCreate` names a free
//!   nonzero name (`EEXIST`, `EINVAL` for 0) with room
//!   (`MAX_PROGRAMS_PER_CONTEXT`, else `ENOSPC`), its sources and interface
//!   table are READ entries, and the table holds at most
//!   `prog::MAX_INTERFACE_BYTES`, and a stream's tables together at most
//!   `prog::MAX_STREAM_INTERFACE_BYTES` (each is kept in executor memory
//!   until the stream has run); `ProgramDestroy` names a live program
//!   that is not in use (`ENOENT`, `EBUSY`: the guest driver defers
//!   deleting the program in use, §2.10.3); a nonzero `ProgramUse` names a
//!   live program (`ENOENT`). Before anything runs, each interface table
//!   is copied into executor memory (`Backend::read_guest`) and parsed
//!   (`prog::Interface`), its counts as the record gives them; a table it
//!   refuses is `EINVAL`, as is one naming a uniform type newer than the
//!   stream's version (`prog::Interface::since`). A `ProgramCreateEs3`
//!   table names the program's uniform blocks (at most `prog::MAX_BLOCKS`)
//!   after its captured varyings, and the backend makes block `i` read
//!   uniform buffer binding point `i` once the program links. The sources are the platform's to judge: a
//!   program it refuses to compile or link is a guest driver defect (the
//!   driver emitted the GLSL ES 3.00 and decided the GLES link), so the
//!   context faults with `EPROTO` (`EIO` if the renderer was lost), and
//!   the backend writes the platform's info log where a developer finds
//!   it.
//! - A `UniformData` names a live program (`ENOENT`), a type of
//!   `uni::TYPES`, a count of at least 1 whose locations stay below
//!   `prog::MAX_UNIFORM_LOCATIONS` and are all in the program's interface
//!   table (checked against the tables once they are read, before
//!   anything runs), and values inline exactly when `uni::values` is at
//!   most `uni::MAX_INLINE`, else a READ entry holding them. Each
//!   violation is `EINVAL`. Staged values are read once into executor
//!   memory (at most 256 KiB: 4,096 locations of 16 words) and handed to
//!   the backend with the inline ones' form. A location WebGL found
//!   inactive was resolved to nothing at creation, and the backend ignores
//!   an upload to it: the guest driver still models its value.
//! - Draw-time records (stream version 14): a `DrawState` holds GLES 2.0
//!   enumerants WebGL 2 takes, values in [0, 1] where GL clamps them, a
//!   depth range with near at most far and a positive line width, and
//!   blend factors WebGL can be given: no constant-color factor against a
//!   constant-alpha one in the RGB pair (`draw::constant_blend_conflict`,
//!   stream version 16; the guest driver folds such a source factor into
//!   the fragment shader, slice 4b ruling F12);
//!   a `TextureBind` names a unit below `draw::UNITS`, a target the
//!   stream's version can create (`tex::target_since`)
//!   and texture 0 (the unit samples (0, 0, 0, 1)) or a live texture of
//!   that target (`ENOENT`, `EINVAL`), and a `TextureBindBlack` (stream
//!   version 24) such a unit and target and an integer, unsigned integer
//!   or shadow kind (`uni::SampleKind::of_black`). A `Draw` or `DrawIndexed` has a
//!   mode of `draw::MODES`, at most `draw::MAX_VERTICES` vertices, a bound
//!   target and a program in use; an indexed draw's type is one
//!   `draw::index_size` knows (`draw::INDEX_TYPES`, or `UNSIGNED_INT` for
//!   indices the driver widened), its offset a multiple of the index size and its
//!   indices inside its buffer's store, and the draw makes the buffer's
//!   element twin. A `DrawInstanced` or `DrawIndexedInstanced` (stream
//!   version 24) obeys its uninstanced form's rules and has at most
//!   `draw::MAX_INSTANCES` instances. A `UniformBufferBind` (stream
//!   version 24) names a point below `limits::MAX_UNIFORM_BUFFER_BINDINGS`,
//!   an offset that is a multiple of `limits::UNIFORM_BUFFER_OFFSET_ALIGNMENT`
//!   and a nonempty range inside a live buffer's store (`ENOENT` for an
//!   unknown buffer); the range binds the buffer's other-data twin, made
//!   first if need be, for the next draw record only, after which the
//!   executor binds nothing at every point it bound (and at the end of the
//!   stream): no uniform buffer stays bound where WebGL 2 forbids a buffer
//!   bound for transform feedback to be bound elsewhere, and the guest
//!   driver sends each draw's bindings with it. Each violation is `EINVAL`. Whether
//!   each enabled array covers the vertices (or, for an array with a
//!   divisor, the instances) the draw reads the executor does not decide: the
//!   guest driver checks it from its model, and a draw the platform
//!   refuses is a guest driver defect (`EPROTO`, the backend writing what
//!   failed to the console). A `FeedbackDraw` (stream version 24) obeys
//!   `DrawInstanced`'s rules with a mode of `draw::feedback_mode_ok`, and
//!   the program in use captures into exactly as many points as the record
//!   has ranges: a prefix of `draw::FEEDBACK_POINTS`, the rest all zero,
//!   each of a distinct live buffer (`ENOENT`), non-empty, word aligned
//!   and inside the buffer's store. The guest driver decides the ranges,
//!   starting where its session's writes reached, and refuses a draw that
//!   would overflow one, so the executor keeps no capture state between
//!   records. An `AttribDetach` (stream version 24) names an attribute
//!   below `vtx::MAX_ATTRIBS`.
//! - Query records (stream version 24): a `QueryBegin` or `QueryEnd`
//!   names a target of `query::TARGETS`; a `QueryBegin` names a target
//!   with no active query and a `QueryEnd` one with an active query, in
//!   stream order from the context's active queries; and a `QueryEnd`'s
//!   `dst` is `query::NO_RESULT` or a WRITE entry holding at least
//!   `query::RESULT_BYTES`. Each violation is `EINVAL`. Which query
//!   object is active, and the §2.14 errors around it, the guest driver
//!   decides.
//!
//! Occlusion queries are segmented. Every kgpu context shares one platform
//! context, which has one active query per target, and the executor also
//! draws for itself (keeping a surface's contents, splitting depth and
//! stencil texels), so a platform query cannot stay open from a guest's
//! `QueryBegin` to its `QueryEnd`. Instead, the first draw of the context
//! after its begin opens a platform query (a segment), and the segment
//! stays open only across the commands `keeps_segments` lists, which draw
//! nothing of the executor's own; any other command, another context's
//! run, the end of the batch and the `QueryEnd` close it, and the next
//! draw opens another. A query with no segment had no draw, so no sample
//! passed. The result is the OR of the segments' answers (§4.1.6): a
//! `QueryEnd` with a destination queues it with its batch, and `poll`
//! writes it (`Backend::post_readback`) once the batch's fence has
//! signaled and the platform has answered its segments, before the batch's
//! `Retired`, so a guest that waits for the seqno reads the result. A
//! batch holding one is fenced even if it ends in a read. A query still
//! active across batches folds each answered segment into itself at the
//! poll, so its segments stay bounded. A fault or destroy of the context
//! ends its segments and deletes them with its queued results; nothing is
//! written.
//!
//! Each kgpu buffer has up to two platform buffers (Ruling S15, `Twin`):
//! WebGL 2 fixes a buffer's type at its first bind and never copies data
//! between the two types, while GLES 2.0 lets one buffer hold both
//! vertices and indices (§2.9). A buffer has neither until it is used:
//! its first data op makes the twin its target hint names (the element
//! twin for a store specified while bound as indices, else the other-data
//! twin) unless it already has one, an array (`AttribPointer`) needs the
//! other-data twin and an indexed draw the element twin (`ensure_twin`).
//! A `BufferRead` reads whichever twin the buffer has, the other-data one
//! if both: every twin holds the same store. A twin made for a buffer that
//! already has the other one is seeded from it by the platform
//! (`Backend::seed_buffer`), with no guest wait. Every data op updates
//! each twin the buffer has. The twins live in the executor's per-context
//! store table, which follows execution, so a seed copies the store as the
//! stream has left it at that point.
//!
//! OpenGL ES 3.0's buffer targets need no third type: WebGL 2 makes every
//! one but `ELEMENT_ARRAY_BUFFER` other data, and binds either type to the
//! copy targets, so `BufferData.target` stays a two-valued hint. A
//! `BufferCopy` (stream version 24) copies into each twin the destination
//! has from the source's twin of the same type, which is made (and seeded)
//! first if the source lacks it: WebGL 2 refuses a copy between the types
//! (`copyBufferSubData`), and a twin, once made, stays. A
//! `ReadPixelsToBuffer` reads into the other-data twin, the only type
//! WebGL 2 binds to `PIXEL_PACK_BUFFER`; an element twin is then seeded
//! from it again, so both still hold one store. A `FeedbackDraw` captures
//! into the other-data twins, the only type WebGL 2 binds to
//! `TRANSFORM_FEEDBACK_BUFFER`, made before any range binds, and seeds
//! element twins from them after the draw in the same way.
//!
//! A sub-copy whose source and destination component sizes differ
//! (`tex::copy_converts`) is legal GLES 2.0 that WebGL 2 refuses as one
//! CopyTexSubImage2D (ES 3.0.6 §3.8.5), so the executor makes it in steps
//! WebGL 2 accepts (Ruling S17), with no guest wait:
//!
//! - into an RGB or RGBA image, a blit from the bound color buffer into
//!   the image (`Backend::texture_blit_sub`), which converts between
//!   fixed-point formats (ES 3.0.6 §4.3.3);
//! - into an ALPHA, LUMINANCE or LUMINANCE_ALPHA image, which no WebGL 2
//!   framebuffer can hold, or one the backend cannot attach for a blit:
//!   the source rows are read as RGBA8 into executor memory, converted
//!   (`tex::pack_rgba8`) and uploaded, `COPY_CHUNK_BYTES` of RGBA8 at a
//!   time so a 4096-wide copy holds 16 rows, not the whole image.
//!
//! An upload of `FLOAT_32_UNSIGNED_INT_24_8_REV` texels into a
//! `DEPTH32F_STENCIL8` image is legal OpenGL ES 3.0 that WebGL 2 refuses
//! (it takes the type only without data), so the executor splits the
//! texels into depth and stencil in executor memory, `COPY_CHUNK_BYTES` at
//! a time, and has the backend draw them into the image
//! (`depth_stencil`, `Backend::depth_stencil_sub_image`).
//!
//! A context is accepted only if the renderer meets every limit behind the
//! guest driver's fixed implementation values
//! (`kgpu_stream::REQUIRED_LIMITS`): otherwise the driver would report a
//! limit the renderer cannot honour, so the context answers `ContextLost`
//! with `ENOTSUP`. The renderer is checked once, at the first context it
//! accepts. OpenGL ES 3.0's fixed values need more of the renderer
//! (`kgpu_stream::REQUIRED_LIMITS_ES3`), which WebGL 2 does not promise:
//! a context asks for them with `RequireEs3Limits`, and one the renderer
//! falls short of faults with `ENOTSUP`, while it keeps serving the rest.
//!
//! A violation faults the submitting context: the backend releases it and
//! every surface it holds, it answers `ContextLost` with a negative errno,
//! and every later record for it answers `ContextLost` too. No other
//! context's state is consulted or changed. No guest input reaches a panic,
//! so hostile input can neither trap the module nor reach a neighbour.
//! Allocation failure still aborts, but the kernel's context limit bounds
//! what the executor allocates.
#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod backend;
mod carry;
pub mod clock;
mod depth_stencil;
mod images;
pub mod intake;
mod presenter;
pub mod replay;
pub mod scanout;
mod snapshot;
#[cfg(all(target_arch = "wasm32", feature = "standalone"))]
pub mod wasm;
#[cfg(all(target_arch = "wasm32", feature = "standalone"))]
mod webgl;

use alloc::borrow::Cow;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;

use backend::{Backend, ReadTarget, Twin};
use kgpu_stream::{
    AttribIPointer, AttribPointer, CLEAR_COLOR_BIT, CLEAR_DEPTH_BIT, CLEAR_STENCIL_BIT, Command, Limit,
    MAX_SURFACE_DIM, REQUIRED_EXTENSIONS, REQUIRED_LIMITS, REQUIRED_LIMITS_ES3, STREAM_HEADER_SIZE,
    SURFACE_DEPTH_STENCIL, StateBlock, TexCopySub, TexImage, TexSubImage, TextureCopySub, TextureImage,
    TextureSubImage, buf, draw, fb, prog, query, tex, uni, vtx,
};
use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::{
    BoCreatePayload, BoDestroyPayload, Completion, CompletionKind, DISPLAY_BUFFER_NONE, DisplayOp, Extent,
    BufferSpec, KGPU_ACCESS_BO, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU_BO_BUDGET_BYTES, KGPU_MAX_STREAM,
    ScanoutSource, SubmissionHeader, SubmissionKind, SubmissionView, decode_submission, encode_submission,
    kgpu_accounted_bytes, kgpu_bo_rgb_only,
};

/// The most surfaces one context may hold at once. A guest driver needs one
/// per EGL surface it has made current with the context; 64 is far above
/// that and bounds what one context can make the backend allocate.
pub const MAX_SURFACES_PER_CONTEXT: usize = 64;

/// The most textures one context may hold at once
/// (`kgpu_stream::tex::MAX_TEXTURES`, which the guest driver mirrors).
pub const MAX_TEXTURES_PER_CONTEXT: usize = tex::MAX_TEXTURES;

/// The most sampler objects one context may hold at once
/// (`kgpu_stream::tex::MAX_SAMPLERS`, which the guest driver mirrors).
pub const MAX_SAMPLERS_PER_CONTEXT: usize = tex::MAX_SAMPLERS;

/// The most buffers one context may hold at once
/// (`kgpu_stream::buf::MAX_BUFFERS`, which the guest driver mirrors).
pub const MAX_BUFFERS_PER_CONTEXT: usize = buf::MAX_BUFFERS;

/// The most renderbuffers one context may hold at once
/// (`kgpu_stream::fb::MAX_RENDERBUFFERS`, which the guest driver mirrors).
pub const MAX_RENDERBUFFERS_PER_CONTEXT: usize = fb::MAX_RENDERBUFFERS;

/// The most framebuffer objects one context may hold at once
/// (`kgpu_stream::fb::MAX_FRAMEBUFFERS`, which the guest driver mirrors).
pub const MAX_FRAMEBUFFERS_PER_CONTEXT: usize = fb::MAX_FRAMEBUFFERS;

/// The most programs one context may hold at once
/// (`kgpu_stream::prog::MAX_PROGRAMS`, which the guest driver mirrors).
pub const MAX_PROGRAMS_PER_CONTEXT: usize = prog::MAX_PROGRAMS;

const fn neg(errno: Errno) -> i32 {
    -(errno as i32)
}
const EPROTO: i32 = neg(Errno::EPROTO);
const EINVAL: i32 = neg(Errno::EINVAL);
const EIO: i32 = neg(Errno::EIO);
const ENOENT: i32 = neg(Errno::ENOENT);
const EEXIST: i32 = neg(Errno::EEXIST);
const ENOMEM: i32 = neg(Errno::ENOMEM);
const ENOSPC: i32 = neg(Errno::ENOSPC);
const ENOTSUP: i32 = neg(Errno::ENOTSUP);
const EBUSY: i32 = neg(Errno::EBUSY);
const EACCES: i32 = neg(Errno::EACCES);

/// The most RGBA8 bytes a sub-copy through executor memory reads at once
/// (module docs). The executor's memory grows to at most 256 MiB
/// (`build-wasm.sh`), and the shell refuses any one allocation past
/// 16 MiB (`wasm.rs`, `MAX_ALLOCATION`); 256 KiB is 16 rows of the widest
/// image, and the converted rows take at most as much again.
pub const COPY_CHUNK_BYTES: usize = 256 << 10;
/// A context's surface names and which one is bound, in a fixed array so
/// validating a stream against a scratch copy never allocates.
#[derive(Clone, Copy, Debug)]
struct Surfaces {
    names: [u32; MAX_SURFACES_PER_CONTEXT],
    len: usize,
    /// 0 when no surface is bound.
    bound: u32,
}

impl Surfaces {
    const EMPTY: Surfaces = Surfaces {
        names: [0; MAX_SURFACES_PER_CONTEXT],
        len: 0,
        bound: 0,
    };

    fn position(&self, surface: u32) -> Option<usize> {
        self.names[..self.len].iter().position(|&n| n == surface)
    }

    /// Check one surface-related command against the table and apply its
    /// effect on the table. `framebuffer_bound`: a framebuffer object is
    /// the target of clears, reads and copies, which then need no surface.
    fn apply(&mut self, command: &Command, framebuffer_bound: bool) -> Result<(), i32> {
        match *command {
            Command::SurfaceCreate {
                surface,
                width,
                height,
                depth_bits,
                stencil_bits,
                format,
            } => {
                let dim = 1..=MAX_SURFACE_DIM;
                if surface == 0
                    || !matches!(format, kgpu_stream::SURFACE_RGBA8 | kgpu_stream::SURFACE_RGB8)
                    || !dim.contains(&width)
                    || !dim.contains(&height)
                    || !SURFACE_DEPTH_STENCIL.contains(&(depth_bits, stencil_bits))
                {
                    return Err(EINVAL);
                }
                if self.position(surface).is_some() {
                    return Err(EEXIST);
                }
                if self.len == MAX_SURFACES_PER_CONTEXT {
                    return Err(ENOSPC);
                }
                self.names[self.len] = surface;
                self.len += 1;
            }
            Command::SurfaceBo { surface, depth_bits, stencil_bits, samples, .. } => {
                if surface == 0
                    || !SURFACE_DEPTH_STENCIL.contains(&(depth_bits, stencil_bits))
                    || i32::from(samples) > kgpu_stream::limits::MAX_SAMPLES
                {
                    return Err(EINVAL);
                }
                if self.position(surface).is_some() {
                    return Err(EEXIST);
                }
                if self.len == MAX_SURFACES_PER_CONTEXT {
                    return Err(ENOSPC);
                }
                self.names[self.len] = surface;
                self.len += 1;
            }
            Command::SurfaceColor { surface, .. } | Command::SurfaceResolve { surface } => {
                self.position(surface).ok_or(ENOENT)?;
            }
            Command::SurfaceDestroy { surface } => {
                // The table never holds name 0 (`SurfaceCreate` refuses
                // it), so destroying 0 is `ENOENT` like any unknown name.
                let at = self.position(surface).ok_or(ENOENT)?;
                self.len -= 1;
                self.names[at] = self.names[self.len];
                if self.bound == surface {
                    self.bound = 0;
                }
            }
            Command::SurfaceBind { surface } => {
                if surface != 0 && self.position(surface).is_none() {
                    return Err(ENOENT);
                }
                self.bound = surface;
            }
            // A blit or invalidation names its framebuffers itself; 0 is
            // the bound surface.
            Command::BlitFramebuffer(b) => {
                if (b.read == 0 || b.draw == 0) && self.bound == 0 {
                    return Err(EINVAL);
                }
            }
            Command::InvalidateFramebuffer(kgpu_stream::InvalidateFramebuffer { framebuffer, .. })
            | Command::FramebufferTexels(kgpu_stream::FramebufferTexels { framebuffer, .. }) => {
                if framebuffer == 0 && self.bound == 0 {
                    return Err(EINVAL);
                }
            }
            Command::Clear { .. }
            | Command::ClearBuffer(_)
            | Command::ReadPixels { .. }
            | Command::ReadPixelsToBuffer(_)
            | Command::TextureCopy(_)
            | Command::TextureCopySub(_)
            | Command::TexCopySub(_)
            | Command::Draw { .. }
            | Command::DrawIndexed { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
            | Command::FeedbackDraw(_) => {
                if self.bound == 0 && !framebuffer_bound {
                    return Err(EINVAL);
                }
            }
            Command::Viewport { .. }
            | Command::ClearColor { .. }
            | Command::SetState(_)
            | Command::TextureCreate { .. }
            | Command::TextureDestroy { .. }
            | Command::TextureImage(_)
            | Command::TextureSubImage(_)
            | Command::TexImage(_)
            | Command::TexSubImage(_)
            | Command::TexSubImageFromBuffer(_)
            | Command::TexStorage(_)
            | Command::TextureBindBlack { .. }
            | Command::TextureParam { .. }
            | Command::GenerateMipmap { .. }
            | Command::BufferCreate { .. }
            | Command::BufferDestroy { .. }
            | Command::BufferData { .. }
            | Command::BufferSubData { .. }
            | Command::RenderbufferCreate { .. }
            | Command::RenderbufferDestroy { .. }
            | Command::RenderbufferStorage { .. }
            | Command::RenderbufferStorageMultisample(_)
            | Command::FramebufferCreate { .. }
            | Command::FramebufferDestroy { .. }
            | Command::FramebufferAttach(_)
            | Command::FramebufferAttachLayer(_)
            | Command::FramebufferBuffers { .. }
            | Command::FramebufferBind { .. }
            | Command::AttribPointer(_)
            | Command::AttribEnable { .. }
            | Command::AttribCurrent { .. }
            | Command::BufferRead { .. }
            | Command::ProgramCreate(_)
            | Command::ProgramDestroy { .. }
            | Command::ProgramUse { .. }
            | Command::UniformData(_)
            | Command::DrawState(_)
            | Command::TextureBind { .. }
            | Command::TextureFromBo { .. }
            | Command::RenderbufferFromBo { .. }
            | Command::ImageCreate(_)
            | Command::ImageRelease { .. }
            | Command::ImageExport { .. }
            | Command::ImageImport { .. }
            | Command::TextureFromImage { .. }
            | Command::RenderbufferFromImage { .. }
            | Command::TextureOrphan { .. }
            | Command::TextureKeep(_)
            | Command::RequireEs3Limits
            | Command::AttribIPointer(_)
            | Command::AttribCurrentI { .. }
            | Command::AttribDivisor { .. }
            | Command::BufferCopy { .. }
            | Command::SamplerCreate { .. }
            | Command::SamplerDestroy { .. }
            | Command::SamplerParam { .. }
            | Command::SamplerBind { .. }
            | Command::AttribDetach { .. }
            | Command::UniformBufferBind { .. }
            | Command::QueryBegin { .. }
            | Command::QueryEnd { .. } => {}
        }
        Ok(())
    }
}

/// A window surface (stream version 17, ruling G9): the BO that keys its
/// depth and stencil (the window's idle back, never written), the BO its
/// color buffer is now (none until the first `SurfaceColor`), and its
/// samples per pixel (0 single-sampled, stream version 24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoSurface {
    anchor: u32,
    color: Option<u32>,
    samples: u8,
    /// Its depth and stencil bits, and the width and height of its anchor.
    depth: (u8, u8),
    size: [u32; 2],
}

/// A context's window surfaces by surface name.
type BoSurfaces = BTreeMap<u32, BoSurface>;

/// A window's device storage beside its frames (`Backend::surface_bo`):
/// (anchor BO, depth bits, stencil bits, samples), one store per key, made
/// at its first use and freed with its anchor.
type WindowStorageKey = (u32, u32, u32, u32);

/// The device storage, at `kgpu_accounted_bytes` per plane and sample, of
/// a window storage key at its anchor's size: a depth and stencil plane
/// if it has either, and for a multisampled window a color plane, each of
/// `samples` samples.
fn window_storage_bytes(key: WindowStorageKey, width: u32, height: u32) -> u64 {
    let (_, depth, stencil, samples) = key;
    let planes = u64::from(depth | stencil != 0) + u64::from(samples != 0);
    planes * u64::from(samples.max(1)) * kgpu_accounted_bytes(width, height)
}

/// A context's EGLImage siblings (`GL_OES_EGL_image`): object name -> BO.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Siblings {
    textures: BTreeMap<u32, u32>,
    renderbuffers: BTreeMap<u32, u32>,
}

impl Siblings {
    fn len(&self) -> usize {
        self.textures.len() + self.renderbuffers.len()
    }
}

/// The texture each unit's 2D target holds, as the stream leaves it: a
/// draw samples a sibling bound there, so it needs the sibling's BO.
type Units = [u32; draw::UNITS as usize];

/// What planning keeps for the BO rules (stream version 17): the window
/// surfaces and siblings as the stream leaves them, each unit's 2D
/// texture, and the BOs the stream's commands write, which zero on fault
/// clears if the run faults (ruling G4).
struct BoPlan<'a> {
    bo_surfaces: Cow<'a, BoSurfaces>,
    siblings: Cow<'a, Siblings>,
    units: Units,
    writes: Vec<u32>,
    /// The windows' depth, stencil and multisampled storage the stream
    /// makes: (anchor BO, depth bits, stencil bits, samples), each once.
    depth: Vec<WindowStorageKey>,
}

impl BoPlan<'_> {
    fn wrote(&mut self, bo: u32) -> Result<(), i32> {
        if !self.writes.contains(&bo) {
            self.writes.try_reserve(1).map_err(|_| ENOMEM)?;
            self.writes.push(bo);
        }
        Ok(())
    }
}

/// The BO of entry `index` of the submission's table, and its access. The
/// entry must be a BO entry (`EINVAL` otherwise).
fn entry_bo(view: &SubmissionView<'_>, index: u32) -> Result<(u32, u32), i32> {
    let entry = view.buffer(index).ok_or(EINVAL)?;
    if entry.access & KGPU_ACCESS_BO == 0 {
        return Err(EINVAL);
    }
    Ok((entry.bo, entry.access))
}

/// BO `bo` is listed in the submission's table, with WRITE if `write`
/// (ruling G9: a stream touches a BO-backed object only in a submission
/// that lists its BO, as a Linux execbuffer lists its BOs), else `EACCES`.
fn listed(view: &SubmissionView<'_>, bo: u32, write: bool) -> Result<(), i32> {
    let need = if write { KGPU_ACCESS_WRITE } else { KGPU_ACCESS_READ | KGPU_ACCESS_WRITE };
    for index in 0..view.buffer_count() {
        if let Some(entry) = view.buffer(index) {
            if entry.access & KGPU_ACCESS_BO != 0 && entry.bo == bo && entry.access & need != 0 {
                return Ok(());
            }
        }
    }
    Err(EACCES)
}

/// The color BO and the anchor BO of the context's draw target, as the
/// stream leaves it at this command: a window surface's, or a sibling
/// attached at a framebuffer object's color attachment (no anchor).
/// `EINVAL` for a window surface with no color buffer yet.
fn target_bos(
    surfaces: &Surfaces,
    framebuffers: &Framebuffers,
    plan: &BoPlan<'_>,
) -> Result<(ColorBos, Option<u32>), i32> {
    named_target_bos(surfaces, framebuffers, plan, framebuffers.bound)
}

/// `target_bos` of framebuffer object `framebuffer`, or of the bound
/// surface for 0, whatever is bound.
fn named_target_bos(
    surfaces: &Surfaces,
    framebuffers: &Framebuffers,
    plan: &BoPlan<'_>,
    framebuffer: u32,
) -> Result<(ColorBos, Option<u32>), i32> {
    if framebuffer != 0 {
        return Ok((framebuffer_color_bos(framebuffers, plan, framebuffer), None));
    }
    let mut colors = [None; fb::COLOR_ATTACHMENTS];
    match plan.bo_surfaces.get(&surfaces.bound) {
        Some(BoSurface { color: None, .. }) => Err(EINVAL),
        Some(&BoSurface { anchor, color, .. }) => {
            colors[0] = color;
            Ok((colors, Some(anchor)))
        }
        None => Ok((colors, None)),
    }
}

/// Check one command against the BO rules (stream version 17, module docs)
/// and apply its effect on the window surfaces and siblings. Every other
/// table already holds the command's effect.
#[allow(clippy::too_many_arguments)]
fn apply_bo(
    plan: &mut BoPlan<'_>,
    view: &SubmissionView<'_>,
    command: &Command,
    bos: &BTreeMap<u32, Bo>,
    surfaces: &Surfaces,
    textures: &Textures,
    renderbuffers: &Renderbuffers,
    framebuffers: &Framebuffers,
) -> Result<(), i32> {
    let texture_sibling = |plan: &BoPlan<'_>, texture: u32| plan.siblings.textures.get(&texture).copied();
    match *command {
        Command::SurfaceBo { surface, anchor, depth_bits, stencil_bits, samples } => {
            let (bo, access) = entry_bo(view, anchor)?;
            if access & KGPU_ACCESS_READ == 0 {
                return Err(EACCES);
            }
            let size = bos.get(&bo).map_or([0; 2], |bo| [bo.width, bo.height]);
            let window = BoSurface { anchor: bo, color: None, samples, depth: (depth_bits, stencil_bits), size };
            plan.bo_surfaces.to_mut().insert(surface, window);
            let key = (bo, u32::from(depth_bits), u32::from(stencil_bits), u32::from(samples));
            if (key.1 | key.2 | key.3) != 0 && !plan.depth.contains(&key) {
                plan.depth.try_reserve(1).map_err(|_| ENOMEM)?;
                plan.depth.push(key);
            }
        }
        // Stream version 24: the resolve writes the window's color BO, so
        // the window must have one, listed WRITE, and be multisampled.
        Command::SurfaceResolve { surface } => {
            let Some(&BoSurface { color: Some(color), samples: 1.., .. }) = plan.bo_surfaces.get(&surface) else {
                return Err(EINVAL);
            };
            listed(view, color, true)?;
            plan.wrote(color)?;
        }
        Command::SurfaceColor { surface, buffer } => {
            let Some(&window) = plan.bo_surfaces.get(&surface) else {
                return Err(EINVAL);
            };
            let anchor = window.anchor;
            // Stream version 18: the detach a swap ends with (ruling F19).
            // The window then names no BO, so no later bind of it writes
            // the frame the display shows.
            if buffer == kgpu_stream::SURFACE_COLOR_NONE {
                plan.bo_surfaces.to_mut().insert(surface, BoSurface { color: None, ..window });
                return Ok(());
            }
            let (bo, access) = entry_bo(view, buffer)?;
            if access & KGPU_ACCESS_WRITE == 0 {
                return Err(EACCES);
            }
            // The anchor is the window's identity, never rendered to (G9).
            let size = |bo: u32| bos.get(&bo).map(|b| (b.width, b.height));
            if bo == anchor || size(bo).is_none() || size(bo) != size(anchor) {
                return Err(EINVAL);
            }
            plan.bo_surfaces.to_mut().insert(surface, BoSurface { color: Some(bo), ..window });
            // The window renders into it from now on.
            plan.wrote(bo)?;
        }
        Command::SurfaceDestroy { surface } => {
            if plan.bo_surfaces.contains_key(&surface) {
                plan.bo_surfaces.to_mut().remove(&surface);
            }
        }
        // Binding a BO-backed target makes GL render into its color BO
        // until another bind succeeds, whatever the model says later (Task
        // 7 review I3: a refused bind leaves it bound), so the bind is a
        // write of the run and needs WRITE.
        Command::SurfaceBind { surface } => {
            if let Some(&BoSurface { anchor, color, .. }) = plan.bo_surfaces.get(&surface) {
                listed(view, anchor, false)?;
                if let Some(color) = color {
                    listed(view, color, true)?;
                    plan.wrote(color)?;
                }
            }
        }
        Command::FramebufferBind { framebuffer } => {
            let (colors, anchor) = if framebuffer == 0 {
                target_bos(surfaces, framebuffers, plan).unwrap_or(([None; fb::COLOR_ATTACHMENTS], None))
            } else {
                (framebuffer_color_bos(framebuffers, plan, framebuffer), None)
            };
            if let Some(anchor) = anchor {
                listed(view, anchor, false)?;
            }
            for color in colors.into_iter().flatten() {
                listed(view, color, true)?;
                plan.wrote(color)?;
            }
        }
        Command::TextureFromBo { texture, buffer } => {
            if texture_target(textures, texture)? != tex::TEXTURE_2D {
                return Err(EINVAL);
            }
            let (bo, _) = entry_bo(view, buffer)?;
            plan.siblings.to_mut().textures.insert(texture, bo);
        }
        Command::RenderbufferFromBo { renderbuffer, buffer } => {
            if !renderbuffers.contains(&renderbuffer) {
                return Err(ENOENT);
            }
            let (bo, _) = entry_bo(view, buffer)?;
            plan.siblings.to_mut().renderbuffers.insert(renderbuffer, bo);
        }
        // Re-specifying a sibling, or destroying it, ends the relation: a
        // re-specified sibling is a fresh object (OES_EGL_image's orphaning).
        Command::TextureImage(TextureImage { texture, .. })
        | Command::TexImage(TexImage { texture, .. })
        | Command::TexStorage(kgpu_stream::TexStorage { texture, .. })
        | Command::TextureCopy(kgpu_stream::TextureCopy { texture, .. })
        | Command::TextureFromImage { texture, .. }
        | Command::TextureDestroy { texture } => {
            if let Command::TextureCopy(_) = command {
                let (colors, anchor) = target_bos(surfaces, framebuffers, plan)?;
                for bo in colors.into_iter().flatten().chain(anchor) {
                    listed(view, bo, false)?;
                }
            }
            if texture_sibling(plan, texture).is_some() {
                plan.siblings.to_mut().textures.remove(&texture);
            }
            if matches!(command, Command::TextureDestroy { .. }) {
                for unit in plan.units.iter_mut().filter(|t| **t == texture) {
                    *unit = 0;
                }
            }
        }
        Command::RenderbufferStorage { renderbuffer, .. }
        | Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample { renderbuffer, .. })
        | Command::RenderbufferFromImage { renderbuffer, .. }
        | Command::RenderbufferDestroy { renderbuffer } => {
            if plan.siblings.renderbuffers.contains_key(&renderbuffer) {
                plan.siblings.to_mut().renderbuffers.remove(&renderbuffer);
            }
        }
        Command::TextureSubImage(TextureSubImage { texture, .. })
        | Command::TexSubImage(TexSubImage { texture, .. })
        | Command::TexSubImageFromBuffer(kgpu_stream::TexSubImageFromBuffer { texture, .. }) => {
            if let Some(bo) = texture_sibling(plan, texture) {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
        }
        // A 3D or 2D array texture is never a sibling: it only reads.
        Command::TexCopySub(_) => {
            let (colors, anchor) = target_bos(surfaces, framebuffers, plan)?;
            for bo in colors.into_iter().flatten().chain(anchor) {
                listed(view, bo, false)?;
            }
        }
        Command::TextureCopySub(t) => {
            let (colors, anchor) = target_bos(surfaces, framebuffers, plan)?;
            for bo in colors.into_iter().flatten().chain(anchor) {
                listed(view, bo, false)?;
            }
            if let Some(bo) = texture_sibling(plan, t.texture) {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
        }
        // A sibling's levels past 0 would live in the BO's shared texture,
        // changing every other sibling: the guest driver refuses it.
        Command::GenerateMipmap { texture } => {
            if texture_sibling(plan, texture).is_some() {
                return Err(EINVAL);
            }
        }
        Command::TextureParam { texture, .. } => {
            if let Some(bo) = texture_sibling(plan, texture) {
                listed(view, bo, false)?;
            }
        }
        // Only a 2D texture is ever a sibling, so the units track the 2D
        // target alone: a unit's 3D, 2D array or cube texture samples no
        // BO.
        Command::TextureBind { unit, target, texture } => {
            if target == tex::TEXTURE_2D {
                plan.units[unit as usize] = texture;
                if let Some(bo) = texture_sibling(plan, texture) {
                    listed(view, bo, false)?;
                }
            }
        }
        // A black texture is no sibling: the unit samples no BO.
        Command::TextureBindBlack { unit, target, .. } => {
            if target == tex::TEXTURE_2D {
                plan.units[unit as usize] = 0;
            }
        }
        // Attaching binds the framebuffer in GL (the backend attaches
        // through its own bind), so its color BO, the one attached now
        // included, is a write of the run (review I3), as for a bind.
        Command::FramebufferAttach(a) => {
            let sibling = match a.kind {
                fb::TEXTURE => texture_sibling(plan, a.name),
                fb::RENDERBUFFER => plan.siblings.renderbuffers.get(&a.name).copied(),
                _ => None,
            };
            // A sibling has one level, its BO's (a texture's level 0).
            if sibling.is_some() && a.level != 0 {
                return Err(EINVAL);
            }
            for bo in sibling.into_iter().chain(framebuffer_color_bos(framebuffers, plan, a.framebuffer).into_iter().flatten()) {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
        }
        // A 3D or 2D array texture is never a sibling, but the bind the
        // attach makes holds the framebuffer's other color points.
        Command::FramebufferAttachLayer(kgpu_stream::FramebufferAttachLayer { framebuffer, .. })
        | Command::FramebufferBuffers { framebuffer, .. } => {
            for bo in framebuffer_color_bos(framebuffers, plan, framebuffer).into_iter().flatten() {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
        }
        Command::Clear { .. }
        | Command::ClearBuffer(_)
        | Command::Draw { .. }
        | Command::DrawIndexed { .. }
        | Command::DrawInstanced { .. }
        | Command::DrawIndexedInstanced { .. }
        | Command::FeedbackDraw(_) => {
            let (colors, anchor) = target_bos(surfaces, framebuffers, plan)?;
            if let Some(anchor) = anchor {
                listed(view, anchor, false)?;
            }
            for color in colors.into_iter().flatten() {
                listed(view, color, true)?;
                plan.wrote(color)?;
            }
            if !matches!(command, Command::Clear { .. } | Command::ClearBuffer(_)) && !plan.siblings.textures.is_empty() {
                for i in 0..plan.units.len() {
                    if let Some(bo) = texture_sibling(plan, plan.units[i]) {
                        listed(view, bo, false)?;
                    }
                }
            }
        }
        Command::ReadPixels { .. } | Command::ReadPixelsToBuffer(_) => {
            let (colors, anchor) = target_bos(surfaces, framebuffers, plan)?;
            for bo in colors.into_iter().flatten().chain(anchor) {
                listed(view, bo, false)?;
            }
        }
        // A blit reads every color BO of its read framebuffer and writes
        // every one of its draw framebuffer, whatever the read and draw
        // buffers select, as a bind would. The same BO on both sides is
        // listed for writing.
        Command::BlitFramebuffer(b) => {
            let (reads, read_anchor) = named_target_bos(surfaces, framebuffers, plan, b.read)?;
            let (writes, draw_anchor) = named_target_bos(surfaces, framebuffers, plan, b.draw)?;
            for bo in reads.into_iter().flatten().chain(read_anchor).chain(draw_anchor) {
                if !writes.contains(&Some(bo)) {
                    listed(view, bo, false)?;
                }
            }
            for bo in writes.into_iter().flatten() {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
        }
        // Invalidating makes the contents undefined, and texels take their
        // place: a write.
        Command::InvalidateFramebuffer(kgpu_stream::InvalidateFramebuffer { framebuffer, .. })
        | Command::FramebufferTexels(kgpu_stream::FramebufferTexels { framebuffer, .. }) => {
            let (colors, anchor) = named_target_bos(surfaces, framebuffers, plan, framebuffer)?;
            if let Some(anchor) = anchor {
                listed(view, anchor, false)?;
            }
            for color in colors.into_iter().flatten() {
                listed(view, color, true)?;
                plan.wrote(color)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// A context's textures: name -> target.
type Textures = BTreeMap<u32, u32>;

/// The target of live texture `texture`.
fn texture_target(textures: &Textures, texture: u32) -> Result<u32, i32> {
    textures.get(&texture).copied().ok_or(ENOENT)
}

/// An OpenGL ES 3.0 image record's `target` names an image of
/// `texture`'s (`tex::es3_image_target`), and `level` exists for it: the
/// level's largest width and height, and its largest depth.
fn check_es3_image(textures: &Textures, texture: u32, target: u32, level: i32) -> Result<(i32, i32), i32> {
    let of = texture_target(textures, texture)?;
    if tex::es3_image_target(target) != Some(of) {
        return Err(EINVAL);
    }
    Ok((tex::max_size(of, level).ok_or(EINVAL)?, tex::max_depth(of, level).ok_or(EINVAL)?))
}

/// The `TextureImage` a `TexImage` of a 2D texture's or a cube face's
/// image is to the backend's 2D calls.
fn texture_image(t: &TexImage) -> TextureImage {
    TextureImage {
        texture: t.texture,
        face: t.target,
        level: t.level,
        internalformat: t.internalformat,
        width: t.width,
        height: t.height,
        format: t.format,
        type_: t.type_,
        buffer: t.buffer,
        buffer_offset: t.buffer_offset,
    }
}

/// Whether `target` names a 3D or 2D array texture's image, which has a
/// depth.
fn is_volume(target: u32) -> bool {
    matches!(target, tex::TEXTURE_3D | tex::TEXTURE_2D_ARRAY)
}

/// `face` belongs to `texture`'s target, and `level` exists for it.
fn check_face(textures: &Textures, texture: u32, face: u32, level: i32) -> Result<i32, i32> {
    let target = texture_target(textures, texture)?;
    if tex::face_target(face) != Some(target) {
        return Err(EINVAL);
    }
    tex::max_size(target, level).ok_or(EINVAL)
}

/// Check one texture command against the table and apply its effect on
/// it; the table is copied only when a command changes it.
fn apply_texture(textures: &mut Cow<'_, Textures>, command: &Command) -> Result<(), i32> {
    let non_negative = |values: &[i32]| values.iter().all(|&v| v >= 0);
    match *command {
        // `check` has matched the target against the stream's version.
        Command::TextureCreate { texture, target } => {
            if texture == 0 || tex::target_since(target).is_none() {
                return Err(EINVAL);
            }
            if textures.contains_key(&texture) {
                return Err(EEXIST);
            }
            if textures.len() == MAX_TEXTURES_PER_CONTEXT {
                return Err(ENOSPC);
            }
            textures.to_mut().insert(texture, target);
        }
        Command::TextureDestroy { texture } => {
            texture_target(textures, texture)?;
            textures.to_mut().remove(&texture);
        }
        Command::TextureImage(t) => {
            let max = check_face(textures, t.texture, t.face, t.level)?;
            let square = t.face == tex::TEXTURE_2D || t.width == t.height;
            if !(0..=max).contains(&t.width)
                || !(0..=max).contains(&t.height)
                || !square
                || t.internalformat != t.format
                || tex::bytes_per_pixel(t.format, t.type_).is_none()
                || !tex::executor_pair(t.format, t.type_)
            {
                return Err(EINVAL);
            }
        }
        Command::TextureSubImage(t) => {
            let max = check_face(textures, t.texture, t.face, t.level)?;
            if !non_negative(&[t.x, t.y, t.width, t.height])
                || i64::from(t.x) + i64::from(t.width) > i64::from(max)
                || i64::from(t.y) + i64::from(t.height) > i64::from(max)
                || tex::bytes_per_pixel(t.format, t.type_).is_none()
                || !tex::executor_pair(t.format, t.type_)
            {
                return Err(EINVAL);
            }
        }
        // OpenGL ES 3.0's images (stream version 24): a 2D texture's or a
        // cube face's has depth 1, a 3D or 2D array texture's a depth
        // within the level's, and a combination of Table 3.2 or 3.3.
        // Data of `FLOAT_32_UNSIGNED_INT_24_8_REV` is drawn into the image
        // (`depth_stencil`), which a 3D texture's never is: depth and
        // stencil images are 2D, array and cube map images only (§3.8.3).
        Command::TexImage(t) => {
            let (max, max_depth) = check_es3_image(textures, t.texture, t.target, t.level)?;
            let square = tex::face_target(t.target) != Some(tex::TEXTURE_CUBE_MAP) || t.width == t.height;
            let depth = if is_volume(t.target) { (0..=max_depth).contains(&t.depth) } else { t.depth == 1 };
            if !(0..=max).contains(&t.width)
                || !(0..=max).contains(&t.height)
                || !depth
                || !square
                || tex::es3_pixel_bytes(t.internalformat, t.format, t.type_).is_none()
                || (t.target == tex::TEXTURE_3D && depth_stencil::drawn(t.type_))
            {
                return Err(EINVAL);
            }
        }
        Command::TexSubImage(t) => {
            check_es3_region(textures, t.texture, t.target, t.level, [t.x, t.y, t.z], [t.width, t.height, t.depth])?;
            if tex::es3_pair_bytes(t.format, t.type_).is_none()
                || (t.target == tex::TEXTURE_3D && depth_stencil::drawn(t.type_))
            {
                return Err(EINVAL);
            }
        }
        // Its layout and store are `check`'s and `apply_buffer`'s.
        Command::TexSubImageFromBuffer(t) => {
            check_es3_region(textures, t.texture, t.target, t.level, [t.x, t.y, t.z], [t.width, t.height, t.depth])?;
        }
        // One layer of a 3D or 2D array image, with `TextureCopySub`'s
        // pairs.
        Command::TexCopySub(t) => {
            if !is_volume(t.target) {
                return Err(EINVAL);
            }
            let region = [t.xoffset, t.yoffset, t.zoffset];
            check_es3_region(textures, t.texture, t.target, t.level, region, [t.width, t.height, 1])?;
            if !copy_pairs_ok((t.format, t.type_), (t.source_format, t.source_type), t.flip_y) {
                return Err(EINVAL);
            }
        }
        Command::TextureCopy(t) => {
            let max = check_face(textures, t.texture, t.face, t.level)?;
            let square = t.face == tex::TEXTURE_2D || t.width == t.height;
            if !(0..=max).contains(&t.width)
                || !(0..=max).contains(&t.height)
                || !square
                || !copy_format_ok(t.internalformat, t.flip_y)
            {
                return Err(EINVAL);
            }
        }
        Command::TextureCopySub(t) => {
            let max = check_face(textures, t.texture, t.face, t.level)?;
            if !non_negative(&[t.xoffset, t.yoffset, t.width, t.height])
                || i64::from(t.xoffset) + i64::from(t.width) > i64::from(max)
                || i64::from(t.yoffset) + i64::from(t.height) > i64::from(max)
                || !copy_pairs_ok((t.format, t.type_), (t.source_format, t.source_type), t.flip_y)
            {
                return Err(EINVAL);
            }
        }
        // `check` has matched the parameter and value to the version.
        Command::TextureParam { texture, .. } => {
            texture_target(textures, texture)?;
        }
        // `check` has matched the record's shape to its target, which must
        // be the texture's. Whether the texture is immutable already the
        // executor does not track: WebGL 2 refuses a second storage, or an
        // image specification after one, and the run's check reports it.
        Command::TexStorage(t) => {
            if texture_target(textures, t.texture)? != t.target {
                return Err(EINVAL);
            }
        }
        // A unit samples a live texture of the target it names, or black.
        Command::TextureBind { target, texture, .. } if texture != 0 => {
            if texture_target(textures, texture)? != target {
                return Err(EINVAL);
            }
        }
        Command::GenerateMipmap { texture } => {
            texture_target(textures, texture)?;
        }
        _ => {}
    }
    Ok(())
}

/// A sub-copy's destination image pair and source color buffer pair: both
/// `tex::PIXEL_FORMATS` pairs, the source's of a color buffer's formats.
/// The driver copies no half floats (Known gaps), and the copy steps
/// would hand WebGL the unlowered type. A copy into a sized image may
/// instead name one `tex::ES3_COPY_PAIRS` pair on both sides, which is
/// one platform copy (`tex::copy_converts`): never a flipped one, which
/// goes in steps those pairs have no pixels for.
fn copy_pairs_ok(dest: (u32, u32), source: (u32, u32), flip_y: bool) -> bool {
    if dest == source && tex::ES3_COPY_PAIRS.contains(&dest) {
        return !flip_y;
    }
    tex::bytes_per_pixel(dest.0, dest.1).is_some()
        && tex::bytes_per_pixel(source.0, source.1).is_some()
        && matches!(source.0, tex::RGB | tex::RGBA | tex::RED | tex::RG)
        && dest.1 != tex::HALF_FLOAT_OES
        && source.1 != tex::HALF_FLOAT_OES
}

/// A `TextureCopy`'s internal format: an unsized one, or a sized color
/// one. A flipped copy's source is an RGBA8 window surface, whose
/// component sizes only the 8-bit unsigned normalized linear formats
/// match (ES 3.0.6 §3.8.5), and `copy_flipped` specifies those as their
/// unsigned byte pairs.
fn copy_format_ok(internalformat: u32, flip_y: bool) -> bool {
    if tex::FORMATS.contains(&internalformat) {
        return true;
    }
    if flip_y {
        return matches!(internalformat, tex::R8 | tex::RG8 | tex::RGB8 | tex::RGBA8);
    }
    tex::sized(internalformat).is_some_and(|s| matches!(s.base, tex::RED | tex::RG | tex::RGB | tex::RGBA))
}

/// An OpenGL ES 3.0 region record's image exists (`check_es3_image`) and
/// the region, at `at` of `size`, is non-negative and lies within the
/// level's largest image: x and y within its width and height, z within
/// its depth. A 2D image or a cube face's region has z 0 and depth 1.
fn check_es3_region(textures: &Textures, texture: u32, target: u32, level: i32, at: [i32; 3], size: [i32; 3])
    -> Result<(), i32> {
    let (max, max_depth) = check_es3_image(textures, texture, target, level)?;
    let within =
        |at: i32, size: i32, max: i32| at >= 0 && size >= 0 && i64::from(at) + i64::from(size) <= i64::from(max);
    let z_ok = if is_volume(target) { within(at[2], size[2], max_depth) } else { (at[2], size[2]) == (0, 1) };
    if !within(at[0], size[0], max) || !within(at[1], size[1], max) || !z_ok {
        return Err(EINVAL);
    }
    Ok(())
}

/// A context's sampler objects by name (stream version 24).
type Samplers = BTreeSet<u32>;

/// Check one sampler command against the table and apply its effect on
/// it; the table is copied only when a command changes it. `check` has
/// matched a parameter and its value, and a unit, to the record.
fn apply_sampler(samplers: &mut Cow<'_, Samplers>, command: &Command) -> Result<(), i32> {
    match *command {
        Command::SamplerCreate { sampler } => {
            if sampler == 0 {
                return Err(EINVAL);
            }
            if samplers.contains(&sampler) {
                return Err(EEXIST);
            }
            if samplers.len() == MAX_SAMPLERS_PER_CONTEXT {
                return Err(ENOSPC);
            }
            samplers.to_mut().insert(sampler);
        }
        Command::SamplerDestroy { sampler } => {
            if !samplers.contains(&sampler) {
                return Err(ENOENT);
            }
            samplers.to_mut().remove(&sampler);
        }
        Command::SamplerParam { sampler, .. } => {
            if !samplers.contains(&sampler) {
                return Err(ENOENT);
            }
        }
        Command::SamplerBind { sampler, .. } => {
            if sampler != 0 && !samplers.contains(&sampler) {
                return Err(ENOENT);
            }
        }
        _ => {}
    }
    Ok(())
}

/// A context's buffers: name -> store size in bytes.
type Buffers = BTreeMap<u32, u32>;

/// Check one buffer command of a stream of `version` against the table and
/// apply its effect on it; the table is copied only when a command changes
/// it.
fn apply_buffer(buffers: &mut Cow<'_, Buffers>, command: &Command, version: u16) -> Result<(), i32> {
    let size_of = |buffer: u32| buffers.get(&buffer).copied().ok_or(ENOENT);
    match *command {
        Command::BufferCreate { buffer } => {
            if buffer == 0 {
                return Err(EINVAL);
            }
            if buffers.contains_key(&buffer) {
                return Err(EEXIST);
            }
            if buffers.len() == MAX_BUFFERS_PER_CONTEXT {
                return Err(ENOSPC);
            }
            buffers.to_mut().insert(buffer, 0);
        }
        Command::BufferDestroy { buffer } => {
            size_of(buffer)?;
            buffers.to_mut().remove(&buffer);
        }
        Command::BufferData { buffer, size, usage, target, .. } => {
            size_of(buffer)?;
            let usage_known = buf::usage_since(usage).is_some_and(|since| since <= version);
            if !usage_known || size > buf::MAX_SIZE || !buf::TARGETS.contains(&target) {
                return Err(EINVAL);
            }
            buffers.to_mut().insert(buffer, size);
        }
        Command::BufferSubData { buffer, offset, size, .. } | Command::BufferRead { buffer, offset, size, .. } => {
            let store = size_of(buffer)?;
            if u64::from(offset) + u64::from(size) > u64::from(store) {
                return Err(EINVAL);
            }
        }
        Command::BufferCopy { read, write, read_offset, write_offset, size } => {
            let inside = |offset: u32, store: u32| u64::from(offset) + u64::from(size) <= u64::from(store);
            if !inside(read_offset, size_of(read)?) || !inside(write_offset, size_of(write)?) {
                return Err(EINVAL);
            }
            let disjoint = u64::from(read_offset) + u64::from(size) <= u64::from(write_offset)
                || u64::from(write_offset) + u64::from(size) <= u64::from(read_offset);
            if read == write && size != 0 && !disjoint {
                return Err(EINVAL);
            }
        }
        Command::ReadPixelsToBuffer(r) => {
            let store = size_of(r.buffer)?;
            if pack_end(&r)? > u64::from(store) {
                return Err(EINVAL);
            }
        }
        // ES 3.0.6 §3.7.1: an upload from a pixel unpack buffer reads only
        // its store, as WebGL 2 also requires.
        Command::TexSubImageFromBuffer(t) => {
            let store = size_of(t.buffer)?;
            if tex::unpack_end(&t).ok_or(EINVAL)? > u64::from(store) {
                return Err(EINVAL);
            }
        }
        // Each capture range lies inside its store: WebGL 2 refuses a
        // draw that would write past it, and the guest driver checks
        // first (OpenGL ES 3.0.6 §2.15.2).
        Command::FeedbackDraw(f) => {
            for r in &f.ranges[..f.points()] {
                if u64::from(r.offset) + u64::from(r.size) > u64::from(size_of(r.buffer)?) {
                    return Err(EINVAL);
                }
            }
        }
        // A uniform block reads only the range, which WebGL 2 requires to
        // lie inside the store at the draw.
        Command::UniformBufferBind { buffer, offset, size, .. } => {
            if u64::from(offset) + u64::from(size) > u64::from(size_of(buffer)?) {
                return Err(EINVAL);
            }
        }
        // An array may name a buffer of any size: a draw reads it, and
        // the guest driver checks its range first.
        Command::AttribPointer(AttribPointer { buffer, .. })
        | Command::AttribIPointer(AttribIPointer { buffer, .. }) => {
            size_of(buffer)?;
        }
        // The indices lie inside the store: WebGL refuses a draw that
        // reads past it, and the guest driver checks first (§2.8 as
        // WebGL requires).
        Command::DrawIndexed { count, type_, buffer, offset, .. }
        | Command::DrawIndexedInstanced { count, type_, buffer, offset, .. } => {
            let store = size_of(buffer)?;
            let size = draw::index_size(type_).ok_or(EINVAL)?;
            if u64::from(offset) + u64::from(count) * u64::from(size) > u64::from(store) {
                return Err(EINVAL);
            }
        }
        _ => {}
    }
    Ok(())
}

/// What the backend holds for one kgpu buffer, as execution has left it:
/// the store's size and usage, and which twins exist (by `Twin` index).
#[derive(Clone, Copy, Debug)]
struct Store {
    size: u32,
    usage: u32,
    twins: [bool; 2],
}

/// A context's stores by buffer name.
type Stores = BTreeMap<u32, Store>;

/// The usage hint a twin's WebGL storage is given for a store of `usage`.
/// ES 3.0.6 §2.10.2 makes usage a performance hint that changes no
/// behavior, and the driver answers `BUFFER_USAGE` from its own state, so
/// the hint WebGL gets is the executor's choice.
///
/// [RUNTIME-WORKAROUND: CHROMIUM-READ-USAGE-SHADOW-COPY] Chromium's
/// readback copies of `*_READ` buffers fail a fence's flush on an element
/// array and crash the GPU process when such a buffer is fenced, written
/// and stored smaller, losing every context, so WebGL gets the drawing
/// usage of the same frequency. Readback (`getBufferSubData`) is correct
/// with any usage; only Chromium's acceleration of it is given up.
fn webgl_usage(usage: u32) -> u32 {
    match usage {
        buf::STREAM_READ => buf::STREAM_DRAW,
        buf::STATIC_READ => buf::STATIC_DRAW,
        buf::DYNAMIC_READ => buf::DYNAMIC_DRAW,
        _ => usage,
    }
}

/// Makes buffer `buffer`'s `twin` exist: created, and seeded from the
/// opposite twin if that one holds a store (module docs).
fn ensure_twin(backend: &mut impl Backend, stores: &mut Stores, context: u32, buffer: u32, twin: Twin) -> Result<(), i32> {
    let store = stores.get_mut(&buffer).ok_or(ENOENT)?;
    if store.twins[twin as usize] {
        return Ok(());
    }
    backend.create_buffer(context, buffer, twin).map_err(errno)?;
    store.twins[twin as usize] = true;
    let from = twin.opposite();
    if store.twins[from as usize] && store.size != 0 {
        backend.seed_buffer(context, buffer, from, store.size, webgl_usage(store.usage)).map_err(errno)?;
    }
    Ok(())
}

/// The twins buffer `buffer` has, in `Twin` order.
fn twins_of(stores: &Stores, buffer: u32) -> Result<impl Iterator<Item = Twin>, i32> {
    let store = stores.get(&buffer).ok_or(ENOENT)?;
    Ok([Twin::Other, Twin::Element].into_iter().filter(move |&t| store.twins[t as usize]))
}

/// A context's renderbuffer names.
type Renderbuffers = alloc::collections::BTreeSet<u32>;

/// What one attachment point holds: `fb::TEXTURE` or `fb::RENDERBUFFER`,
/// the name, and the attach target (a texture's face: 2D or a cube face;
/// a 3D or 2D array texture's own target), level and layer (`None` but
/// for a layer of a 3D or 2D array texture), so the point can be attached
/// again after its storage changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    kind: u32,
    name: u32,
    target: u32,
    level: i32,
    layer: Option<i32>,
}

impl Point {
    /// The record that attaches this point of `framebuffer` again.
    fn attach(&self, framebuffer: u32, attachment: u32) -> Command {
        match self.layer {
            Some(layer) => Command::FramebufferAttachLayer(kgpu_stream::FramebufferAttachLayer {
                framebuffer, attachment, texture: self.name, level: self.level, layer,
            }),
            None => Command::FramebufferAttach(kgpu_stream::FramebufferAttach {
                framebuffer, attachment, kind: self.kind, name: self.name, target: self.target, level: self.level,
            }),
        }
    }
}

type Attached = Option<Point>;

/// What a `TextureCopy` reads, as the stream leaves it at the command: the
/// bound framebuffer object (0: the bound surface is the source) and what
/// each of its color attachment points holds.
#[derive(Clone, Copy, Debug)]
struct CopySource {
    framebuffer: u32,
    colors: [Attached; fb::COLOR_ATTACHMENTS],
}

impl CopySource {
    fn of(framebuffers: &Framebuffers) -> CopySource {
        let points = framebuffers.objects.get(&framebuffers.bound);
        let colors = core::array::from_fn(|i| points.and_then(|points| points[fb::color_point(i)]));
        CopySource { framebuffer: framebuffers.bound, colors }
    }
}

/// A context's framebuffer objects (name -> each of `fb::ATTACHMENTS`), and
/// the bound one (0: the bound surface is the target).
#[derive(Clone, Debug, Default)]
struct Framebuffers {
    objects: BTreeMap<u32, [Attached; fb::ATTACHMENTS.len()]>,
    bound: u32,
}

/// The detaches that must precede destroying object `name` of `kind`: one
/// for each attachment point of each framebuffer that holds it.
fn detach_everywhere(framebuffers: &mut Cow<'_, Framebuffers>, kind: u32, name: u32, out: &mut Vec<Command>) -> Result<(), i32> {
    let holders: Vec<(u32, usize)> = framebuffers
        .objects
        .iter()
        .flat_map(|(&f, points)| {
            points
                .iter()
                .enumerate()
                .filter(|(_, a)| a.is_some_and(|p| (p.kind, p.name) == (kind, name)))
                .map(move |(i, _)| (f, i))
        })
        .collect();
    for (framebuffer, i) in holders {
        framebuffers.to_mut().objects.get_mut(&framebuffer).expect("listed")[i] = None;
        out.try_reserve(1).map_err(|_| ENOMEM)?;
        out.push(Command::FramebufferAttach(kgpu_stream::FramebufferAttach {
            framebuffer,
            attachment: fb::ATTACHMENTS[i],
            kind: fb::NONE,
            name: 0,
            target: 0,
            level: 0,
        }));
    }
    Ok(())
}

/// The texture or renderbuffer whose storage `command` may replace, as
/// (`fb::TEXTURE` or `fb::RENDERBUFFER`, name): a (re-)specification, or
/// making it an EGLImage sibling, of a BO or of a GL-object image, or
/// orphaning an image source.
fn storage_object(command: &Command) -> Option<(u32, u32)> {
    match *command {
        Command::TextureImage(TextureImage { texture, .. })
        | Command::TexImage(TexImage { texture, .. })
        | Command::TexStorage(kgpu_stream::TexStorage { texture, .. })
        | Command::TextureCopy(kgpu_stream::TextureCopy { texture, .. })
        | Command::TextureFromBo { texture, .. }
        | Command::TextureFromImage { texture, .. }
        | Command::TextureOrphan { texture } => Some((fb::TEXTURE, texture)),
        Command::RenderbufferStorage { renderbuffer, .. }
        | Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample { renderbuffer, .. })
        | Command::RenderbufferFromBo { renderbuffer, .. }
        | Command::RenderbufferFromImage { renderbuffer, .. } => Some((fb::RENDERBUFFER, renderbuffer)),
        // A color renderbuffer's storage moves into a texture (Task 12).
        Command::ImageCreate(kgpu_stream::ImageCreate { kind: kgpu_stream::img::RENDERBUFFER, object, .. }) => {
            Some((fb::RENDERBUFFER, object))
        }
        _ => None,
    }
}

/// The BO `object` is a sibling of, as the plan leaves it.
fn sibling_bo(plan: &BoPlan<'_>, (kind, name): (u32, u32)) -> Option<u32> {
    if kind == fb::TEXTURE { plan.siblings.textures.get(&name) } else { plan.siblings.renderbuffers.get(&name) }.copied()
}

/// `object`'s storage object changed (Task 7 review C1): it became a
/// sibling of `bo`, or an orphaned one with storage of its own, so the
/// platform object behind it is another one. GL's framebuffer attachments
/// name the platform object, so every framebuffer point that holds
/// `object` is attached again after the change, as `detach_everywhere`
/// detaches before a destroy, and the executor's model and GL agree on
/// what each framebuffer renders into. Attaching binds the framebuffer in
/// GL, so a sibling attached again is a write of the run (review I3).
/// Only a sibling relation changes the platform object: re-specifying a
/// plain texture or renderbuffer keeps it.
fn reattach_everywhere(
    framebuffers: &Framebuffers,
    (kind, name): (u32, u32),
    bo: Option<u32>,
    view: &SubmissionView<'_>,
    plan: &mut BoPlan<'_>,
    out: &mut Vec<Command>,
) -> Result<(), i32> {
    for (&framebuffer, points) in &framebuffers.objects {
        for (i, attached) in points.iter().enumerate() {
            let Some(point) = *attached else { continue };
            if (point.kind, point.name) != (kind, name) {
                continue;
            }
            if let Some(bo) = bo {
                listed(view, bo, true)?;
                plan.wrote(bo)?;
            }
            out.try_reserve(1).map_err(|_| ENOMEM)?;
            out.push(point.attach(framebuffer, fb::ATTACHMENTS[i]));
        }
    }
    Ok(())
}

/// The BOs of framebuffer object `framebuffer`'s color attachments that
/// are siblings, one per color point. Every one counts, whatever the
/// object's draw and read buffers select: the BO rules need only bound
/// what a run may touch, and a bind makes GL hold them all.
fn framebuffer_color_bos(framebuffers: &Framebuffers, plan: &BoPlan<'_>, framebuffer: u32) -> ColorBos {
    let mut out = [None; fb::COLOR_ATTACHMENTS];
    let Some(points) = framebuffers.objects.get(&framebuffer) else { return out };
    for (i, bo) in out.iter_mut().enumerate() {
        *bo = match points[fb::color_point(i)] {
            Some(Point { kind: fb::TEXTURE, name, .. }) => plan.siblings.textures.get(&name).copied(),
            Some(Point { kind: fb::RENDERBUFFER, name, .. }) => plan.siblings.renderbuffers.get(&name).copied(),
            _ => None,
        };
    }
    out
}

/// The color BOs of a target, one per color point a framebuffer object
/// has (a window surface's is the first).
type ColorBos = [Option<u32>; fb::COLOR_ATTACHMENTS];

/// Check one renderbuffer or framebuffer command against the tables and
/// apply its effect on them; a destroy of an attached renderbuffer or
/// texture adds its detaches to `out` (module docs). `textures` is the
/// texture table as the command finds it.
fn apply_framebuffer(
    renderbuffers: &mut Cow<'_, Renderbuffers>,
    framebuffers: &mut Cow<'_, Framebuffers>,
    textures: &Textures,
    command: &Command,
    version: u16,
    out: &mut Vec<Command>,
) -> Result<(), i32> {
    // An attachment point the stream's version has.
    let point = |attachment: u32| match fb::attachment_since(attachment) {
        Some(since) if since <= version => fb::attachment_index(attachment).ok_or(EINVAL),
        _ => Err(EINVAL),
    };
    let live_framebuffer = |framebuffers: &Framebuffers, f: u32| {
        if framebuffers.objects.contains_key(&f) { Ok(()) } else { Err(ENOENT) }
    };
    match *command {
        Command::RenderbufferCreate { renderbuffer } => {
            if renderbuffer == 0 {
                return Err(EINVAL);
            }
            if renderbuffers.contains(&renderbuffer) {
                return Err(EEXIST);
            }
            if renderbuffers.len() == MAX_RENDERBUFFERS_PER_CONTEXT {
                return Err(ENOSPC);
            }
            renderbuffers.to_mut().insert(renderbuffer);
        }
        Command::RenderbufferDestroy { renderbuffer } => {
            if !renderbuffers.contains(&renderbuffer) {
                return Err(ENOENT);
            }
            renderbuffers.to_mut().remove(&renderbuffer);
            detach_everywhere(framebuffers, fb::RENDERBUFFER, renderbuffer, out)?;
        }
        Command::RenderbufferStorage { renderbuffer, internalformat, width, height } => {
            if !renderbuffers.contains(&renderbuffer) {
                return Err(ENOENT);
            }
            let dim = 0..=kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
            let known = fb::renderbuffer_format_since(internalformat).is_some_and(|since| since <= version);
            if !known || !dim.contains(&width) || !dim.contains(&height) {
                return Err(EINVAL);
            }
        }
        // Stream version 24: 1 to MAX_SAMPLES samples of a format that is
        // not integer (`RenderbufferStorageMultisample::valid`).
        Command::RenderbufferStorageMultisample(r) => {
            if !renderbuffers.contains(&r.renderbuffer) {
                return Err(ENOENT);
            }
            let dim = 0..=kgpu_stream::limits::MAX_RENDERBUFFER_SIZE;
            if !r.valid() || !dim.contains(&r.width) || !dim.contains(&r.height) {
                return Err(EINVAL);
            }
        }
        // A blit and an invalidation name live framebuffer objects, or 0
        // for the bound surface (checked with the surface table).
        Command::BlitFramebuffer(b) => {
            for f in [b.read, b.draw] {
                if f != 0 {
                    live_framebuffer(framebuffers, f)?;
                }
            }
        }
        Command::InvalidateFramebuffer(kgpu_stream::InvalidateFramebuffer { framebuffer, .. })
        | Command::FramebufferTexels(kgpu_stream::FramebufferTexels { framebuffer, .. }) => {
            if framebuffer != 0 {
                live_framebuffer(framebuffers, framebuffer)?;
            }
        }
        Command::TextureDestroy { texture } => detach_everywhere(framebuffers, fb::TEXTURE, texture, out)?,
        Command::FramebufferCreate { framebuffer } => {
            if framebuffer == 0 {
                return Err(EINVAL);
            }
            if framebuffers.objects.contains_key(&framebuffer) {
                return Err(EEXIST);
            }
            if framebuffers.objects.len() == MAX_FRAMEBUFFERS_PER_CONTEXT {
                return Err(ENOSPC);
            }
            framebuffers.to_mut().objects.insert(framebuffer, [None; fb::ATTACHMENTS.len()]);
        }
        Command::FramebufferDestroy { framebuffer } => {
            live_framebuffer(framebuffers, framebuffer)?;
            let f = framebuffers.to_mut();
            f.objects.remove(&framebuffer);
            if f.bound == framebuffer {
                f.bound = 0;
            }
        }
        Command::FramebufferBind { framebuffer } => {
            if framebuffer != 0 {
                live_framebuffer(framebuffers, framebuffer)?;
            }
            if framebuffers.bound != framebuffer {
                framebuffers.to_mut().bound = framebuffer;
            }
        }
        Command::FramebufferAttach(a) => {
            live_framebuffer(framebuffers, a.framebuffer)?;
            let i = point(a.attachment)?;
            // GLES 2.0 attaches level 0 only (§4.4.3); stream version 24
            // any level of the texture's target (ES 3.0.6 §4.4.2.4).
            let level_ok = |target: u32| match version {
                ..=23 => a.level == 0,
                _ => tex::max_size(target, a.level).is_some(),
            };
            let attached = match a.kind {
                fb::NONE if a.name == 0 && a.target == 0 && a.level == 0 => None,
                fb::RENDERBUFFER if a.target == fb::RENDERBUFFER && a.level == 0 => {
                    if !renderbuffers.contains(&a.name) {
                        return Err(ENOENT);
                    }
                    Some(Point { kind: fb::RENDERBUFFER, name: a.name, target: fb::RENDERBUFFER, level: 0, layer: None })
                }
                fb::TEXTURE => {
                    let target = texture_target(textures, a.name)?;
                    if tex::face_target(a.target) != Some(target) || !level_ok(target) {
                        return Err(EINVAL);
                    }
                    Some(Point { kind: fb::TEXTURE, name: a.name, target: a.target, level: a.level, layer: None })
                }
                _ => return Err(EINVAL),
            };
            framebuffers.to_mut().objects.get_mut(&a.framebuffer).expect("checked above")[i] = attached;
        }
        // Stream version 24: a layer of a 3D or 2D array texture's level,
        // within the level's largest depth, or 0 to detach.
        Command::FramebufferAttachLayer(a) => {
            live_framebuffer(framebuffers, a.framebuffer)?;
            let i = point(a.attachment)?;
            let attached = if a.texture == 0 {
                if (a.level, a.layer) != (0, 0) {
                    return Err(EINVAL);
                }
                None
            } else {
                let target = texture_target(textures, a.texture)?;
                let depth = if is_volume(target) { tex::max_depth(target, a.level) } else { None };
                if !depth.is_some_and(|depth| (0..depth).contains(&a.layer)) {
                    return Err(EINVAL);
                }
                Some(Point { kind: fb::TEXTURE, name: a.texture, target, level: a.level, layer: Some(a.layer) })
            };
            framebuffers.to_mut().objects.get_mut(&a.framebuffer).expect("checked above")[i] = attached;
        }
        // Stream version 24: draw buffers select color attachments only in
        // their own place (ES 3.0.6 §4.2.1), so they are a mask; the read
        // buffer is a color attachment or none.
        Command::FramebufferBuffers { framebuffer, draw, read } => {
            live_framebuffer(framebuffers, framebuffer)?;
            let read_ok = read == fb::READ_NONE
                || (fb::COLOR_ATTACHMENT0..fb::COLOR_ATTACHMENT0 + fb::COLOR_ATTACHMENTS as u32).contains(&read);
            if draw & !fb::DRAW_MASK != 0 || !read_ok {
                return Err(EINVAL);
            }
        }
        _ => {}
    }
    Ok(())
}

/// A context's program names, and the program in use (0: none).
#[derive(Clone, Debug, Default)]
struct Programs {
    names: alloc::collections::BTreeSet<u32>,
    current: u32,
    /// The binding points each live program that captures transform
    /// feedback writes: 1 interleaved, else one a varying.
    captures: BTreeMap<u32, u32>,
}

/// Check one program command against the table and apply its effect on
/// it (module docs); the table is copied only when a command changes it.
///
/// `interface_bytes` counts the table bytes the stream's `ProgramCreate`
/// records have named so far, bounded by `prog::MAX_STREAM_INTERFACE_BYTES`:
/// each table is kept in executor memory until the stream has run.
fn apply_program(
    programs: &mut Cow<'_, Programs>,
    view: &SubmissionView<'_>,
    command: &Command,
    interface_bytes: &mut u64,
) -> Result<(), i32> {
    match *command {
        Command::ProgramCreate(p) => {
            for entry in [p.vertex, p.fragment, p.interface] {
                source_holds(view, entry, 0, 0)?;
            }
            let table = entry_len(view, p.interface)?;
            *interface_bytes = interface_bytes.saturating_add(table);
            // A program that captures varyings captures what its mode
            // allows (the decoder took only GL buffer modes).
            let captures = (p.varyings, p.mode) != (0, 0);
            if p.program == 0
                || (captures && !prog::feedback_ok(p.varyings, p.mode))
                || table > prog::MAX_INTERFACE_BYTES as u64
                || *interface_bytes > prog::MAX_STREAM_INTERFACE_BYTES as u64
            {
                return Err(EINVAL);
            }
            if programs.names.contains(&p.program) {
                return Err(EEXIST);
            }
            if programs.names.len() == MAX_PROGRAMS_PER_CONTEXT {
                return Err(ENOSPC);
            }
            programs.to_mut().names.insert(p.program);
            if captures {
                let points = if p.mode == prog::SEPARATE_ATTRIBS { p.varyings } else { 1 };
                programs.to_mut().captures.insert(p.program, points);
            }
        }
        Command::ProgramDestroy { program } => {
            if !programs.names.contains(&program) {
                return Err(ENOENT);
            }
            if programs.current == program {
                return Err(EBUSY);
            }
            programs.to_mut().names.remove(&program);
            programs.to_mut().captures.remove(&program);
        }
        Command::UniformData(u) => {
            if !programs.names.contains(&u.program) {
                return Err(ENOENT);
            }
        }
        // WebGL refuses a draw with no program in use; the guest driver
        // draws nothing then (GLES 2.0.25 §2.10.3: undefined, no error).
        Command::Draw { .. }
        | Command::DrawIndexed { .. }
        | Command::DrawInstanced { .. }
        | Command::DrawIndexedInstanced { .. } => {
            if programs.current == 0 {
                return Err(EINVAL);
            }
        }
        // A capture names a range for each binding point the program in
        // use writes, which WebGL 2 requires before it begins.
        Command::FeedbackDraw(f) => {
            if programs.captures.get(&programs.current) != Some(&(f.points() as u32)) {
                return Err(EINVAL);
            }
        }
        Command::ProgramUse { program } => {
            if program != 0 && !programs.names.contains(&program) {
                return Err(ENOENT);
            }
            if programs.current != program {
                programs.to_mut().current = program;
            }
        }
        _ => {}
    }
    Ok(())
}

/// What the backend holds for a live context.
#[derive(Clone, Debug)]
struct Live {
    surfaces: Surfaces,
    textures: Textures,
    buffers: Buffers,
    /// The buffers' twins, which execution (not planning) maintains.
    stores: Stores,
    renderbuffers: Renderbuffers,
    framebuffers: Framebuffers,
    programs: Programs,
    samplers: Samplers,
    /// Each live program's uniform locations and their types, from its
    /// interface table: what a `UniformData` may name.
    locations: Locations,
    /// The window surfaces, EGLImage siblings and each unit's 2D texture
    /// (stream version 17).
    bo_surfaces: BoSurfaces,
    siblings: Siblings,
    units: Units,
    /// Its image table and what its objects are to images (stream
    /// version 19, `images`).
    images: images::ContextImages,
    /// Its active occlusion queries, by `query::TARGETS` index (stream
    /// version 24), which execution (not planning) maintains.
    queries: ActiveQueries,
    /// The persistent bytes these tables are accounted at (Ruling F9).
    footprint: usize,
    /// The state a machine checkpoint carries that no table here holds.
    carried: carry::Carried,
}

/// One occlusion query a context has active, from its `QueryBegin` to its
/// `QueryEnd` (module docs): whether a segment already answered that a
/// sample passed, the ended segments not yet answered, oldest first, and
/// the segment the platform has active now, if any.
#[derive(Clone, Debug, Default)]
struct ActiveQuery {
    passed: bool,
    segments: Vec<u32>,
    open: Option<u32>,
}

/// A context's active occlusion queries, by `query::TARGETS` index.
type ActiveQueries = [Option<ActiveQuery>; query::TARGETS.len()];

/// An ended occlusion query whose result goes to guest memory at `dst`:
/// the OR of its segments' results (module docs), written before the
/// `Retired` of the batch whose submit ended it.
#[derive(Debug)]
struct PendingResult {
    context: u32,
    dst: ReadTarget,
    passed: bool,
    segments: Vec<u32>,
}

/// Which commands leave a context's open query segments open: those whose
/// backend work is a draw the queries count, or state no backend call
/// draws for. Every other command ends them first, since a backend may
/// draw internally (an image copy through a draw, depth and stencil texels
/// drawn into an image), and such a draw must count toward no query.
fn keeps_segments(command: &Command) -> bool {
    matches!(
        command,
        Command::Draw { .. }
            | Command::DrawIndexed { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
            | Command::FeedbackDraw(_)
            | Command::Viewport { .. }
            | Command::ClearColor { .. }
            | Command::Clear { .. }
            | Command::ClearBuffer(_)
            | Command::SetState(_)
            | Command::DrawState(_)
            | Command::TextureBind { .. }
            | Command::TextureBindBlack { .. }
            | Command::SamplerBind { .. }
            | Command::UniformData(_)
            | Command::UniformBufferBind { .. }
            | Command::AttribPointer(_)
            | Command::AttribIPointer(_)
            | Command::AttribEnable { .. }
            | Command::AttribCurrent { .. }
            | Command::AttribCurrentI { .. }
            | Command::AttribDivisor { .. }
            | Command::AttribDetach { .. }
            | Command::ProgramUse { .. }
            | Command::BufferCreate { .. }
            | Command::BufferData { .. }
            | Command::BufferSubData { .. }
            | Command::BufferCopy { .. }
            | Command::QueryBegin { .. }
            | Command::QueryEnd { .. }
    )
}

/// Check one query command against the context's active targets, as the
/// stream leaves them, and apply it: a `QueryBegin` names a target with no
/// active query, a `QueryEnd` one with an active query (`EINVAL`). The
/// guest driver raises OpenGL ES 3.0's errors for both (§2.14) and sends
/// neither then.
fn apply_query(active: &mut [bool; query::TARGETS.len()], command: &Command) -> Result<(), i32> {
    match *command {
        Command::QueryBegin { target } => {
            let i = query::index(target).ok_or(EINVAL)?;
            if core::mem::replace(&mut active[i], true) {
                return Err(EINVAL);
            }
        }
        Command::QueryEnd { target, .. } => {
            let i = query::index(target).ok_or(EINVAL)?;
            if !core::mem::replace(&mut active[i], false) {
                return Err(EINVAL);
            }
        }
        _ => {}
    }
    Ok(())
}

/// A program's uniform locations by program name (`Live::locations`).
type Locations = BTreeMap<u32, ProgramLocations>;

/// One program's uniform locations as a fixed 512-byte bitset (one bit per
/// `prog::MAX_UNIFORM_LOCATIONS`), and each named location's GL type, by
/// its rank among the set bits, as an index into `uni::TYPES`: at most
/// 4,608 bytes a program, whatever its table holds.
#[derive(Clone, Debug)]
struct ProgramLocations {
    bits: [u64; (prog::MAX_UNIFORM_LOCATIONS / 64) as usize],
    types: Vec<u8>,
}

impl ProgramLocations {
    /// From a parsed table, whose locations increase; `ENOMEM` without
    /// memory.
    fn from_table(table: &prog::Interface<'_>, uniforms: u32) -> Result<Self, i32> {
        let mut out = ProgramLocations { bits: [0; (prog::MAX_UNIFORM_LOCATIONS / 64) as usize], types: Vec::new() };
        out.types.try_reserve_exact(uniforms as usize).map_err(|_| ENOMEM)?;
        for (location, _, type_) in table.uniforms() {
            out.bits[(location / 64) as usize] |= 1 << (location % 64);
            let index = uni::TYPES.iter().position(|&(t, _)| t == type_).ok_or(EINVAL)?;
            out.types.push(index as u8);
        }
        Ok(out)
    }

    /// The GL type of `location`, if the table names it.
    fn type_of(&self, location: u32) -> Option<u32> {
        let (word, bit) = ((location / 64) as usize, location % 64);
        if self.bits.get(word)? & (1 << bit) == 0 {
            return None;
        }
        let below = self.bits[..word].iter().map(|w| w.count_ones()).sum::<u32>()
            + (self.bits[word] & ((1u64 << bit) - 1)).count_ones();
        Some(uni::TYPES[self.types[below as usize] as usize].0)
    }

    /// Each location with its GL type, in increasing order.
    fn each(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        (0..prog::MAX_UNIFORM_LOCATIONS).filter_map(|location| Some((location, self.type_of(location)?)))
    }

    /// Its accounted bytes (Ruling F9).
    fn bytes(&self) -> usize {
        core::mem::size_of::<Self>() + self.types.capacity() + TABLE_ENTRY_BYTES
    }
}

/// What a stream's program commands do to `Live::locations`, in stream
/// order: a create's locations, or `None` for a destroy.
type LocationChanges = Vec<(u32, Option<ProgramLocations>)>;

/// Ruling F9: the most bytes the executor's persistent tables may hold
/// across every context. The executor's memory (at most 256 MiB, with no
/// one allocation past 16 MiB: `COPY_CHUNK_BYTES`) also holds the shell's
/// transport buffers (about 6 MiB at most) and each stream's own work: a
/// stream's commands (bounded by `KGPU_MAX_STREAM`), its interface copies
/// (`prog::MAX_STREAM_INTERFACE_BYTES`), the copy-on-write clones of one
/// context's tables while it is planned (at most this ceiling again), a
/// staged uniform run (256 KiB) and a sub-copy's chunks
/// (`COPY_CHUNK_BYTES`). Those are bounded per stream and stay well within
/// the memory this ceiling leaves free, so their
/// allocations, including the `BTreeMap` inserts and `Cow::to_mut` clones
/// in planning, which have no fallible form, are kept within that
/// headroom rather than made fallible. A stream whose tables would pass
/// the ceiling faults only its own context, with `ENOMEM`: the guest
/// driver cannot predict it, so it reports a lost context.
pub const PERSISTENT_CEILING: usize = 8 << 20;

/// The accounted bytes of one table entry (a B-tree map entry, with the
/// node overhead amortized), and of a framebuffer object's, which holds
/// six attachment points.
const TABLE_ENTRY_BYTES: usize = 48;
const FRAMEBUFFER_ENTRY_BYTES: usize = 48 + 24 * fb::ATTACHMENTS.len();

/// The accounted bytes of a live context holding these tables: its entry,
/// each table entry (a buffer's twice: its size and its store record),
/// and each program's locations.
fn footprint(
    textures: &Textures,
    buffers: &Buffers,
    renderbuffers: &Renderbuffers,
    framebuffers: &Framebuffers,
    programs: &Programs,
    samplers: &Samplers,
    locations: &Locations,
) -> usize {
    core::mem::size_of::<State>()
        + TABLE_ENTRY_BYTES
        + TABLE_ENTRY_BYTES
            * (textures.len() + 2 * buffers.len() + renderbuffers.len() + programs.names.len() + samplers.len()
                + programs.captures.len())
        + FRAMEBUFFER_ENTRY_BYTES * framebuffers.objects.len()
        + locations.values().map(ProgramLocations::bytes).sum::<usize>()
}

/// Checks that every location of each `UniformData` is in its program's
/// interface table (`tables` are the stream's `ProgramCreate` tables, in
/// order, which `read_interfaces` has parsed), and returns what the
/// stream's program commands do to `live`. `EINVAL` for a location the
/// table does not hold.
fn check_uniforms(commands: &[Command], tables: &[Vec<u8>], live: &Locations) -> Result<LocationChanges, i32> {
    let mut changes: LocationChanges = Vec::new();
    let mut tables = tables.iter();
    for command in commands {
        match *command {
            Command::ProgramCreate(p) => {
                let table = tables.next().ok_or(EPROTO)?;
                let table =
                    prog::Interface::parse(table, p.attributes, p.uniforms, p.varyings, p.blocks).ok_or(EINVAL)?;
                let locations = ProgramLocations::from_table(&table, p.uniforms)?;
                changes.try_reserve(1).map_err(|_| ENOMEM)?;
                changes.push((p.program, Some(locations)));
            }
            Command::ProgramDestroy { program } => {
                changes.try_reserve(1).map_err(|_| ENOMEM)?;
                changes.push((program, None));
            }
            Command::UniformData(u) => {
                let locations = match changes.iter().rev().find(|(p, _)| *p == u.program) {
                    Some((_, locations)) => locations.as_ref(),
                    None => live.get(&u.program),
                };
                // `apply_program` found the program live, so it has a table.
                let locations = locations.ok_or(EPROTO)?;
                // `check` bounded the run below MAX_UNIFORM_LOCATIONS. Each
                // location of the run is in the table with the upload's
                // type: WebGL would refuse another type with an error that
                // stays pending in the GL context all kgpu contexts share.
                if (u.location..u.location + u.count).any(|l| locations.type_of(l) != Some(u.type_)) {
                    return Err(EINVAL);
                }
            }
            _ => {}
        }
    }
    Ok(changes)
}

#[derive(Clone, Debug)]
enum State {
    /// The backend holds the context, the surfaces, the textures and the
    /// buffers in its tables.
    Live(Live),
    /// Faulted, or creation failed: the backend holds nothing for it, and
    /// every record fails until the kernel's destroy removes the entry.
    Lost,
}

/// What a run's work belongs to (ruling G4): one context, or the device
/// itself (review I1: fences now, BO storage and the presenter in later
/// tasks), which no context may be charged for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunOwner {
    Context(u32),
    Device,
}

/// The work issued since the last check, all of one owner: what a failed
/// check is attributed to. Commands are indices into each submit's planned
/// command list (the stream's records, with the detaches the executor adds
/// before a destroy).
#[derive(Clone, Copy, Debug)]
struct Run {
    owner: RunOwner,
    first_seqno: u64,
    last_seqno: u64,
    first_command: usize,
    last_command: usize,
}

/// The version of the executor's interface to its shell: the `ge_*`
/// exports' signatures and meanings and the `gl` and `shell` imports'. The
/// kernel-executor protocol (`KGPU_PROTOCOL_VERSION`, `ge_version`) can
/// stay the same while this changes, so the shell checks both at its
/// handshake and a stale executor fails naming the mismatch rather than
/// misreading an argument (Task 2 review M4). The shell's own value is
/// `GE_INTERFACE_VERSION` in `host/src/kgpu/gpu-worker.ts`, which
/// `build-wasm.sh` checks against the built module.
///
/// 6: `surface_bo`, `surface_color`, `zero_bo`, `texture_from_bo` and
/// `renderbuffer_from_bo` (slice 5 Task 7, BO surfaces, siblings and zero
/// on fault).
///
/// 5: `bo_create` and `bo_destroy` (slice 5 Task 6, kgpu BOs).
///
/// 1: protocol 2's fences (slice 5 Task 1). 2: readbacks named by
/// `ReadTarget` (Task 2). 3: one error check per run: `get_error`,
/// `release_bindings`, `run_checked` and `diag`, and `ge_handle`'s output
/// capacity (Task 3). 4: `ge_handle` writes every completion a record
/// decided, up to its capacity, and answers `-EFAULT` rather than drop
/// one (Task 3 review M7).
/// 7: display records answer nothing from `ge_handle`, and `ge_vblank`
/// answers the `Vblank` completion that covers them (Task 8a).
/// 8: `ge_clock`, whether the shell's vblank clock must run (Task 8a
/// review M4).
/// 9: the presenter (Task 8b): `ge_vblank` takes the display size and
/// whether the sink is ready; imports `scanout_upload`, `cursor_upload`,
/// `gamma_upload` and `present`.
/// 10: stream version 18 (Task 9): `create_surface` takes whether the
/// surface is RGB8, `texture_blit_sub` whether the copy is flipped, and
/// `surface_color` takes `SURFACE_COLOR_NONE` to detach.
/// 11: stream version 19 (Task 12): `image_create`, `image_destroy`,
/// `texture_from_image`, `renderbuffer_from_image`, `texture_orphan` and
/// `texture_keep`, EGLImages of GL objects.
/// 12: stream version 21 (slice 6, half-float images): `read_pixels` takes
/// the read's type (`tex::UNSIGNED_BYTE` or `tex::FLOAT`), and the
/// `extension` import enables a WebGL 2 extension by name and answers
/// whether the renderer has it (`REQUIRED_EXTENSIONS`).
/// 13: stream version 23 (slice 6 Task 8, red, red-green and half-float
/// EGLImages): `texture_keep` takes the internal format, and its format
/// and type are WebGL 2's, as `texture_image`'s are.
/// 14: regression replays (slice 7 Task 11, ruling J8): `ge_capture`,
/// `ge_replay_feed`, `ge_replay_finish` and `ge_replay_message`; imports `capture_write`,
/// `capture_copy`, `replay_backing` and `replay_poke` (`replay.rs`).
/// 15: stream version 24, OpenGL ES 3.0: `create_program_es3`,
/// `uniform_buffer`, 3D and array texture uploads and copies, immutable
/// storage, sampler objects, framebuffer layers, draw buffers, blits,
/// multisampled renderbuffers, transform feedback and occlusion queries
/// (`build-wasm.sh` lists every import).
/// 16: the executor finds the records in the forwarded bytes (`ge_submissions`,
/// `ge_next`), and decides when the display has a vblank (`ge_clock`, `ge_frame`,
/// `ge_timer`).
/// 17: the renderer is in the executor (`webgl`): the imports are WebGL 2's own
/// calls (`gl`) and a few host services (`shell`), and `ge_open` says there is
/// a WebGL 2 context.
/// 18: a machine checkpoint carries the contents of the BOs (`snapshot`):
/// `ge_snapshot` and `ge_restore`, `readPixelsToSnapshot`, uploads from the
/// shell's snapshot bytes, and the shell's `snapshotRelease`.
/// 19: a machine checkpoint carries contexts (`carry`): the shell's
/// `snapshotKeep` and `snapshotSource`, and an index with streams.
/// 20: a checkpoint carries the stores of a context's buffers:
/// `getBufferSubDataToSnapshot`.
/// 21: a checkpoint carries the programs of a context:
/// `getShaderSourceToSnapshot` and `getUniform`, and no `detachShader`.
/// 22: a checkpoint carries the textures of half floats of a context:
/// `readPixelsHere` reads floats into aligned bytes.
pub const GE_INTERFACE_VERSION: u32 = 22;

/// The bytes of the largest submission record that names a stream of a
/// checkpoint (`carry`): its header, one stream extent, and
/// `KGPU_MAX_BUFFERS` entries of one extent each.
const RESTORE_RECORD_BYTES: usize = wasm_posix_shared::kgpu::SUBMISSION_HEADER_SIZE
    + wasm_posix_shared::kgpu::EXTENT_SIZE
    + wasm_posix_shared::kgpu::KGPU_MAX_BUFFERS as usize
        * (wasm_posix_shared::kgpu::BUFFER_HEADER_SIZE + wasm_posix_shared::kgpu::EXTENT_SIZE);

/// The oldest interface whose replays (`replay`) still run. A replay holds calls of
/// `Executor`, so only a change to what those mean raises this. 16 changed how the
/// shell hands over records, not the calls they become.
pub const REPLAY_MIN_INTERFACE: u32 = 15;

/// The oldest kernel-executor protocol whose replays still run. A replay
/// holds records of the kernel, so only a change to what a record means
/// raises this. 3 added a record kind, and changed no record of 2.
pub const REPLAY_MIN_PROTOCOL: u32 = 2;

/// A texture image description (a pair, `type_` nonzero) in WebGL 2's
/// spelling: the internal format to give it, and the format and type it is
/// stored and uploaded as (`tex::internal_format`,
/// `tex::executor_format`, `tex::webgl_type`).
fn webgl_image(desc: &kgpu_stream::ImageDesc) -> (u32, kgpu_stream::ImageDesc) {
    let format = tex::executor_format(desc.format, desc.type_);
    let internalformat = tex::internal_format(format, desc.type_);
    (internalformat, kgpu_stream::ImageDesc { format, type_: tex::webgl_type(desc.type_), ..*desc })
}

/// The one CRTC display records name (the kernel's `dri::kms::CRTC_ID`).
pub const DISPLAY_CRTC: u32 = 1;

/// Encode `done` into `out`, whole completions from the start; the bytes
/// written, or `None` (writing nothing) if they do not all fit: a dropped
/// completion would hang its waiter (Task 3 review M7).
pub fn encode_completions(out: &mut [u8], done: &[Completion]) -> Option<usize> {
    let len = done.len().checked_mul(wasm_posix_shared::kgpu::COMPLETION_SIZE)?;
    let out = out.get_mut(..len)?;
    for (bytes, completion) in out.chunks_exact_mut(wasm_posix_shared::kgpu::COMPLETION_SIZE).zip(done) {
        wasm_posix_shared::kgpu::encode_completion(bytes, completion).ok()?;
    }
    Some(len)
}

/// What `ge_handle`, `ge_flush` and `ge_poll` answer once a device run has
/// failed (`Executor::device_faulted`): the shell then reports the worker
/// failed, and the kernel resets the device.
pub const GE_DEVICE_FAULT: u32 = u32::MAX;

/// One flushed batch waiting for its fence: each context's highest seqno
/// run in it, in the order the contexts first ran.
struct Fenced {
    fence: u32,
    retire: Vec<(u32, u64)>,
    /// The occlusion query results the batch's submits ended, posted
    /// before its `Retired` answers.
    results: Vec<PendingResult>,
}

/// A kgpu BO's device storage, as the executor's device table holds it
/// (slice 5 ruling G9). It belongs to no context: the kernel names it in
/// a submission's buffer table when the submission may use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bo {
    pub width: u32,
    pub height: u32,
    /// RGB8 storage (`XRGB8888`, `XBGR8888`): sampling reads alpha 1.
    pub rgb_only: bool,
    /// The backend holds its storage. False when the renderer refused the
    /// allocation for memory, or the device table had reached the
    /// persistent ceiling: a submission listing it then faults its own
    /// context with `ENOMEM` (`bo_record`).
    pub stored: bool,
}

/// The accounted bytes of one device BO entry (Ruling F9, Task 6 review
/// M3). The kernel's BO budget bounds how many exist
/// (`runtime_core::dri::bo::kgpu_accounted_bytes`: at most 65,536, so
/// about 3 MiB of the ceiling).
const BO_ENTRY_BYTES: usize = TABLE_ENTRY_BYTES;

/// A display source as the executor's device CRTC holds it (slice 5 Task
/// 8a): a kgpu BO by name, or a CPU BO's bytes as the extents of the group
/// backing the GPU worker reads (none: it shows black).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scanout {
    Kgpu(u32),
    Cpu { fourcc: u32, pitch: u32, offset: u32, extents: Vec<Extent> },
}

/// The cursor plane as the device CRTC holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub image: Scanout,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub hot_x: i32,
    pub hot_y: i32,
}

/// The device CRTC: what the display records applied so far say it shows
/// (slice 5 Task 8a). The presenter (Task 8b) draws from it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Display {
    /// What the primary plane scans out; `None` while the CRTC is dark.
    pub scanout: Option<Scanout>,
    /// The framebuffer viewport (x, y, w, h) and the mode (w, h).
    pub src: [u32; 4],
    pub mode: [u32; 2],
    /// The color stage's LUT: 256 red entries, then green, then blue.
    pub gamma: Option<Vec<u16>>,
    pub cursor: Option<Cursor>,
    /// Whether the kernel needs vblanks (`DisplayOp::Clock`).
    pub clock: bool,
}

/// One display record received and not yet applied: its op, with the
/// source its buffer names resolved.
struct PendingDisplay {
    seq: u64,
    op: DisplayOp,
    source: Option<Scanout>,
}

pub struct Executor<B: Backend> {
    backend: B,
    contexts: BTreeMap<u32, State>,
    /// The submits run since the last `flush`.
    open: Vec<(u32, u64)>,
    /// Flushed batches whose fences have not signaled, oldest first.
    fenced: VecDeque<Fenced>,
    /// Answers `poll` has decided and not handed out yet.
    ready: VecDeque<Completion>,
    /// The last backend work the executor issued was a synchronous readback
    /// (G3). Every path that issues backend work clears it first: each
    /// command of `execute`, context create and destroy, and a fault's
    /// deletion of the context's objects (`issued`). A later path that
    /// issues backend work outside these (device runs, BO storage, the
    /// presenter) must call `issued` too, or work after a read would
    /// retire unfenced.
    ends_in_read: bool,
    /// The run since the last check (ruling G4).
    run: Option<Run>,
    /// Answers decided while ending a run inside `handle_record` (a
    /// context whose run failed its check), handed out before that
    /// record's own answer (`take_immediate`).
    immediate: Vec<Completion>,
    /// A device run failed its check (review I1): every entry point now
    /// answers `GE_DEVICE_FAULT` in the shell.
    device_fault: bool,
    /// The renderer has been found to meet `REQUIRED_LIMITS`.
    limits_met: bool,
    /// The renderer's shortfall has been said once (`check_limits`).
    limits_reported: bool,
    /// The renderer has been found to meet `REQUIRED_LIMITS_ES3`, and
    /// its shortfall has been said once (`check_es3_limits`).
    es3_limits_met: bool,
    es3_limits_reported: bool,
    /// The bytes every live context's tables are accounted at (Ruling F9).
    persistent: usize,
    /// `PERSISTENT_CEILING`, lower in tests.
    ceiling: usize,
    /// Every kgpu BO the kernel has created and not destroyed (ruling G9).
    bos: BTreeMap<u32, Bo>,
    /// The device CRTC (Task 8a), the display records received since the
    /// last vblank, the last display sequence received and the highest one
    /// a vblank applied.
    display: Display,
    display_pending: Vec<PendingDisplay>,
    display_seq: u64,
    display_applied: u64,
    /// The device storage the stored BOs and the windows' depth and
    /// stencil buffers take, at `kgpu_accounted_bytes` (Task 7 review M5).
    device_bytes: u64,
    /// The windows' depth and stencil storage the backend holds, by (anchor
    /// BO, depth bits, stencil bits), each at its accounted bytes; freed
    /// with the anchor.
    window_depth: BTreeMap<WindowStorageKey, u64>,
    /// The BOs the current run's submissions list WRITE (ruling G4): what
    /// zero on fault clears (slice 5 Task 7) before another reader can see
    /// what a faulted run wrote. Cleared when a run ends.
    run_write_bos: Vec<u32>,
    /// The submit being run detached a window's frame
    /// (`SurfaceColor NONE`): a swap handed that frame over, so the run
    /// ends after the submit (Task 9 review M1).
    handed_over: bool,
    /// When the presenter draws, and what it uploaded (Task 8b).
    presenter: presenter::Presenter,
    /// The device images of GL objects by key (stream version 19,
    /// `images`), the offers between contexts, and the next key to try.
    gl_images: BTreeMap<u32, images::GlImage>,
    offers: Vec<images::Offer>,
    next_image_key: u32,
    /// Capturing for a regression replay (slice 7 J8, `replay.rs`):
    /// test-only, off unless the shell starts it.
    capturing: bool,
    /// The context whose occlusion query segments the platform may have
    /// active: only the current run's context, since every run ends them
    /// (module docs).
    segments_open: Option<u32>,
    /// The occlusion query results the submits run since the last `flush`
    /// ended; a flush hands them to its batch.
    results: Vec<PendingResult>,
    /// Every segment id named and not yet deleted, and the next to try.
    segment_ids: BTreeSet<u32>,
    next_segment: u32,
    /// What the checkpoint this machine was restored from carries of the
    /// device (`restore`), until the kernel's replay has created its BOs
    /// and named its contexts.
    kept: Option<snapshot::Kept>,
    /// Each context fault's `run_write_bos`, for tests.
    #[cfg(test)]
    pub(crate) faulted_write_bos: Vec<(u32, Vec<u32>)>,
}

impl<B: Backend> Executor<B> {
    pub const fn new(backend: B) -> Self {
        Executor {
            backend,
            contexts: BTreeMap::new(),
            open: Vec::new(),
            fenced: VecDeque::new(),
            ready: VecDeque::new(),
            ends_in_read: false,
            run: None,
            immediate: Vec::new(),
            device_fault: false,
            limits_met: false,
            limits_reported: false,
            es3_limits_met: false,
            es3_limits_reported: false,
            persistent: 0,
            ceiling: PERSISTENT_CEILING,
            bos: BTreeMap::new(),
            display: Display { scanout: None, src: [0; 4], mode: [0; 2], gamma: None, cursor: None, clock: false },
            display_pending: Vec::new(),
            display_seq: 0,
            display_applied: 0,
            device_bytes: 0,
            window_depth: BTreeMap::new(),
            run_write_bos: Vec::new(),
            handed_over: false,
            kept: None,
            presenter: presenter::Presenter { dirty: false, gamma_dirty: false, display: [0, 0], frames: 0 },
            gl_images: BTreeMap::new(),
            offers: Vec::new(),
            next_image_key: 1,
            capturing: false,
            segments_open: None,
            results: Vec::new(),
            segment_ids: BTreeSet::new(),
            next_segment: 1,
            #[cfg(test)]
            faulted_write_bos: Vec::new(),
        }
    }

    /// The device BO table (ruling G9).
    pub fn bos(&self) -> &BTreeMap<u32, Bo> {
        &self.bos
    }

    /// The device CRTC state the applied display records left (Task 8a).
    pub fn display(&self) -> &Display {
        &self.display
    }

    /// A display record (slice 5 Task 8a): kept, unanswered, until the
    /// next vblank applies it (`vblank`, whose completion covers it). The
    /// kernel sends one per KMS effect, in display-sequence order, naming
    /// the CRTC and its buffer by its record's table: a kgpu BO the device
    /// holds, or a CPU BO's READ extents. A record the kernel could not
    /// have sent means the two sides disagree about the device, which
    /// faults it.
    fn display_record(&mut self, view: &SubmissionView<'_>, stream: &[u8]) {
        let h = view.header;
        let op = DisplayOp::decode(view.payload());
        let fault = |exec: &mut Self, why: &str| {
            exec.backend.diag(&alloc::format!("kgpu: display record {}: {why}", h.seqno));
            exec.device_fault = true;
        };
        let Some(op) = op.filter(|_| h.context == 0 && stream.is_empty()) else {
            return fault(self, "malformed");
        };
        if h.seqno <= self.display_seq {
            return fault(self, "out of display-sequence order");
        }
        if op.crtc() != DISPLAY_CRTC {
            return fault(self, "names a CRTC the device does not have");
        }
        // The kind a buffer entry must have: a scanout says it; a cursor
        // may be either (a GBM cursor rendered with GL is a kgpu BO, as
        // wlroots makes one), so its entry's `KGPU_ACCESS_BO` decides
        // (Task 8a review C1).
        let buffer = match op {
            DisplayOp::Scanout { source: ScanoutSource::Kgpu { buffer }, .. } => Some((buffer, Some(true))),
            DisplayOp::Scanout { source: ScanoutSource::Cpu { buffer, .. }, .. } => {
                (buffer != DISPLAY_BUFFER_NONE).then_some((buffer, Some(false)))
            }
            DisplayOp::Cursor { buffer, .. } => (buffer != DISPLAY_BUFFER_NONE).then_some((buffer, None)),
            _ => None,
        };
        let source = match buffer {
            None if view.buffer_count() == 0 => match op {
                DisplayOp::Scanout { source: ScanoutSource::Cpu { fourcc, pitch, offset, .. }, .. } => {
                    Some(Scanout::Cpu { fourcc, pitch, offset, extents: Vec::new() })
                }
                _ => None,
            },
            Some((index, kgpu)) if view.buffer_count() == 1 && index == 0 => {
                let entry = view.buffer(0).expect("one buffer");
                let is_bo = entry.access & KGPU_ACCESS_BO != 0;
                if entry.access & KGPU_ACCESS_READ == 0 || kgpu.is_some_and(|kgpu| is_bo != kgpu) {
                    return fault(self, "its buffer is not a READ entry of its kind");
                }
                if is_bo {
                    if !self.bos.contains_key(&entry.bo) {
                        return fault(self, "names a BO the device does not hold");
                    }
                    Some(Scanout::Kgpu(entry.bo))
                } else {
                    let extents: Vec<Extent> = (0..entry.extent_count()).filter_map(|i| entry.extent(i)).collect();
                    let (fourcc, pitch, offset) = match op {
                        DisplayOp::Scanout { source: ScanoutSource::Cpu { fourcc, pitch, offset, .. }, .. } => (fourcc, pitch, offset),
                        _ => (0, 0, 0),
                    };
                    Some(Scanout::Cpu { fourcc, pitch, offset, extents })
                }
            }
            _ => return fault(self, "its buffer table does not match its op"),
        };
        self.display_seq = h.seqno;
        self.display_pending.push(PendingDisplay { seq: h.seqno, op, source });
    }

    /// One vblank of the GPU worker's clock at `time_us` (slice 5 Task 8a):
    /// apply the display records received since the last one, in ring
    /// order, to the device CRTC, and answer the `Vblank` completion that
    /// covers them, with the highest display sequence applied (0 before
    /// the first record). The kernel latches flips from it.
    ///
    /// Then the presenter (Task 8b, `presenter.rs`) draws a frame if the
    /// screen changed and the sink is ready (`sink_ready`: the shell's
    /// last frame was acknowledged), at `display` (w, h; 0 means the mode's
    /// size, the display size `KgpuHost` reported otherwise).
    pub fn vblank(&mut self, time_us: u64, display: [u32; 2], sink_ready: bool) -> Completion {
        for pending in core::mem::take(&mut self.display_pending) {
            self.display_applied = pending.seq;
            match pending.op {
                DisplayOp::Scanout { src, mode, .. } => {
                    self.display.scanout = pending.source;
                    self.display.src = src;
                    self.display.mode = mode;
                    self.presenter.dirty = true;
                }
                DisplayOp::Dark { .. } => {
                    self.display.scanout = None;
                    self.presenter.dirty = true;
                }
                DisplayOp::Gamma { lut, .. } => {
                    self.display.gamma = lut.map(|lut| lut.to_vec());
                    self.presenter.dirty = true;
                    self.presenter.gamma_dirty = true;
                }
                DisplayOp::Cursor { width, height, x, y, hot_x, hot_y, .. } => {
                    self.display.cursor = pending.source.map(|image| Cursor { image, width, height, x, y, hot_x, hot_y });
                    self.presenter.dirty = true;
                }
                DisplayOp::Clock { on, .. } => self.display.clock = on,
            }
        }
        let drawn = self.presenter.frames;
        self.present_frame(display, sink_ready);
        if self.capturing {
            self.capture_record(&replay::ReplayRecord::Vblank { time_us, display, sink_ready });
            if self.presenter.frames != drawn {
                self.capture_record(&replay::ReplayRecord::Present { frame: self.presenter.frames });
            }
        }
        Completion {
            kind: CompletionKind::Vblank,
            context: DISPLAY_CRTC,
            seqno: self.display_applied,
            status: 0,
            aux: 0,
            time_us,
        }
    }

    /// Whether the shell's vblank clock must run (Task 8a review M4): while
    /// the kernel says it needs vblanks (`DisplayOp::Clock`, decided from
    /// the CRTC being lit or a commit pending), or a received display
    /// record still waits for the vblank that applies it. Otherwise a
    /// display machine with a dark CRTC (a GL-only program) pays nothing
    /// per frame.
    pub fn clock_wanted(&self) -> bool {
        self.display.clock || !self.display_pending.is_empty()
    }

    /// Frames the presenter has drawn (Task 8b).
    pub fn frames_presented(&self) -> u64 {
        self.presenter.frames
    }

    /// The bytes every live context's tables are accounted at (Ruling F9).
    pub fn persistent_bytes(&self) -> usize {
        self.persistent
    }

    /// Lowers the persistent ceiling, so tests can reach it.
    #[cfg(test)]
    pub(crate) fn set_ceiling(&mut self, ceiling: usize) {
        self.ceiling = ceiling;
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// A device run failed its check: the device must be reset.
    pub fn device_faulted(&self) -> bool {
        self.device_fault
    }

    /// The answers decided before the last record's own: a context whose
    /// run failed the check that the record's owner change made.
    pub fn take_immediate(&mut self) -> Vec<Completion> {
        core::mem::take(&mut self.immediate)
    }

    /// Make `owner` the owner of the current run (ruling G4): a run of
    /// another owner first ends with its check. `seqno` is the record the
    /// work comes from (0 for device work).
    fn begin(&mut self, owner: RunOwner, seqno: u64) {
        match &mut self.run {
            Some(run) if run.owner == owner => {
                // A run that began at a control record (seqno 0) starts
                // at its first submit (Task 3 review M6).
                if run.first_seqno == 0 {
                    run.first_seqno = seqno;
                }
                run.last_seqno = seqno;
                run.last_command = 0;
                return;
            }
            Some(_) => self.end_run(),
            None => {}
        }
        self.run = Some(Run { owner, first_seqno: seqno, last_seqno: seqno, first_command: 0, last_command: 0 });
    }

    /// The run has reached command `index` of its current submit.
    fn at_command(&mut self, index: usize) {
        if let Some(run) = &mut self.run {
            run.last_command = index;
        }
    }

    /// End the current run with its one check (ruling G4). A context run
    /// then releases every binding the backend caches (review C1) and has
    /// its readbacks posted, or dropped and its context faulted; a device
    /// run that fails faults the device (review I1).
    fn end_run(&mut self) {
        let Some(run) = self.run else { return };
        // The run's query segments end inside it, so a refusal of the end
        // is the run's, and no other owner's draw is counted.
        self.close_segments();
        let status = self.check();
        // What the run wrote may be on screen (Task 8b); a faulted run's
        // writes are zeroed, which changes them too.
        if !self.run_write_bos.is_empty() {
            let written = core::mem::take(&mut self.run_write_bos);
            self.note_display_writes(&written);
            self.run_write_bos = written;
        }
        if status != 0 {
            self.refusal_diag(status);
        }
        self.run = None;
        match run.owner {
            RunOwner::Context(context) => {
                self.backend.release_bindings();
                self.backend.run_checked(status == 0);
                if status != 0 && matches!(self.contexts.get(&context), Some(State::Live(_))) {
                    let done = self.fault_run(context, run, run.last_seqno, status);
                    self.immediate.push(done);
                }
            }
            RunOwner::Device => self.device_checked(status),
        }
        self.run_write_bos.clear();
    }

    /// The backend's check (`drain_errors`). A renderer that leaves more
    /// than `MAX_ERROR_FLAGS` flags is broken (Task 3 review M4): that
    /// faults the device, never the run's context, and the run answers
    /// `EIO` so nothing it produced is posted before the device resets.
    fn check(&mut self) -> i32 {
        match self.backend.check() {
            backend::CHECK_TOO_MANY_FLAGS => {
                self.backend.diag("kgpu: the renderer left more error flags than one check drains");
                self.device_fault = true;
                EIO
            }
            status => status,
        }
    }

    /// A device run's check answered `status`: anything but 0 faults the
    /// device, unless the renderer is lost (every context then faults
    /// with `EIO` on its own path).
    fn device_checked(&mut self, status: i32) {
        if status != 0 && !self.backend.is_lost() {
            self.backend.diag(&alloc::format!("kgpu: device work refused a call: {}", errno_name(status)));
            self.device_fault = true;
        }
    }

    /// Run `work` as a device run (review I1): the context run before it
    /// ends with its check, and the device run ends with its own.
    fn device_run<T>(&mut self, work: impl FnOnce(&mut Self) -> T) -> T {
        self.begin(RunOwner::Device, 0);
        let out = work(self);
        self.end_run();
        out
    }

    /// A device run issued by a test: device work other than the
    /// presenter's (BO storage, zeroing, fences), driven directly.
    #[cfg(test)]
    pub(crate) fn device_work<T>(&mut self, work: impl FnOnce(&mut B) -> T) -> T {
        self.device_run(|exec| work(&mut exec.backend))
    }

    /// A check the executor branches on (ruling G4: the blit probe,
    /// program creation, reads), inside the current context run. A failure
    /// is the run's refusal, reported with the run's range.
    fn branch_check(&mut self) -> Result<(), i32> {
        match self.check() {
            0 => Ok(()),
            status => {
                self.refusal_diag(status);
                Err(status)
            }
        }
    }

    /// The diagnostic for a context run whose check failed.
    fn refusal_diag(&mut self, status: i32) {
        let Some(Run { owner: RunOwner::Context(context), first_seqno, last_seqno, first_command, last_command }) =
            self.run
        else {
            return;
        };
        self.backend.diag(&alloc::format!(
            "kgpu: context {context} refused a call in seqno {first_seqno}..{last_seqno}, \
             commands {first_command}..{last_command}: {}",
            errno_name(status)
        ));
    }

    /// The current record of `context` failed with `status`: drain what
    /// its run left pending (a refusal found there is the earlier failure,
    /// and its status wins), drop the run's readbacks, release the
    /// bindings, and fault the context.
    fn fail(&mut self, context: u32, seqno: u64, status: i32) -> Completion {
        self.fail_with(context, seqno, status, None)
    }

    /// `fail`, with the diagnostic `line` that names `status`'s cause. It
    /// is said only when the context faults with `status`: if its open run
    /// already holds a WebGL refusal, the fault reports that one, and so
    /// does the one diagnostic.
    fn fail_with(&mut self, context: u32, seqno: u64, status: i32, line: Option<alloc::string::String>) -> Completion {
        let Some(run) = self.run.filter(|run| run.owner == RunOwner::Context(context)) else {
            if let Some(line) = line {
                self.backend.diag(&line);
            }
            self.end_run();
            return self.fault(context, seqno, status);
        };
        self.close_segments();
        let check = self.check();
        if check != 0 {
            self.refusal_diag(check);
        } else if let Some(line) = line {
            self.backend.diag(&line);
        }
        self.run = None;
        self.backend.release_bindings();
        self.backend.run_checked(false);
        self.fault_run(context, run, seqno, if check != 0 { check } else { status })
    }

    /// Fault `context` for its run, which failed with `status`.
    ///
    /// Hook (slice 5 Tasks 6-7): this is where the BOs the run wrote are
    /// zeroed, before the fault is reported, so no faulted run's output
    /// reaches another reader. Every context fault that follows backend
    /// work comes through here: a failed end-of-run check (`end_run`) and
    /// a failure inside a record (`fail`).
    fn fault_run(&mut self, context: u32, run: Run, seqno: u64, status: i32) -> Completion {
        let _written_by = run;
        let write_bos = core::mem::take(&mut self.run_write_bos);
        if !write_bos.is_empty() {
            // Zero on fault (ruling G4): in a device run, before anything
            // else runs (another context's record, the presenter, a
            // readback post), so nothing the faulted run wrote into a BO
            // another reader shares is ever seen. Contents after a fault
            // are undefined, as after a Linux GPU reset; zero is chosen.
            let zeroed = self.device_run(|exec| {
                exec.issued();
                let mut result = Ok(());
                for &bo in &write_bos {
                    if exec.bos.get(&bo).is_some_and(|b| b.stored) {
                        result = result.and(exec.backend.zero_bo(bo));
                    }
                }
                result
            });
            if let Err(status) = zeroed {
                self.backend.diag(&alloc::format!(
                    "kgpu: zeroing the BOs context {context}'s faulted run wrote failed: {}",
                    errno_name(status)
                ));
                self.device_fault = true;
            }
        }
        #[cfg(test)]
        self.faulted_write_bos.push((context, write_bos));
        self.fault(context, seqno, status)
    }

    /// A device record (`BoCreate`, `BoDestroy`; slice 5 ruling G9). It
    /// runs as a device run (review I1) and, as a control record, answers
    /// at once (ruling G3): a `Retired` of context 0 and seqno 0, which
    /// names no submission, so the kernel changes nothing for it. A failure
    /// faults the device, never a context, and answers nothing: the shell
    /// stops at the device fault. A record the kernel could not have sent (a malformed
    /// payload, a header naming a context, a second create of one id, a
    /// destroy of an unknown one) means the two sides disagree about the
    /// device, which faults it too.
    fn bo_record(&mut self, view: &SubmissionView<'_>, stream: &[u8]) -> Option<Completion> {
        let h = view.header;
        let well_formed = h.context == 0 && h.seqno == 0 && stream.is_empty() && view.buffer_count() == 0;
        let outcome = match h.kind {
            SubmissionKind::BoCreate => match BoCreatePayload::decode(view.payload()) {
                // The kernel refuses a BO past MAX_SURFACE_DIM (Task 6
                // review C1), so one here disagrees with it; it never
                // reaches the renderer.
                Some(p) if well_formed
                    && !((1..=MAX_SURFACE_DIM).contains(&p.width) && (1..=MAX_SURFACE_DIM).contains(&p.height)) =>
                {
                    Err(alloc::format!("kgpu: BoCreate of BO {} at {}x{}, past the kernel's bound", p.bo, p.width, p.height))
                }
                Some(p) if well_formed && !self.bos.contains_key(&p.bo) => {
                    let rgb_only = kgpu_bo_rgb_only(p.fourcc).unwrap_or(false);
                    let stored = self.bo_storage(p.bo, p.width, p.height, rgb_only);
                    match stored {
                        Ok(stored) => {
                            self.persistent += BO_ENTRY_BYTES;
                            if stored {
                                self.device_bytes += kgpu_accounted_bytes(p.width, p.height);
                            }
                            let bo = Bo { width: p.width, height: p.height, rgb_only, stored };
                            self.bos.insert(p.bo, bo);
                            self.bo_contents(p.bo, bo);
                            Ok(())
                        }
                        Err(status) => Err(alloc::format!(
                            "kgpu: device storage for BO {} ({}x{}) failed: {}",
                            p.bo,
                            p.width,
                            p.height,
                            errno_name(status)
                        )),
                    }
                }
                Some(p) if well_formed => Err(alloc::format!("kgpu: BoCreate of BO {}, which exists", p.bo)),
                _ => Err(alloc::format!("kgpu: malformed BoCreate record")),
            },
            _ => match BoDestroyPayload::decode(view.payload()) {
                Some(p) if well_formed && self.bos.contains_key(&p.bo) => {
                    let bo = self.bos.remove(&p.bo).expect("checked above");
                    self.persistent -= BO_ENTRY_BYTES;
                    if bo.stored {
                        self.device_bytes -= kgpu_accounted_bytes(bo.width, bo.height);
                    }
                    // A window's depth and stencil go with its anchor.
                    let freed: Vec<WindowStorageKey> = self
                        .window_depth
                        .range((p.bo, 0, 0, 0)..=(p.bo, u32::MAX, u32::MAX, u32::MAX))
                        .map(|(k, _)| *k)
                        .collect();
                    for key in freed {
                        self.device_bytes -= self.window_depth.remove(&key).expect("listed");
                        self.persistent -= BO_ENTRY_BYTES;
                    }
                    if bo.stored {
                        self.device_run(|exec| {
                            exec.issued();
                            exec.backend.bo_destroy(p.bo)
                        });
                    }
                    Ok(())
                }
                Some(p) if well_formed => Err(alloc::format!("kgpu: BoDestroy of unknown BO {}", p.bo)),
                _ => Err(alloc::format!("kgpu: malformed BoDestroy record")),
            },
        };
        if let Err(line) = outcome {
            self.backend.diag(&line);
            self.device_fault = true;
        }
        if self.device_fault {
            return None;
        }
        Some(completion(CompletionKind::Retired, h, 0))
    }

    /// Give BO `bo` device storage, in a device run (review I1): `Ok(true)`
    /// when it has storage, `Ok(false)` when the renderer refused it for
    /// memory or the device table is at the persistent ceiling (no context
    /// is charged, and the device is not faulted: a restart's replay of
    /// the same BO would only fault it again, Task 6 review C1), `Err`
    /// for any other refusal, which faults the device.
    fn bo_storage(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<bool, i32> {
        if self.persistent + BO_ENTRY_BYTES > self.ceiling {
            self.backend.diag(&alloc::format!("kgpu: BO {bo} has no storage: the device table is full"));
            return Ok(false);
        }
        // The kernel bounds the BOs to the budget; windows' depth storage
        // shares it (Task 7 review M5), so a BO past what is left gets
        // none, as a renderer refusal for memory would leave it.
        if self.device_bytes + kgpu_accounted_bytes(width, height) > KGPU_BO_BUDGET_BYTES {
            self.backend.diag(&alloc::format!("kgpu: BO {bo} has no storage: the device storage budget is spent"));
            return Ok(false);
        }
        self.begin(RunOwner::Device, 0);
        self.issued();
        let made = self.backend.bo_create(bo, width, height, rgb_only);
        let checked = self.check();
        self.run = None;
        if checked == ENOMEM || (checked == 0 && made == Err(ENOMEM)) {
            // Whatever the renderer made of it is released; nothing of it
            // stays for the replay to repeat.
            self.backend.bo_destroy(bo);
            let after = self.check();
            self.device_checked(if after == ENOMEM { 0 } else { after });
            self.backend.diag(&alloc::format!(
                "kgpu: the renderer refused storage for BO {bo} ({width}x{height}): ENOMEM"
            ));
            return Ok(false);
        }
        self.device_checked(checked);
        if self.device_fault {
            return Ok(true);
        }
        made.map(|()| true)
    }

    /// Give BO `bo`, which the replay after a restore just created, the
    /// contents its checkpoint kept, if the checkpoint kept a BO of this
    /// size and format under its id. A refusal faults the device.
    fn bo_contents(&mut self, id: u32, bo: Bo) {
        let Some(kept) = self.kept.as_mut().and_then(|kept| kept.bos.remove(&id)) else { return };
        if !bo.stored || (kept.width, kept.height, kept.rgb_only) != (bo.width, bo.height, bo.rgb_only) {
            return;
        }
        let filled = self.device_run(|exec| {
            exec.issued();
            exec.backend.bo_fill(id, bo.width, bo.height, bo.rgb_only, kept.at)
        });
        if let Err(status) = filled {
            self.device_checked(status);
        }
    }

    /// Read the contents of every stored BO into the shell's snapshot
    /// bytes, and write there the streams that make each context again
    /// (`carry`), for a machine checkpoint: the index of them (`snapshot`),
    /// or `None` after a device fault. The shell calls it when every record
    /// it forwarded has been handled, so the bytes hold what those drew.
    pub fn snapshot(&mut self) -> Option<Vec<u8>> {
        let bos: Vec<(u32, Bo)> = self.bos.iter().filter(|(_, bo)| bo.stored).map(|(&id, &bo)| (id, bo)).collect();
        let mut kept = snapshot::Kept::default();
        for (id, bo) in bos {
            let read = self.device_run(|exec| {
                exec.issued();
                exec.backend.bo_read(id, bo.width, bo.height)
            });
            match read {
                Ok(Some(at)) => {
                    kept.bos.insert(id, snapshot::KeptBo { width: bo.width, height: bo.height, rgb_only: bo.rgb_only, at });
                }
                Ok(None) => {}
                Err(status) => self.device_checked(status),
            }
            if self.device_fault {
                return None;
            }
        }
        let contexts: Vec<u32> = self.contexts.keys().copied().collect();
        for context in contexts {
            let streams = self.device_run(|exec| {
                exec.issued();
                exec.context_streams(context)
            });
            match streams {
                Ok(Some(streams)) if kept.room(streams.len()) => {
                    kept.contexts.insert(context, streams);
                }
                Ok(_) => {}
                Err(status) => self.device_checked(status),
            }
            if self.device_fault {
                return None;
            }
        }
        Some(snapshot::encode(&kept))
    }

    /// Write the streams that make `context` again to the shell's snapshot
    /// bytes, each with the submission record that names it: where each
    /// record is, or `None` for a context that is lost or that holds what
    /// `carry` does not write.
    fn context_streams(&mut self, context: u32) -> Result<Option<Vec<snapshot::KeptStream>>, i32> {
        let Some(State::Live(live)) = self.contexts.get(&context) else { return Ok(None) };
        if !live.carried.carries(live) {
            return Ok(None);
        }
        let mut contents = carry::Contents::default();
        for p in live.carried.pbuffers() {
            contents.pbuffers.push(self.backend.surface_read(context, p.surface, p.width, p.height)?);
        }
        for (surface, storage) in live.carried.depths(live) {
            let size = storage.size.map(|side| side as u32);
            let texels = storage.texels().ok_or(EPROTO)?;
            let at = self.backend.surface_depth_read(context, surface, size, storage.internalformat, storage.samples, texels)?;
            contents.depths.insert(surface, at);
        }
        for (surface, storage) in live.carried.colors(live) {
            let size = storage.size.map(|side| side as u32);
            contents.colors.insert(surface, self.backend.surface_samples_read(context, surface, size)?);
        }
        for (&buffer, store) in live.stores.iter().filter(|(_, store)| store.size != 0) {
            let twin = if store.twins[Twin::Other as usize] { Twin::Other } else { Twin::Element };
            contents.stores.insert(buffer, self.backend.store_read(context, buffer, twin, store.size)?);
        }
        for (&program, (_, table)) in live.carried.tables() {
            let vertex = self.backend.source_read(context, program, false)?;
            let fragment = self.backend.source_read(context, program, true)?;
            let table = self.backend.snapshot_keep(table)?;
            let mut uniforms = Vec::new();
            for (location, type_) in live.locations.get(&program).into_iter().flat_map(ProgramLocations::each) {
                let mut data = [0; uni::MAX_INLINE as usize];
                let words = uni::values(type_, 1).ok_or(EPROTO)? as usize;
                if self.backend.uniform_read(context, program, location, type_, &mut data[..words])? {
                    uniforms.push((location, type_, data));
                }
            }
            contents.programs.insert(program, carry::Program { vertex, fragment, table, uniforms });
        }
        for (texture, face, level, image) in live.carried.images().filter(|image| !image.3.size.contains(&0)) {
            let [width, height, layers] = image.size.map(|side| side as u32);
            let texels = (image.format, image.type_);
            for layer in 0..layers as i32 {
                let at = match image.internalformat {
                    depth if fb::has_depth(depth) => {
                        self.backend.texture_depth_read(context, texture, face, level, [width, height], depth, texels)?
                    }
                    _ => self.backend.texture_read(context, texture, face, level, layer, [width, height], texels)?,
                };
                contents.images.insert((texture, face, level, layer), at);
            }
        }
        for (renderbuffer, storage) in live.carried.storages().filter(|(_, storage)| !storage.size.contains(&0)) {
            let size = storage.size.map(|side| side as u32);
            let at = match storage.texels() {
                Some(texels) if fb::has_depth(storage.internalformat) || fb::has_stencil(storage.internalformat) => {
                    let (internalformat, samples) = (storage.internalformat, storage.samples);
                    self.backend.renderbuffer_depth_read(context, renderbuffer, size, internalformat, samples, texels)?
                }
                Some(texels) => self.backend.renderbuffer_texel_read(context, renderbuffer, size, texels)?,
                None => {
                    self.backend.renderbuffer_read(context, renderbuffer, size, storage.internalformat, storage.samples)?
                }
            };
            contents.renderbuffers.insert(renderbuffer, at);
        }
        let streams = live.carried.streams(live, &contents);
        let mut kept = Vec::new();
        let mut bytes = alloc::vec![0; carry::STREAM_BYTES];
        for stream in streams {
            let mut encoder = kgpu_stream::Encoder::new(&mut bytes, context);
            for command in &stream.commands {
                encoder.command(command).map_err(|_| EPROTO)?;
            }
            let len = encoder.finish().map_err(|_| EPROTO)?;
            let at = self.backend.snapshot_keep(&bytes[..len])?;
            let extent = |at: u32, len: u32| [Extent { offset: at.into(), len, pad: 0 }];
            let data: Vec<[Extent; 1]> = stream
                .entries
                .iter()
                .map(|entry| match *entry {
                    carry::Entry::Data { at, len } => extent(at, len),
                    carry::Entry::Bo { .. } => extent(0, 0),
                })
                .collect();
            let buffers: Vec<BufferSpec<'_>> = stream
                .entries
                .iter()
                .zip(&data)
                .map(|(entry, data)| match *entry {
                    carry::Entry::Data { .. } => BufferSpec { access: KGPU_ACCESS_READ, bo: 0, extents: data },
                    carry::Entry::Bo { bo, access } => BufferSpec { access: access | KGPU_ACCESS_BO, bo, extents: &[] },
                })
                .collect();
            let header = SubmissionHeader { kind: SubmissionKind::Submit, context, seqno: 0 };
            let mut record = [0; RESTORE_RECORD_BYTES];
            let len = encode_submission(&mut record, &header, &extent(at, len as u32), &buffers, &[]).map_err(|_| EPROTO)?;
            kept.push(snapshot::KeptStream { at: self.backend.snapshot_keep(&record[..len])?, len: len as u32 });
        }
        Ok(Some(kept))
    }

    /// `ContextRestore`: a restored machine kept `h.context`, and the
    /// kernel's replay names it. Make it again from the streams its
    /// checkpoint carries, and answer `ContextReady`. A context the
    /// checkpoint does not carry, or one whose streams are refused, is
    /// lost with `EIO`: the device changed under it, as at a reset, and no
    /// call of the guest is at fault.
    fn restore_context(&mut self, h: SubmissionHeader) -> Option<Completion> {
        let Some(streams) = self.kept.as_mut().and_then(|kept| kept.contexts.remove(&h.context)) else {
            if self.contexts.contains_key(&h.context) {
                return Some(self.fail(h.context, h.seqno, EEXIST));
            }
            self.contexts.insert(h.context, State::Lost);
            return Some(completion(CompletionKind::ContextLost, h, EIO));
        };
        let created = self.create(h);
        if created.kind != CompletionKind::ContextReady {
            return Some(created);
        }
        self.backend.snapshot_source(true);
        let restored = streams.into_iter().all(|kept| self.restore_stream(h.context, kept));
        self.backend.snapshot_source(false);
        if !restored {
            self.fault(h.context, h.seqno, EIO);
        }
        // The check of the run that made it: a refusal faults it here.
        self.end_run();
        for done in &mut self.immediate {
            if done.context == h.context {
                done.status = EIO;
            }
        }
        match self.contexts.get(&h.context) {
            Some(State::Live(_)) => Some(created),
            _ if self.immediate.iter().any(|done| done.context == h.context) => None,
            _ => Some(completion(CompletionKind::ContextLost, h, EIO)),
        }
    }

    /// Run one stream of a checkpoint for `context`: whether it ran. A
    /// stream that `submit` refuses has faulted the context.
    fn restore_stream(&mut self, context: u32, kept: snapshot::KeptStream) -> bool {
        let extent = |offset: u64, len: u32| [Extent { offset, len, pad: 0 }];
        let mut record = [0; RESTORE_RECORD_BYTES];
        let Some(record) = record.get_mut(..kept.len as usize) else { return false };
        if self.backend.read_guest(&extent(kept.at.into(), kept.len), record).is_err() {
            return false;
        }
        let Ok(view) = decode_submission(record) else { return false };
        let header = SubmissionHeader { kind: SubmissionKind::Submit, context, seqno: 0 };
        // `submit` faults the device for a BO it does not hold, which is
        // right for a record of the kernel and wrong for one of a checkpoint.
        let known = (0..view.buffer_count())
            .filter_map(|index| view.buffer(index))
            .all(|buffer| buffer.access & KGPU_ACCESS_BO == 0 || self.bos.contains_key(&buffer.bo));
        let (Some(at), 1, true) = (view.stream_extent(0), view.stream_extent_count(), known) else { return false };
        if view.encoded_len != record.len() || view.header != header || at.len > KGPU_MAX_STREAM {
            return false;
        }
        let mut stream = alloc::vec![0; at.len as usize];
        if self.backend.read_guest(&extent(at.offset, at.len), &mut stream).is_err() {
            return false;
        }
        self.submit(&view, &stream).kind == CompletionKind::Retired
    }

    /// Take the index of the checkpoint this machine was restored from,
    /// before the first record: whether `index` is one. Without one, every
    /// BO of the replay starts zeroed and every context it names is lost.
    pub fn restore(&mut self, index: &[u8]) -> bool {
        match snapshot::decode(index) {
            Some(kept) => {
                self.kept = Some(kept);
                true
            }
            None => false,
        }
    }

    /// The BOs a submission lists (ruling G9), each with its access. Every
    /// one must be in the device table: the kernel lists only live kgpu
    /// BOs, created before the submission was queued, so an unknown one
    /// means the two sides disagree about the device.
    ///
    /// A listed BO with no storage (`Bo::stored`) is `Ok` here; `submit`
    /// faults a context only for writing one (Task 7 review M2).
    fn listed_bos(&self, view: &SubmissionView<'_>) -> Result<Vec<(u32, u32)>, u32> {
        let mut listed = Vec::new();
        for index in 0..view.buffer_count() {
            let Some(buffer) = view.buffer(index) else { continue };
            if buffer.access & KGPU_ACCESS_BO == 0 {
                continue;
            }
            if !self.bos.contains_key(&buffer.bo) {
                return Err(buffer.bo);
            }
            listed.push((buffer.bo, buffer.access));
        }
        Ok(listed)
    }

    /// Handle one submission record. `record` is the kernel's submission
    /// record; `stream` holds the command bytes the shell copied, in order,
    /// from the record's stream extents into executor memory (empty for a
    /// control record). Returns the record's completion, or `None` for a
    /// submit that ran: its `Retired` comes from `poll` once the GPU has
    /// completed it (module docs).
    pub fn handle_record(&mut self, record: &[u8], stream: &[u8]) -> Option<Completion> {
        let view = match decode_submission(record) {
            Ok(view) if view.encoded_len == record.len() => view,
            _ => {
                // The kernel encodes every record, so an undecodable one
                // means the transport is out of step. Fault only the
                // context the header names, if it names one.
                let context = le_u32(record, 4).unwrap_or(0);
                let seqno = le_u64(record, 8).unwrap_or(0);
                self.end_run();
                return Some(self.fault(context, seqno, EPROTO));
            }
        };
        let header = view.header;
        if self.device_fault {
            // The shell stops at the device fault; nothing more runs.
            return None;
        }
        if header.kind == SubmissionKind::ContextDestroy {
            return Some(self.destroy(header));
        }
        if matches!(header.kind, SubmissionKind::BoCreate | SubmissionKind::BoDestroy) {
            return self.bo_record(&view, stream);
        }
        if header.kind == SubmissionKind::ContextRestore {
            self.begin(RunOwner::Context(header.context), header.seqno);
            if !stream.is_empty() {
                return Some(self.fail(header.context, header.seqno, EPROTO));
            }
            return self.restore_context(header);
        }
        // The kernel's replay creates every live BO and names every kept
        // context before any other record: a BO created later is new, and
        // starts zeroed.
        if self.kept.take().is_some() {
            self.backend.snapshot_release();
        }
        if header.kind == SubmissionKind::Display {
            // A display record may show a BO the current run rendered: a
            // page flip of a framebuffer-object target, which no swap
            // detaches. The run ends here, with its check, so a later
            // stream of the same context that faults zeroes only what it
            // wrote itself, never a frame already on screen. A window's
            // frame is covered earlier, at the swap's detach (below).
            self.end_run();
            self.display_record(&view, stream);
            return None;
        }
        self.begin(RunOwner::Context(header.context), header.seqno);
        if header.kind != SubmissionKind::Submit && !stream.is_empty() {
            return Some(self.fail(header.context, header.seqno, EPROTO));
        }
        match header.kind {
            SubmissionKind::ContextCreate => Some(self.create(header)),
            SubmissionKind::ContextDestroy => unreachable!("handled above"),
            SubmissionKind::Submit => {
                self.handed_over = false;
                let done = self.submit(&view, stream);
                if done.kind != CompletionKind::Retired {
                    return Some(done);
                }
                match self.open.iter_mut().find(|(context, _)| *context == done.context) {
                    Some(entry) => entry.1 = entry.1.max(done.seqno),
                    None => self.open.push((done.context, done.seqno)),
                }
                // A swap's stream ends by detaching the frame it hands over
                // (ruling F19). The handover is that detach, on every
                // platform: a Wayland commit and a KMS flip that comes
                // after another flush both follow it with no display record
                // between. So the run ends after this submit, with its
                // check, and a fault in the context's next stream zeroes
                // only what that stream wrote (Task 9 review M1).
                if core::mem::take(&mut self.handed_over) {
                    self.end_run();
                }
                None
            }
            SubmissionKind::BoCreate | SubmissionKind::BoDestroy => unreachable!("handled above"),
            SubmissionKind::Display | SubmissionKind::ContextRestore => unreachable!("handled above"),
        }
    }

    /// End a pump's batch (module docs): fence the submits run since the
    /// last flush, or retire them at once after a synchronous readback.
    pub fn flush(&mut self) {
        if self.capturing {
            self.capture_record(&replay::ReplayRecord::Flush);
        }
        if self.device_fault {
            return;
        }
        // The pump's last run ends with its check before anything of the
        // batch is answered (ruling G4).
        self.end_run();
        self.ready.extend(core::mem::take(&mut self.immediate));
        if self.open.is_empty() {
            return;
        }
        let retire = core::mem::take(&mut self.open);
        let results = core::mem::take(&mut self.results);
        // A query result needs the GPU's answer, which no read hands back,
        // so a batch with one, or behind one, waits for its fence.
        let unanswered = !results.is_empty() || self.fenced.iter().any(|b| !b.results.is_empty());
        if self.ends_in_read && !unanswered {
            // The read has returned. Earlier batches may still be running
            // on the GPU, but nothing their retirement releases is still
            // read, and every consumer of their results is ordered behind
            // them on the one renderer context (module docs).
            self.device_run(|exec| {
                while let Some(batch) = exec.fenced.pop_front() {
                    exec.backend.fence_delete(batch.fence);
                    exec.queue_retired(&batch.retire);
                }
            });
            self.queue_retired(&retire);
            return;
        }
        let inserted = self.device_run(|exec| exec.backend.fence_insert());
        match inserted {
            Ok(fence) => self.fenced.push_back(Fenced { fence, retire, results }),
            Err(status) => {
                let status = if self.backend.is_lost() { EIO } else { errno(status) };
                self.delete_results(results);
                self.lose_all(status, &retire);
            }
        }
    }

    /// Up to `max` decided completions: the `Retired` answers of every
    /// batch whose fence has signaled, oldest batch first, and the
    /// `ContextLost` answers of a lost renderer.
    pub fn poll(&mut self, max: usize) -> Vec<Completion> {
        if self.capturing {
            self.capture_record(&replay::ReplayRecord::Poll { max: u32::try_from(max).unwrap_or(u32::MAX) });
        }
        if !self.device_fault {
            // A context run left open (no flush since) ends first.
            self.end_run();
            if !self.fenced.is_empty() {
                self.device_run(|exec| {
                    while let Some(batch) = exec.fenced.front() {
                        match exec.backend.fence_status(batch.fence) {
                            0 => break,
                            status if status < 0 => {
                                exec.lose_all(EIO, &[]);
                                break;
                            }
                            // The batch's query results go first, each once
                            // the GPU has answered every segment of it.
                            _ => match exec.post_results() {
                                Ok(true) => {
                                    let batch = exec.fenced.pop_front().expect("front exists");
                                    exec.backend.fence_delete(batch.fence);
                                    exec.queue_retired(&batch.retire);
                                }
                                Ok(false) => break,
                                Err(status) => {
                                    exec.query_failed(status);
                                    break;
                                }
                            },
                        }
                    }
                });
            }
            if !self.device_fault && self.unfolded() {
                self.device_run(|exec| {
                    if let Err(status) = exec.fold_active() {
                        exec.query_failed(status);
                    }
                });
            }
        }
        for done in core::mem::take(&mut self.immediate).into_iter().rev() {
            self.ready.push_front(done);
        }
        let n = max.min(self.ready.len());
        self.ready.drain(..n).collect()
    }

    /// Fenced batches and decided answers not yet polled: while nonzero,
    /// the shell keeps polling.
    pub fn pending(&self) -> u32 {
        (self.fenced.len() + self.ready.len()) as u32
    }

    fn queue_retired(&mut self, retire: &[(u32, u64)]) {
        self.ready.extend(
            retire
                .iter()
                .map(|&(context, seqno)| Completion {
                    kind: CompletionKind::Retired,
                    context,
                    seqno,
                    status: 0,
                    aux: 0,
                    time_us: 0,
                }),
        );
    }

    /// The renderer can no longer say when work completes: fault every live
    /// context, and answer every destroyed context with unanswered work
    /// (`also` included) `ContextLost`, so the kernel releases its pins.
    fn lose_all(&mut self, status: i32, also: &[(u32, u64)]) {
        let mut lost: BTreeSet<u32> = self
            .contexts
            .iter()
            .filter(|(_, state)| matches!(state, State::Live(_)))
            .map(|(&context, _)| context)
            .collect();
        for batch in core::mem::take(&mut self.fenced) {
            self.backend.fence_delete(batch.fence);
            lost.extend(batch.retire.iter().map(|&(context, _)| context));
            self.delete_results(batch.results);
        }
        lost.extend(also.iter().chain(&self.open).map(|&(context, _)| context));
        self.open.clear();
        for context in lost {
            if matches!(self.contexts.get(&context), Some(State::Lost)) {
                // Already answered ContextLost when it faulted.
                continue;
            }
            let done = self.fault(context, 0, status);
            self.ready.push_back(done);
        }
    }

    /// Ruling R4: a created context answers `ContextReady`; a failed one
    /// answers `ContextLost` with the backend's errno and stays as a lost
    /// entry, matching the kernel's view of it until its destroy arrives.
    /// A new context holds no surface; its streams create them.
    fn create(&mut self, h: SubmissionHeader) -> Completion {
        if self.contexts.contains_key(&h.context) {
            // The kernel never reuses an id, so a second create means the
            // two sides disagree about this context; it can't be trusted.
            return self.fail(h.context, h.seqno, EEXIST);
        }
        // A new context's entry is accounted like its tables (Ruling F9),
        // before the backend makes anything: with no room for it, it is
        // lost at once, and the renderer never sees it.
        let bytes = footprint(
            &Textures::new(),
            &Buffers::new(),
            &Renderbuffers::new(),
            &Framebuffers::default(),
            &Programs::default(),
            &Samplers::new(),
            &Locations::new(),
        );
        let result = if self.persistent + bytes > self.ceiling {
            Err(ENOMEM)
        } else if self.backend.is_lost() {
            Err(EIO)
        } else {
            self.issued();
            self.backend
                .create_context(h.context)
                .and_then(|()| self.check_limits(h.context))
        };
        match result {
            Ok(()) => {
                self.persistent += bytes;
                self.contexts.insert(
                    h.context,
                    State::Live(Live {
                        surfaces: Surfaces::EMPTY,
                        textures: Textures::new(),
                        buffers: Buffers::new(),
                        stores: Stores::new(),
                        renderbuffers: Renderbuffers::new(),
                        framebuffers: Framebuffers::default(),
                        programs: Programs::default(),
                        samplers: Samplers::new(),
                        locations: Locations::new(),
                        bo_surfaces: BoSurfaces::new(),
                        siblings: Siblings::default(),
                        units: [0; draw::UNITS as usize],
                        images: images::ContextImages::default(),
                        queries: Default::default(),
                        footprint: bytes,
                        carried: carry::Carried::new(),
                    }),
                );
                completion(CompletionKind::ContextReady, h, 0)
            }
            Err(status) => {
                self.contexts.insert(h.context, State::Lost);
                completion(CompletionKind::ContextLost, h, errno(status))
            }
        }
    }

    /// Refuses the context the backend just accepted if the renderer cannot
    /// meet the driver's fixed values. A renderer that meets them once
    /// always does, so the check runs until it first passes.
    fn check_limits(&mut self, context: u32) -> Result<(), i32> {
        if self.limits_met {
            return Ok(());
        }
        // Each required extension is enabled (WebGL 2 `getExtension`) as
        // it is asked for, before the context's first work. What is
        // missing is said once, by name (half-float review m2): a limit
        // and an extension are different remedies.
        let below = self.below(REQUIRED_LIMITS);
        let missing = if below.is_none() {
            REQUIRED_EXTENSIONS.iter().find(|name| !self.backend.extension(name)).copied()
        } else {
            None
        };
        if below.is_some() || missing.is_some() {
            if !self.limits_reported {
                self.limits_reported = true;
                let message = match (below, missing) {
                    (Some((pname, index, have)), _) => {
                        alloc::format!("kgpu: the renderer is below limit {pname:#x}[{index}] (has {have})")
                    }
                    (_, Some(name)) => {
                        alloc::format!("kgpu: the renderer lacks the WebGL 2 extension {name}, which kgpu requires")
                    }
                    _ => unreachable!(),
                };
                self.backend.diag(&message);
            }
            self.backend.destroy_context(context);
            return Err(ENOTSUP);
        }
        self.limits_met = true;
        Ok(())
    }

    /// The first of `limits` the renderer misses: its pname, index and the
    /// renderer's value.
    fn below(&mut self, limits: &[Limit]) -> Option<(u32, u32, f64)> {
        limits.iter().find_map(|limit| {
            let have = self.backend.parameter(limit.pname, limit.index);
            (!limit.met_by(have)).then_some((limit.pname, limit.index, have))
        })
    }

    /// `RequireEs3Limits`: the context faults with `ENOTSUP` unless the
    /// renderer meets `REQUIRED_LIMITS_ES3`, and the first shortfall is
    /// named once. As with `check_limits`, a renderer that meets them once
    /// always does.
    fn check_es3_limits(&mut self) -> Result<(), i32> {
        if self.es3_limits_met {
            return Ok(());
        }
        let Some((pname, index, have)) = self.below(REQUIRED_LIMITS_ES3) else {
            self.es3_limits_met = true;
            return Ok(());
        };
        if !self.es3_limits_reported {
            self.es3_limits_reported = true;
            self.backend.diag(&alloc::format!(
                "kgpu: the renderer is below OpenGL ES 3.0 limit {pname:#x}[{index}] (has {have}); \
                 it serves OpenGL ES 2.0 only"
            ));
        }
        Err(ENOTSUP)
    }

    /// Backend work other than a read is about to be issued: the batch no
    /// longer ends in a read (`ends_in_read`).
    fn issued(&mut self) {
        self.ends_in_read = false;
    }

    /// The kernel queues a destroy after the context's work, so everything
    /// before it has run. Its `Retired` answers may still be waiting for a
    /// fence; they stay, since the kernel releases the work's pins on them.
    ///
    /// The run before it ends with its check first, so a refusal in the
    /// context's last run faults it truthfully before it goes. Its objects'
    /// deletion belongs to no context afterwards, so a refusal there is
    /// the device's (`device_checked`).
    fn destroy(&mut self, h: SubmissionHeader) -> Completion {
        self.end_run();
        // Nothing reads a destroyed context's query results: the guest
        // driver's memory for them outlives the submissions, unwritten.
        self.forget_queries(h.context);
        match self.contexts.remove(&h.context) {
            Some(State::Live(live)) => {
                self.persistent -= live.footprint;
                self.issued();
                self.backend.destroy_context(h.context);
                self.drop_context_images(h.context, &live.images);
                let status = self.check();
                self.device_checked(status);
                // The deletions bound shared objects (the upload vertex
                // array object among them): release them too (Task 3
                // review I1), so nothing of this run's binds survives.
                self.backend.release_bindings();
                completion(CompletionKind::Retired, h, 0)
            }
            Some(State::Lost) => {
                self.drop_context_images(h.context, &images::ContextImages::default());
                completion(CompletionKind::Retired, h, 0)
            }
            None => completion(CompletionKind::ContextLost, h, ENOENT),
        }
    }

    fn submit(&mut self, view: &SubmissionView<'_>, stream: &[u8]) -> Completion {
        let h = view.header;
        // The BOs the submission lists (ruling G9): each must be in the
        // device table. One without storage is fine to list and to read
        // (Task 7 review M2): only a stream that writes it faults, below.
        match self.listed_bos(view) {
            Ok(_) => {}
            Err(bo) => {
                self.backend.diag(&alloc::format!(
                    "kgpu: context {} seqno {} lists BO {bo}, which the device does not hold",
                    h.context, h.seqno
                ));
                self.device_fault = true;
                return completion(CompletionKind::ContextLost, h, EIO);
            }
        }
        let mut cause = PlanCause::Stream;
        let planned = match self.contexts.get(&h.context) {
            None => return completion(CompletionKind::ContextLost, h, ENOENT),
            Some(State::Lost) => return completion(CompletionKind::ContextLost, h, EIO),
            Some(State::Live(_)) if self.backend.is_lost() => Err(EIO),
            Some(State::Live(live)) => {
                let contexts = &self.contexts;
                let live_context = |c: u32| matches!(contexts.get(&c), Some(State::Live(_)));
                let device = images::Device { images: &self.gl_images, offers: &self.offers, live: &live_context };
                plan(view, stream, live, &self.bos, &device, self.next_image_key, &mut cause)
            }
        };
        let Planned {
            commands, copies, version, surfaces, textures, buffers, renderbuffers, framebuffers, programs, samplers,
            bo_surfaces, siblings, units, writes, depth, images, image_effects,
        } = match planned {
            Ok(planned) => planned,
            Err(status) => {
                // The guest learns only that its context faulted, so the
                // stream's fault is named where the driver's developer looks
                // (an EIO here is the renderer's loss, reported elsewhere).
                // `fail` says it only if this refusal is what the context
                // faults with: a WebGL refusal its open run already holds
                // is reported instead (Task 5 review m4).
                let line = (status != EIO).then(|| alloc::format!(
                    "kgpu: context {} seqno {} refused its stream before running: {}: {}",
                    h.context, h.seqno, cause, errno_name(status)
                ));
                return self.fail_with(h.context, h.seqno, status, line);
            }
        };
        let interfaces = match self.read_interfaces(view, &commands, version) {
            Ok(interfaces) => interfaces,
            Err(status) => return self.fail(h.context, h.seqno, status),
        };
        let checked = match self.contexts.get(&h.context) {
            Some(State::Live(live)) => check_uniforms(&commands, &interfaces, &live.locations),
            _ => Err(EIO),
        };
        let location_changes = match checked {
            Ok(changes) => changes,
            Err(status) => return self.fail(h.context, h.seqno, status),
        };
        // Ruling F9: the tables the stream leaves, accounted before it runs.
        let (old, new) = match self.contexts.get(&h.context) {
            Some(State::Live(live)) => {
                // Only each program's last change counts: what the stream
                // leaves replaces what the context held.
                let mut last: Vec<(u32, usize)> = Vec::new();
                if last.try_reserve_exact(location_changes.len()).is_err() {
                    return self.fail(h.context, h.seqno, ENOMEM);
                }
                last.extend(location_changes.iter().enumerate().map(|(i, (p, _))| (*p, i)));
                last.sort_unstable();
                let mut locations: i64 = live.locations.values().map(|l| l.bytes() as i64).sum();
                for (k, &(program, i)) in last.iter().enumerate() {
                    if last.get(k + 1).is_some_and(|&(next, _)| next == program) {
                        continue;
                    }
                    let after = location_changes[i].1.as_ref().map_or(0, |l| l.bytes() as i64);
                    let before = live.locations.get(&program).map_or(0, |l| l.bytes() as i64);
                    locations += after - before;
                }
                let tables = footprint(
                    textures.as_ref().unwrap_or(&live.textures),
                    buffers.as_ref().unwrap_or(&live.buffers),
                    renderbuffers.as_ref().unwrap_or(&live.renderbuffers),
                    framebuffers.as_ref().unwrap_or(&live.framebuffers),
                    programs.as_ref().unwrap_or(&live.programs),
                    samplers.as_ref().unwrap_or(&live.samplers),
                    &Locations::new(),
                );
                let bo_tables = TABLE_ENTRY_BYTES
                    * (bo_surfaces.as_ref().unwrap_or(&live.bo_surfaces).len()
                        + siblings.as_ref().unwrap_or(&live.siblings).len()
                        + images.as_ref().unwrap_or(&live.images).len());
                (live.footprint, tables + bo_tables + locations.max(0) as usize)
            }
            _ => (0, 0),
        };
        // A window's depth and stencil storage, and a multisampled
        // window's color samples, made once per (anchor, bits, samples),
        // are device storage like a BO's: they count against the device
        // storage budget at the same rate, each sample as a plane, and
        // their device-table entry against the persistent ceiling, and a
        // stream that would pass either faults ENOMEM before it runs. They
        // are freed with their anchor.
        let mut depth_new: Vec<(WindowStorageKey, u64)> = Vec::new();
        for key in depth {
            if !self.window_depth.contains_key(&key) {
                let Some(info) = self.bos.get(&key.0) else { return self.fail(h.context, h.seqno, EPROTO) };
                if depth_new.try_reserve(1).is_err() {
                    return self.fail(h.context, h.seqno, ENOMEM);
                }
                depth_new.push((key, window_storage_bytes(key, info.width, info.height)));
            }
        }
        let depth_bytes: u64 = depth_new.iter().map(|(_, bytes)| bytes).sum();
        let depth_entries = depth_new.len() * BO_ENTRY_BYTES;
        if self.device_bytes + depth_bytes > KGPU_BO_BUDGET_BYTES {
            self.backend.diag(&alloc::format!(
                "kgpu: context {} seqno {}: a window's depth and stencil storage is past the device storage budget",
                h.context, h.seqno
            ));
            return self.fail(h.context, h.seqno, ENOMEM);
        }
        if self.persistent - old + new + depth_entries > self.ceiling {
            return self.fail(h.context, h.seqno, ENOMEM);
        }
        self.device_bytes += depth_bytes;
        self.persistent += depth_entries;
        self.window_depth.extend(depth_new);
        // A BO the renderer refused storage for (`Bo::stored`, Task 7
        // review M2): rendering or uploading into it faults the writing
        // context with ENOMEM, the owner's problem, before anything runs.
        // Every other user, an importer such as a compositor sampling it,
        // reads zeros and is never faulted.
        if let Some(&bo) = writes.iter().find(|bo| self.bos.get(bo).is_some_and(|b| !b.stored)) {
            self.backend.diag(&alloc::format!(
                "kgpu: context {} seqno {} writes BO {bo}, which has no device storage: ENOMEM",
                h.context, h.seqno
            ));
            return self.fail(h.context, h.seqno, ENOMEM);
        }
        // The BOs the stream writes join the run's record before any of its
        // commands runs, so a fault anywhere in the run covers them (zero
        // on fault, ruling G4). Recorded once per stream, at planning, so
        // a draw into a listed BO costs no more than any other.
        for bo in writes {
            if !self.run_write_bos.contains(&bo) {
                self.run_write_bos.push(bo);
            }
        }
        let mut stores = match self.contexts.get_mut(&h.context) {
            Some(State::Live(live)) => core::mem::take(&mut live.stores),
            _ => Stores::new(),
        };
        if let Err(status) = self.execute(view, &commands, &mut stores, &interfaces, &image_effects) {
            // The images this stream made storage for are let go: nothing
            // names them once the context faults.
            for &(key, image) in &image_effects.created {
                if image.stored {
                    self.backend.image_destroy(key);
                }
            }
            return self.fail(h.context, h.seqno, status);
        }
        if self.backend.is_lost() {
            return self.fail(h.context, h.seqno, EIO);
        }
        self.persistent = self.persistent - old + new;
        if let Some(State::Live(live)) = self.contexts.get_mut(&h.context) {
            live.footprint = new;
            live.stores = stores;
            live.surfaces = surfaces;
            if let Some(textures) = textures {
                live.textures = textures;
            }
            if let Some(buffers) = buffers {
                live.buffers = buffers;
            }
            if let Some(renderbuffers) = renderbuffers {
                live.renderbuffers = renderbuffers;
            }
            if let Some(framebuffers) = framebuffers {
                live.framebuffers = framebuffers;
            }
            if let Some(programs) = programs {
                live.programs = programs;
            }
            if let Some(samplers) = samplers {
                live.samplers = samplers;
            }
            if let Some(bo_surfaces) = bo_surfaces {
                live.bo_surfaces = bo_surfaces;
            }
            if let Some(siblings) = siblings {
                live.siblings = siblings;
            }
            if let Some(images) = images {
                live.images = images;
            }
            live.units = units;
            let mut tables = interfaces.iter();
            let mut sources = copies.iter();
            for command in &commands {
                if let Command::ProgramCreate(create) = command
                    && let Some(table) = tables.next()
                {
                    live.carried.program(*create, table);
                }
                if let Command::TextureCopy(copy) = command
                    && let Some(source) = sources.next()
                {
                    live.carried.copy(copy, source);
                }
                live.carried.note(command);
            }
            for (program, locations) in location_changes {
                match locations {
                    Some(locations) => live.locations.insert(program, locations),
                    None => live.locations.remove(&program),
                };
            }
        }
        self.commit_images(image_effects);
        completion(CompletionKind::Retired, h, 0)
    }

    /// Apply a stream's device image effects once it has run: the images
    /// it made, its reference changes, the offers it took and made; then
    /// let go of every image nothing names any more.
    fn commit_images(&mut self, effects: ImageEffects) {
        self.next_image_key = effects.next_key;
        self.gl_images.extend(effects.created);
        for (key, delta) in effects.refs {
            if let Some(image) = self.gl_images.get_mut(&key) {
                image.refs = image.refs.saturating_add_signed(delta);
            }
        }
        let mut taken = effects.taken;
        taken.sort_unstable();
        for i in taken.into_iter().rev() {
            self.offers.remove(i);
        }
        self.offers.extend(effects.offers);
        self.release_unnamed_images();
    }

    /// Let go of every device image no table or offer names (`images`).
    fn release_unnamed_images(&mut self) {
        let dead: Vec<(u32, bool)> =
            self.gl_images.iter().filter(|(_, i)| i.refs == 0).map(|(&k, i)| (k, i.stored)).collect();
        for (key, stored) in dead {
            self.gl_images.remove(&key);
            if stored {
                self.issued();
                self.backend.image_destroy(key);
            }
        }
    }

    /// A context's image table and every offer from or to it go: it was
    /// destroyed or faulted (context ids are reused).
    fn drop_context_images(&mut self, context: u32, table: &images::ContextImages) {
        for key in table.names.values() {
            if let Some(image) = self.gl_images.get_mut(key) {
                image.refs = image.refs.saturating_sub(1);
            }
        }
        let gl_images = &mut self.gl_images;
        self.offers.retain(|o| {
            let keep = o.from != context && o.to != context;
            if !keep {
                if let Some(image) = gl_images.get_mut(&o.key) {
                    image.refs = image.refs.saturating_sub(1);
                }
            }
            keep
        });
        self.release_unnamed_images();
    }

    /// Copies each `ProgramCreate`'s interface table into executor memory
    /// and checks it (module docs), in command order, before anything
    /// runs: reading guest memory has no effect a fault must undo.
    fn read_interfaces(
        &mut self,
        view: &SubmissionView<'_>,
        commands: &[Command],
        version: u16,
    ) -> Result<Vec<Vec<u8>>, i32> {
        let mut tables = Vec::new();
        let mut src = Vec::new();
        for command in commands {
            let Command::ProgramCreate(p) = *command else { continue };
            // `apply_program` bounded the entry by MAX_INTERFACE_BYTES, and
            // the stream's tables together by MAX_STREAM_INTERFACE_BYTES.
            let len = entry_len(view, p.interface)? as usize;
            covering(view, p.interface, len as u64, &mut src)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(len).map_err(|_| ENOMEM)?;
            bytes.resize(len, 0);
            self.backend.read_guest(&src, &mut bytes).map_err(errno)?;
            let table = prog::Interface::parse(&bytes, p.attributes, p.uniforms, p.varyings, p.blocks).ok_or(EINVAL)?;
            // A uniform type newer than the stream (OpenGL ES 3.0's, from
            // version 24) is one its driver could not have written; so is a
            // captured varying, which only version 24's record names.
            if table.since() > version {
                return Err(EINVAL);
            }
            tables.try_reserve(1).map_err(|_| ENOMEM)?;
            tables.push(bytes);
        }
        Ok(tables)
    }

    /// Makes buffer `buffer` of `context` have `twin`, as an indexed draw
    /// does.
    #[cfg(test)]
    pub(crate) fn ensure_twin(&mut self, context: u32, buffer: u32, twin: Twin) -> Result<(), i32> {
        let Some(State::Live(live)) = self.contexts.get_mut(&context) else { return Err(ENOENT) };
        ensure_twin(&mut self.backend, &mut live.stores, context, buffer, twin)
    }

    fn execute(
        &mut self,
        view: &SubmissionView<'_>,
        commands: &[Command],
        stores: &mut Stores,
        interfaces: &[Vec<u8>],
        effects: &ImageEffects,
    ) -> Result<(), i32> {
        let context = view.header.context;
        // The key each image command names, in command order (`images`).
        let mut resolved = effects.resolved.iter().peekable();
        let mut key_at = |index: usize| -> Result<u32, i32> {
            match resolved.peek() {
                Some(&&(i, key)) if i == index => {
                    resolved.next();
                    Ok(key)
                }
                _ => Err(EPROTO),
            }
        };
        let mut dst: Vec<Extent> = Vec::new();
        let mut interfaces = interfaces.iter();
        // The uniform buffer binding points bound for the next draw, by
        // bit (`UniformBufferBind`).
        let mut uniform_points: u32 = 0;
        for (index, command) in commands.iter().enumerate() {
            self.at_command(index);
            // Only a read that returned leaves nothing queued behind it.
            self.issued();
            let draws = matches!(
                command,
                Command::Draw { .. }
                    | Command::DrawIndexed { .. }
                    | Command::DrawInstanced { .. }
                    | Command::DrawIndexedInstanced { .. }
                    | Command::FeedbackDraw(_)
            );
            // A draw counts toward each active query, in a segment of
            // its own (module docs); any other backend work may draw
            // for itself, and ends them first.
            if draws {
                self.open_segments(context)?;
            } else if !keeps_segments(command) {
                self.close_segments();
            }
            match *command {
                Command::Viewport { x, y, w, h } => self.backend.viewport(context, x, y, w, h),
                Command::ClearColor { r, g, b, a } => {
                    self.backend.clear_color(context, [r, g, b, a])
                }
                Command::Clear { mask } => self.backend.clear(context, mask).map_err(errno)?,
                Command::ReadPixels { x, y, w, h, type_, buffer } => {
                    let dst = read_target(view, buffer, read_bytes(w, h, type_)?)?;
                    let result = self.backend.read_pixels(context, x, y, w, h, type_, dst);
                    self.branch_check()?;
                    result.map_err(errno)?;
                    self.ends_in_read = true;
                }
                Command::SurfaceCreate {
                    surface,
                    width,
                    height,
                    depth_bits,
                    stencil_bits,
                    format,
                } => self
                    .backend
                    .create_surface(context, surface, width, height, depth_bits, stencil_bits,
                        format == kgpu_stream::SURFACE_RGB8)
                    .map_err(errno)?,
                Command::SetState(block) => self.set_state(context, &block),
                Command::SurfaceDestroy { surface } => {
                    self.backend.destroy_surface(context, surface)
                }
                Command::SurfaceBind { surface } => self.backend.bind_surface(context, surface),
                Command::TextureCreate { texture, target } => self
                    .backend
                    .create_texture(context, texture, target)
                    .map_err(errno)?,
                Command::TextureDestroy { texture } => {
                    self.backend.destroy_texture(context, texture)
                }
                Command::TextureImage(t) => {
                    let src = if t.buffer == tex::NO_BUFFER {
                        None
                    } else {
                        let need = tex::tight_bytes(t.width, t.height, t.format, t.type_)
                            .ok_or(EINVAL)?;
                        covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                        Some(&dst[..])
                    };
                    // WebGL 2's spelling of a half-float image
                    // (`tex::internal_format`, `tex::webgl_type`).
                    let t = TextureImage {
                        internalformat: tex::internal_format(t.format, t.type_),
                        type_: tex::webgl_type(t.type_),
                        ..t
                    };
                    self.backend
                        .texture_image(context, &t, src)
                        .map_err(errno)?;
                }
                Command::TextureSubImage(t) => {
                    let need =
                        tex::tight_bytes(t.width, t.height, t.format, t.type_).ok_or(EINVAL)?;
                    covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                    let t = TextureSubImage { type_: tex::webgl_type(t.type_), ..t };
                    self.backend
                        .texture_sub_image(context, &t, &dst)
                        .map_err(errno)?;
                }
                // WebGL 2 takes no data of `FLOAT_32_UNSIGNED_INT_24_8_REV`:
                // the image is specified with unspecified contents, then its
                // texels are drawn into it (`depth_stencil`).
                Command::TexImage(t) if t.buffer != tex::NO_BUFFER && depth_stencil::drawn(t.type_) => {
                    let empty = TexImage { buffer: tex::NO_BUFFER, buffer_offset: 0, ..t };
                    if is_volume(t.target) {
                        self.backend.tex_image_3d(context, &empty, None).map_err(errno)?;
                    } else {
                        self.backend.texture_image(context, &texture_image(&empty), None).map_err(errno)?;
                    }
                    let all = TexSubImage {
                        texture: t.texture, target: t.target, level: t.level, x: 0, y: 0, z: 0, width: t.width,
                        height: t.height, depth: t.depth, format: t.format, type_: t.type_, buffer: t.buffer,
                        buffer_offset: t.buffer_offset,
                    };
                    self.depth_stencil_upload(view, &all)?;
                }
                Command::TexSubImage(t) if depth_stencil::drawn(t.type_) => self.depth_stencil_upload(view, &t)?,
                // WebGL 2 takes OpenGL ES 3.0's internal formats, pairs and
                // types as they are, so the records reach the backend's
                // image calls unchanged: its 3D calls for a 3D or 2D array
                // image, its 2D calls otherwise.
                Command::TexImage(t) if is_volume(t.target) => {
                    let src = if t.buffer == tex::NO_BUFFER {
                        None
                    } else {
                        let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_)
                            .ok_or(EINVAL)?;
                        covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                        Some(&dst[..])
                    };
                    self.backend.tex_image_3d(context, &t, src).map_err(errno)?;
                }
                Command::TexSubImage(t) if is_volume(t.target) => {
                    let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_)
                        .ok_or(EINVAL)?;
                    covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                    self.backend.tex_sub_image_3d(context, &t, &dst).map_err(errno)?;
                }
                Command::TexSubImageFromBuffer(t) => {
                    ensure_twin(&mut self.backend, stores, context, t.buffer, Twin::Other)?;
                    self.backend.tex_sub_image_from_buffer(context, &t).map_err(errno)?;
                }
                Command::TexCopySub(t) => self.copy_sub_layer(context, &t)?,
                Command::TexImage(t) => {
                    let src = if t.buffer == tex::NO_BUFFER {
                        None
                    } else {
                        let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_)
                            .ok_or(EINVAL)?;
                        covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                        Some(&dst[..])
                    };
                    self.backend
                        .texture_image(context, &texture_image(&t), src)
                        .map_err(errno)?;
                }
                Command::TexSubImage(t) => {
                    let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_)
                        .ok_or(EINVAL)?;
                    covering_at(view, t.buffer, t.buffer_offset, need, &mut dst)?;
                    let sub = TextureSubImage {
                        texture: t.texture,
                        face: t.target,
                        level: t.level,
                        x: t.x,
                        y: t.y,
                        width: t.width,
                        height: t.height,
                        format: t.format,
                        type_: t.type_,
                        buffer: t.buffer,
                        buffer_offset: t.buffer_offset,
                    };
                    self.backend
                        .texture_sub_image(context, &sub, &dst)
                        .map_err(errno)?;
                }
                Command::TextureCopy(t) if t.flip_y => self.copy_flipped(context, &t)?,
                // WebGL 2 copies into no unsized RED or RG image, and a
                // sized one only from a buffer of the same component
                // sizes: through executor memory (stream version 22).
                Command::TextureCopy(t) if matches!(t.internalformat, tex::RED | tex::RG) => {
                    self.copy_rg(context, &t)?
                }
                Command::TextureCopy(t) => {
                    self.backend.texture_copy(context, &t).map_err(errno)?
                }
                Command::TextureCopySub(t) => self.copy_sub(context, &t)?,
                // A level of detail is a float, its bits in the value
                // word; WebGL 2 sets it with its float call.
                Command::TextureParam { texture, pname, value } if tex::param_is_float(pname) => self
                    .backend
                    .texture_param_f(context, texture, pname, f32::from_bits(value))
                    .map_err(errno)?,
                Command::TextureParam {
                    texture,
                    pname,
                    value,
                } => self
                    .backend
                    .texture_param(context, texture, pname, value)
                    .map_err(errno)?,
                // WebGL 2's own immutable storage: it then refuses an image
                // specification of the texture and checks every sub-image
                // against the storage's format, as ES 3.0 does, and it
                // clamps the base and maximum levels to the storage's.
                Command::TexStorage(t) => self.backend.tex_storage(context, &t).map_err(errno)?,
                Command::GenerateMipmap { texture } => self
                    .backend
                    .generate_mipmap(context, texture)
                    .map_err(errno)?,
                // A buffer holds no platform buffer until it is used.
                Command::BufferCreate { buffer } => {
                    let store = Store { size: 0, usage: buf::STATIC_DRAW, twins: [false; 2] };
                    stores.insert(buffer, store);
                }
                Command::BufferDestroy { buffer } => {
                    for twin in twins_of(stores, buffer)? {
                        self.backend.destroy_buffer(context, buffer, twin);
                    }
                    stores.remove(&buffer);
                }
                Command::BufferData {
                    buffer,
                    size,
                    usage,
                    src,
                    target,
                    src_offset,
                } => {
                    if twins_of(stores, buffer)?.next().is_none() {
                        let first = if target == buf::ELEMENT_ARRAY_BUFFER { Twin::Element } else { Twin::Other };
                        ensure_twin(&mut self.backend, stores, context, buffer, first)?;
                    }
                    let src = if src == buf::NO_SOURCE {
                        None
                    } else {
                        covering_at(view, src, src_offset, u64::from(size), &mut dst)?;
                        Some(&dst[..])
                    };
                    for twin in twins_of(stores, buffer)? {
                        self.backend
                            .buffer_data(context, buffer, twin, size, webgl_usage(usage), src)
                            .map_err(errno)?;
                    }
                    let store = stores.get_mut(&buffer).ok_or(ENOENT)?;
                    (store.size, store.usage) = (size, usage);
                }
                Command::BufferSubData {
                    buffer,
                    offset,
                    size,
                    src,
                    src_offset,
                } => {
                    covering_at(view, src, src_offset, u64::from(size), &mut dst)?;
                    for twin in twins_of(stores, buffer)? {
                        self.backend
                            .buffer_sub_data(context, buffer, twin, offset, &dst)
                            .map_err(errno)?;
                    }
                }
                Command::BufferCopy { read, write, read_offset, write_offset, size } => {
                    let twins = stores.get(&write).ok_or(ENOENT)?.twins;
                    for twin in [Twin::Other, Twin::Element].into_iter().filter(|&t| twins[t as usize] && size != 0) {
                        ensure_twin(&mut self.backend, stores, context, read, twin)?;
                        self.backend
                            .copy_buffer(context, twin, read, write, read_offset, write_offset, size)
                            .map_err(errno)?;
                    }
                }
                Command::ReadPixelsToBuffer(r) => self.read_to_buffer(context, stores, &r)?,
                Command::BufferRead { buffer, offset, size, dst: entry } => {
                    // Every twin holds the store; one with no twin has none
                    // and the region is empty.
                    if let Some(twin) = twins_of(stores, buffer)?.next() {
                        let dst = read_target(view, entry, u64::from(size))?;
                        let result = self.backend.read_buffer(context, buffer, twin, offset, dst);
                        self.branch_check()?;
                        result.map_err(errno)?;
                        self.ends_in_read = true;
                    }
                }
                Command::ProgramCreate(p) => {
                    let table = interfaces.next().ok_or(EPROTO)?;
                    self.create_program(view, &p, table)?;
                }
                Command::ProgramDestroy { program } => self.backend.destroy_program(context, program),
                Command::ProgramUse { program } => self.backend.use_program(context, program),
                Command::UniformData(u) => self.upload_uniform(view, &u)?,
                Command::DrawState(d) => self.backend.draw_state(context, &d),
                Command::TextureBind { unit, target, texture } => self.backend.texture_bind(context, unit, target, texture),
                Command::TextureBindBlack { unit, target, kind } => {
                    self.backend.texture_bind_black(context, unit, target, kind)
                }
                Command::SamplerCreate { sampler } => self.backend.create_sampler(context, sampler).map_err(errno)?,
                Command::SamplerDestroy { sampler } => self.backend.destroy_sampler(context, sampler),
                // A level of detail is a float, its bits in the value word,
                // as for `TextureParam`.
                Command::SamplerParam { sampler, pname, value } if tex::param_is_float(pname) => self
                    .backend
                    .sampler_param_f(context, sampler, pname, f32::from_bits(value))
                    .map_err(errno)?,
                Command::SamplerParam { sampler, pname, value } => {
                    self.backend.sampler_param(context, sampler, pname, value).map_err(errno)?
                }
                Command::SamplerBind { unit, sampler } => self.backend.sampler_bind(context, unit, sampler),
                // A uniform block reads the other-data twin, the only type
                // WebGL 2 binds to UNIFORM_BUFFER.
                Command::UniformBufferBind { index, buffer, offset, size } => {
                    ensure_twin(&mut self.backend, stores, context, buffer, Twin::Other)?;
                    self.backend.uniform_buffer(context, index, buffer, offset, size).map_err(errno)?;
                    uniform_points |= 1 << index;
                }
                Command::Draw { mode, first, count } => {
                    let result = self.backend.draw(context, mode, first, count);
                    self.refused(result)?;
                }
                Command::DrawIndexed { mode, count, type_, buffer, offset } => {
                    // An indexed draw reads the element twin (Ruling S15).
                    ensure_twin(&mut self.backend, stores, context, buffer, Twin::Element)?;
                    let result = self.backend.draw_indexed(context, mode, count, type_, buffer, offset);
                    self.refused(result)?;
                }
                Command::AttribPointer(p) => {
                    ensure_twin(&mut self.backend, stores, context, p.buffer, Twin::Other)?;
                    self.backend.attrib_pointer(context, &p).map_err(errno)?;
                }
                Command::AttribEnable { index, enabled } => self.backend.attrib_enable(context, index, enabled),
                Command::AttribCurrent { index, value } => self.backend.attrib_current(context, index, value),
                Command::AttribIPointer(p) => {
                    ensure_twin(&mut self.backend, stores, context, p.buffer, Twin::Other)?;
                    self.backend.attrib_i_pointer(context, &p).map_err(errno)?;
                }
                Command::AttribCurrentI { index, unsigned, value } => {
                    self.backend.attrib_current_i(context, index, unsigned, value)
                }
                Command::AttribDivisor { index, divisor } => self.backend.attrib_divisor(context, index, divisor),
                Command::DrawInstanced { mode, first, count, instances } => {
                    let result = self.backend.draw_instanced(context, mode, first, count, instances);
                    self.refused(result)?;
                }
                Command::DrawIndexedInstanced { mode, count, type_, buffer, offset, instances } => {
                    ensure_twin(&mut self.backend, stores, context, buffer, Twin::Element)?;
                    let result =
                        self.backend.draw_indexed_instanced(context, mode, count, type_, buffer, offset, instances);
                    self.refused(result)?;
                }
                Command::FeedbackDraw(f) => self.feedback_draw(context, stores, &f)?,
                Command::AttribDetach { index } => self.backend.attrib_detach(context, index),
                Command::QueryBegin { target } => self.begin_query(context, target)?,
                Command::QueryEnd { target, dst } => self.end_query(view, context, target, dst)?,
                Command::RenderbufferCreate { renderbuffer } => self
                    .backend
                    .create_renderbuffer(context, renderbuffer)
                    .map_err(errno)?,
                Command::RenderbufferDestroy { renderbuffer } => {
                    self.backend.destroy_renderbuffer(context, renderbuffer)
                }
                Command::RenderbufferStorage {
                    renderbuffer,
                    internalformat,
                    width,
                    height,
                } => self
                    .backend
                    .renderbuffer_storage(context, renderbuffer, internalformat, width, height)
                    .map_err(errno)?,
                Command::FramebufferCreate { framebuffer } => self
                    .backend
                    .create_framebuffer(context, framebuffer)
                    .map_err(errno)?,
                Command::FramebufferDestroy { framebuffer } => {
                    self.backend.destroy_framebuffer(context, framebuffer)
                }
                Command::FramebufferAttach(a) => {
                    self.backend.framebuffer_attach(context, &a).map_err(errno)?
                }
                Command::FramebufferAttachLayer(a) => {
                    self.backend.framebuffer_attach_layer(context, &a).map_err(errno)?
                }
                Command::FramebufferBuffers { framebuffer, draw, read } => {
                    self.backend.framebuffer_buffers(context, framebuffer, draw, read).map_err(errno)?
                }
                Command::ClearBuffer(c) => self.backend.clear_buffer(context, &c).map_err(errno)?,
                Command::BlitFramebuffer(b) => self.backend.blit_framebuffer(context, &b).map_err(errno)?,
                Command::InvalidateFramebuffer(i) => {
                    self.backend.invalidate_framebuffer(context, &i).map_err(errno)?
                }
                Command::RenderbufferStorageMultisample(r) => {
                    self.backend.renderbuffer_storage_multisample(context, &r).map_err(errno)?
                }
                Command::FramebufferTexels(t) => self.framebuffer_texels(view, &t)?,
                Command::FramebufferBind { framebuffer } => {
                    self.backend.bind_framebuffer(context, framebuffer)
                }
                Command::SurfaceBo { surface, anchor, depth_bits, stencil_bits, samples } => {
                    let bo = view.buffer(anchor).ok_or(EPROTO)?.bo;
                    let info = *self.bos.get(&bo).ok_or(EPROTO)?;
                    let (width, height, rgb_only) = (info.width, info.height, info.rgb_only);
                    self.backend
                        .surface_bo(context, surface, bo, width, height, rgb_only, depth_bits, stencil_bits, samples)
                        .map_err(errno)?;
                }
                Command::SurfaceResolve { surface } => self.backend.surface_resolve(context, surface).map_err(errno)?,
                Command::SurfaceColor { surface, buffer } => {
                    let bo = if buffer == kgpu_stream::SURFACE_COLOR_NONE {
                        self.handed_over = true;
                        None
                    } else {
                        Some(view.buffer(buffer).ok_or(EPROTO)?.bo)
                    };
                    self.backend.surface_color(context, surface, bo).map_err(errno)?;
                }
                // A sibling of a BO with no storage reads zeros (Task 7
                // review M2): the object gets zero storage of the BO's size
                // and format instead, which nothing can write, since a
                // stream that writes the BO is refused before it runs.
                Command::TextureFromBo { texture, buffer } => {
                    let bo = view.buffer(buffer).ok_or(EPROTO)?.bo;
                    match *self.bos.get(&bo).ok_or(EPROTO)? {
                        Bo { stored: true, .. } => self.backend.texture_from_bo(context, texture, bo).map_err(errno)?,
                        Bo { width, height, rgb_only, .. } => {
                            // An image's source moves to fresh storage
                            // first, so the zeros never reach the image's
                            // shared storage (Task 12 review M1).
                            if effects.sources.contains(&index) {
                                self.backend.texture_orphan(context, texture).map_err(errno)?;
                            }
                            let format = if rgb_only { tex::RGB } else { tex::RGBA };
                            let image = TextureImage {
                                texture, face: tex::TEXTURE_2D, level: 0, internalformat: format,
                                width: width as i32, height: height as i32, format, type_: tex::UNSIGNED_BYTE,
                                buffer: tex::NO_BUFFER,
                                buffer_offset: 0,
                            };
                            self.backend.texture_image(context, &image, None).map_err(errno)?;
                        }
                    }
                }
                Command::ImageCreate(c) => {
                    let key = key_at(index)?;
                    self.backend.image_create(context, key, &c).map_err(errno)?;
                }
                // Table and offer changes: the executor's own, applied once
                // the stream has run (`commit_images`).
                Command::ImageRelease { .. } | Command::ImageExport { .. } | Command::ImageImport { .. } => {}
                // A sibling of a dead image (an import nothing offered)
                // gets zero storage of its recorded size and format, as a
                // sibling of a BO with no storage does.
                Command::TextureFromImage { texture, .. } => {
                    let key = key_at(index)?;
                    let image = lookup_image(&self.gl_images, effects, key)?;
                    if image.stored {
                        self.backend.texture_from_image(context, texture, key).map_err(errno)?;
                    } else {
                        // As for a BO with no storage: an image's source
                        // moves to fresh storage before its zeros (Task 12
                        // review M1).
                        if effects.sources.contains(&index) {
                            self.backend.texture_orphan(context, texture).map_err(errno)?;
                        }
                        let (format, type_) = images::texture_pair(&image.desc).ok_or(EPROTO)?;
                        let pair = kgpu_stream::ImageDesc { format, type_, ..image.desc };
                        let (internalformat, stored) = webgl_image(&pair);
                        let zero = TextureImage {
                            texture, face: tex::TEXTURE_2D, level: 0, internalformat,
                            width: image.desc.width, height: image.desc.height, format: stored.format,
                            type_: stored.type_,
                            buffer: tex::NO_BUFFER,
                            buffer_offset: 0,
                        };
                        self.backend.texture_image(context, &zero, None).map_err(errno)?;
                    }
                }
                Command::RenderbufferFromImage { renderbuffer, .. } => {
                    let key = key_at(index)?;
                    let image = lookup_image(&self.gl_images, effects, key)?;
                    if image.stored {
                        self.backend.renderbuffer_from_image(context, renderbuffer, key).map_err(errno)?;
                    } else {
                        let format = images::renderbuffer_format(&image.desc).ok_or(EPROTO)?;
                        self.backend
                            .renderbuffer_storage(context, renderbuffer, format, image.desc.width, image.desc.height)
                            .map_err(errno)?;
                    }
                }
                Command::TextureOrphan { texture } => self.backend.texture_orphan(context, texture).map_err(errno)?,
                Command::RequireEs3Limits => self.check_es3_limits()?,
                // The kept image in WebGL 2's spelling, as for a
                // `TextureImage` (stream version 23: a half-float RGB,
                // luminance or alpha image is stored RGBA, and a red,
                // red-green or half-float one sized).
                Command::TextureKeep(k) => {
                    let (internalformat, desc) = webgl_image(&k.desc);
                    let k = kgpu_stream::TextureKeep { desc, ..k };
                    self.backend.texture_keep(context, &k, internalformat).map_err(errno)?
                }
                Command::RenderbufferFromBo { renderbuffer, buffer } => {
                    let bo = view.buffer(buffer).ok_or(EPROTO)?.bo;
                    match *self.bos.get(&bo).ok_or(EPROTO)? {
                        Bo { stored: true, .. } => {
                            self.backend.renderbuffer_from_bo(context, renderbuffer, bo).map_err(errno)?
                        }
                        Bo { width, height, rgb_only, .. } => {
                            let format = if rgb_only { fb::RGB8 } else { fb::RGBA8 };
                            self.backend
                                .renderbuffer_storage(context, renderbuffer, format, width as i32, height as i32)
                                .map_err(errno)?;
                        }
                    }
                }
            }
            // A binding serves the next draw only (`UniformBufferBind`):
            // a buffer WebGL 2 holds at a uniform buffer point may not be
            // bound for transform feedback at the same time, and the guest
            // driver sends each draw's bindings with it.
            if draws {
                self.unbind_uniform_buffers(context, &mut uniform_points);
            }
        }
        self.unbind_uniform_buffers(context, &mut uniform_points);
        Ok(())
    }

    /// A segment id no segment of any context has (module docs).
    fn new_segment(&mut self) -> u32 {
        let mut id = self.next_segment;
        while id == 0 || self.segment_ids.contains(&id) {
            id = id.wrapping_add(1);
        }
        self.next_segment = id.wrapping_add(1);
        self.segment_ids.insert(id);
        id
    }

    /// Deletes ended segment `segment` of `context` on the platform.
    fn delete_segment(&mut self, context: u32, segment: u32) {
        self.backend.query_delete(context, segment);
        self.segment_ids.remove(&segment);
    }

    /// `QueryBegin`: the query of `target` is active from here, with no
    /// segment until the context's next draw (`open_segments`).
    fn begin_query(&mut self, context: u32, target: u32) -> Result<(), i32> {
        let i = query::index(target).ok_or(EPROTO)?;
        let Some(State::Live(live)) = self.contexts.get_mut(&context) else { return Err(EPROTO) };
        // `apply_query` found the target free, as the stream leaves it.
        if live.queries[i].replace(ActiveQuery::default()).is_some() {
            return Err(EPROTO);
        }
        Ok(())
    }

    /// `QueryEnd`: the query of `target` ends with its open segment, if
    /// any; its result joins the batch's (`results`), or with no
    /// destination its segments go.
    fn end_query(&mut self, view: &SubmissionView<'_>, context: u32, target: u32, dst: u32) -> Result<(), i32> {
        let i = query::index(target).ok_or(EPROTO)?;
        let dst = match dst {
            query::NO_RESULT => None,
            dst => Some(read_target(view, dst, u64::from(query::RESULT_BYTES))?),
        };
        self.results.try_reserve(1).map_err(|_| ENOMEM)?;
        let Some(State::Live(live)) = self.contexts.get_mut(&context) else { return Err(EPROTO) };
        let mut q = live.queries[i].take().ok_or(EPROTO)?;
        if let Some(segment) = q.open.take() {
            self.backend.query_end(context, target);
            q.segments.push(segment);
        }
        match dst {
            Some(dst) => self.results.push(PendingResult { context, dst, passed: q.passed, segments: q.segments }),
            None => {
                for segment in q.segments {
                    self.delete_segment(context, segment);
                }
            }
        }
        Ok(())
    }

    /// Before a draw of `context`: each of its active queries with no
    /// open segment gets one, begun on the platform (module docs). A
    /// refusal is the context's (`EPROTO`, `EIO` if the renderer was lost).
    fn open_segments(&mut self, context: u32) -> Result<(), i32> {
        if self.segments_open.is_some_and(|c| c != context) {
            self.close_segments();
        }
        for (i, &target) in query::TARGETS.iter().enumerate() {
            let Some(State::Live(live)) = self.contexts.get(&context) else { return Err(EPROTO) };
            if !live.queries[i].as_ref().is_some_and(|q| q.open.is_none()) {
                continue;
            }
            let segment = self.new_segment();
            if let Err(status) = self.backend.query_begin(context, segment, target) {
                self.segment_ids.remove(&segment);
                return self.refused(Err(status));
            }
            if let Some(State::Live(live)) = self.contexts.get_mut(&context) {
                if let Some(q) = live.queries[i].as_mut() {
                    q.open = Some(segment);
                }
            }
            self.segments_open = Some(context);
        }
        Ok(())
    }

    /// Ends every segment the platform has active: each belongs to an
    /// active query of `segments_open`'s context, and joins its ended
    /// segments.
    fn close_segments(&mut self) {
        let Some(context) = self.segments_open.take() else { return };
        let Some(State::Live(live)) = self.contexts.get_mut(&context) else { return };
        for (i, q) in live.queries.iter_mut().enumerate() {
            if let Some(segment) = q.as_mut().and_then(|q| q.open.take()) {
                self.backend.query_end(context, query::TARGETS[i]);
                q.as_mut().expect("open above").segments.push(segment);
            }
        }
    }

    /// `context` faulted or was destroyed: its active queries end, and
    /// they and every result of it not yet posted go, with their segments.
    /// Nothing will read them (a faulted context's guest learns only of
    /// the loss).
    fn forget_queries(&mut self, context: u32) {
        if self.segments_open == Some(context) {
            self.close_segments();
        }
        let mut segments = Vec::new();
        if let Some(State::Live(live)) = self.contexts.get_mut(&context) {
            for q in live.queries.iter_mut().filter_map(Option::take) {
                segments.extend(q.segments);
            }
        }
        let mut dropped = Vec::new();
        let ours = |r: &PendingResult| r.context == context;
        for results in core::iter::once(&mut self.results).chain(self.fenced.iter_mut().map(|b| &mut b.results)) {
            if results.iter().any(ours) {
                let (gone, kept) = core::mem::take(results).into_iter().partition(ours);
                *results = kept;
                dropped.extend::<Vec<PendingResult>>(gone);
            }
        }
        segments.extend(dropped.into_iter().flat_map(|r| r.segments));
        for segment in segments {
            self.delete_segment(context, segment);
        }
    }

    /// Deletes the segments of results nothing will post.
    fn delete_results(&mut self, results: Vec<PendingResult>) {
        for r in results {
            for segment in r.segments {
                self.delete_segment(r.context, segment);
            }
        }
    }

    /// Posts the front fenced batch's query results, in order, each once
    /// the platform has answered every segment it still needs (the first
    /// that passed answers the rest). `Ok(true)` when none is left, so the
    /// batch may retire; `Ok(false)` while a segment is unanswered; `Err`
    /// when the platform cannot answer (`query_failed`).
    fn post_results(&mut self) -> Result<bool, i32> {
        self.issued();
        loop {
            let Some(result) = self.fenced.front_mut().and_then(|b| b.results.first_mut()) else { return Ok(true) };
            let context = result.context;
            while let Some(&segment) = result.segments.first() {
                if !result.passed {
                    match self.backend.query_result(context, segment) {
                        backend::QUERY_PENDING => return Ok(false),
                        backend::QUERY_NONE => {}
                        backend::QUERY_PASSED => result.passed = true,
                        status if status < 0 => return Err(status),
                        _ => return Err(EPROTO),
                    }
                }
                self.backend.query_delete(context, segment);
                self.segment_ids.remove(&segment);
                result.segments.remove(0);
            }
            let (dst, bytes) = (result.dst, u32::from(result.passed).to_le_bytes());
            self.backend.post_readback(context, dst, &bytes)?;
            self.fenced.front_mut().expect("the result's batch").results.remove(0);
        }
    }

    /// Whether an active query holds ended segments `fold_active` may
    /// answer.
    fn unfolded(&self) -> bool {
        self.contexts.values().any(|state| match state {
            State::Live(live) => live.queries.iter().flatten().any(|q| !q.segments.is_empty()),
            State::Lost => false,
        })
    }

    /// Folds the answered ended segments of every active query into it,
    /// oldest first, deleting them: a query active across many runs keeps
    /// only the segments the GPU has not answered yet.
    fn fold_active(&mut self) -> Result<(), i32> {
        self.issued();
        for (&context, state) in self.contexts.iter_mut() {
            let State::Live(live) = state else { continue };
            for q in live.queries.iter_mut().flatten() {
                while let Some(&segment) = q.segments.first() {
                    if !q.passed {
                        match self.backend.query_result(context, segment) {
                            backend::QUERY_PENDING => break,
                            backend::QUERY_NONE => {}
                            backend::QUERY_PASSED => q.passed = true,
                            status if status < 0 => return Err(status),
                            _ => return Err(EPROTO),
                        }
                    }
                    self.backend.query_delete(context, segment);
                    self.segment_ids.remove(&segment);
                    q.segments.remove(0);
                }
            }
        }
        Ok(())
    }

    /// The platform could not answer a query segment or take a result:
    /// a lost renderer loses every context, as a lost fence does; anything
    /// else is a shell or executor defect, which faults the device.
    fn query_failed(&mut self, status: i32) {
        if self.backend.is_lost() {
            self.lose_all(EIO, &[]);
            return;
        }
        self.backend.diag(&alloc::format!("kgpu: an occlusion query result failed: {}", errno_name(status)));
        self.device_fault = true;
    }

    /// Binds nothing at each uniform buffer binding point in `points` (by
    /// bit), and empties it.
    fn unbind_uniform_buffers(&mut self, context: u32, points: &mut u32) {
        while *points != 0 {
            let index = points.trailing_zeros();
            *points &= *points - 1;
            // Binding nothing is no refusal the platform can make.
            let _ = self.backend.uniform_buffer(context, index, 0, 0, 0);
        }
    }

    /// One uniform upload (module docs): its values, inline or read once
    /// from their READ entry into executor memory, to the backend.
    fn upload_uniform(&mut self, view: &SubmissionView<'_>, u: &kgpu_stream::UniformData) -> Result<(), i32> {
        // `check` validated the type, count and source.
        let values = uni::values(u.type_, u.count).ok_or(EINVAL)? as usize;
        let context = view.header.context;
        if u.src == uni::INLINE {
            let result = self.backend.uniform(context, u.program, u.location, u.type_, u.count, &u.data[..values]);
            return self.refused(result);
        }
        let mut src = Vec::new();
        covering_at(view, u.src, u.src_offset, 4 * values as u64, &mut src)?;
        // One copy: the guest's bytes land in the words themselves, which
        // are then read as little-endian in place.
        let mut words: Vec<u32> = Vec::new();
        words.try_reserve_exact(values).map_err(|_| ENOMEM)?;
        words.resize(values, 0);
        // SAFETY: the words' storage, as bytes, for the length of the read.
        let bytes = unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), 4 * values) };
        self.backend.read_guest(&src, bytes).map_err(errno)?;
        for w in &mut words {
            *w = u32::from_le(*w);
        }
        let result = self.backend.uniform(context, u.program, u.location, u.type_, u.count, &words);
        self.refused(result)
    }

    /// A platform refusal of a call the executor checked: a driver or
    /// executor defect, `EPROTO`, or `EIO` if the renderer was lost.
    fn refused(&self, result: Result<(), i32>) -> Result<(), i32> {
        match result {
            Ok(()) => Ok(()),
            Err(_) if self.backend.is_lost() => Err(EIO),
            Err(_) => Err(EPROTO),
        }
    }

    /// Runs a `ReadPixelsToBuffer` (module docs): into the buffer's
    /// other-data twin, in one platform read when its rows are tight and
    /// bottom up, else one read a row, then into its element twin, if it
    /// has one, by a seed.
    fn read_to_buffer(&mut self, context: u32, stores: &mut Stores, r: &kgpu_stream::ReadPixelsToBuffer) -> Result<(), i32> {
        let (row, _) = pack_row(r)?;
        if row == 0 || r.h == 0 {
            return Ok(());
        }
        ensure_twin(&mut self.backend, stores, context, r.buffer, Twin::Other)?;
        if !r.flip && u64::from(r.stride) == row {
            self.backend
                .read_pixels_to_buffer(context, r.x, r.y, r.w, r.h, r.type_, r.buffer, r.offset)
                .map_err(errno)?;
        } else {
            // Validation bounded every row's offset by the store's size.
            for j in 0..r.h {
                let at = if r.flip { r.h - 1 - j } else { j };
                let offset = r.offset + at as u32 * r.stride;
                self.backend
                    .read_pixels_to_buffer(context, r.x, r.y + j, r.w, 1, r.type_, r.buffer, offset)
                    .map_err(errno)?;
            }
        }
        let store = *stores.get(&r.buffer).ok_or(ENOENT)?;
        if store.twins[Twin::Element as usize] {
            self.backend.seed_buffer(context, r.buffer, Twin::Other, store.size, webgl_usage(store.usage)).map_err(errno)?;
        }
        Ok(())
    }

    /// Runs a `FeedbackDraw` (module docs): binds each range of the
    /// buffers' other-data twins, the only type WebGL 2 binds to
    /// `TRANSFORM_FEEDBACK_BUFFER`, draws while capturing, unbinds them
    /// whether the platform drew or not, then seeds each element twin
    /// from the store the capture wrote, so both still hold one store.
    fn feedback_draw(&mut self, context: u32, stores: &mut Stores, f: &kgpu_stream::FeedbackDraw) -> Result<(), i32> {
        let ranges = &f.ranges[..f.points()];
        // Every twin is made and seeded before any range binds, since
        // seeding binds the buffer to a copy target, which WebGL 2 refuses
        // for a buffer bound for capture.
        for r in ranges {
            ensure_twin(&mut self.backend, stores, context, r.buffer, Twin::Other)?;
        }
        for (index, r) in ranges.iter().enumerate() {
            self.backend.feedback_range(context, index as u32, r.buffer, r.offset, r.size).map_err(errno)?;
        }
        let drawn = self.backend.feedback_draw(context, f.mode, f.first, f.count, f.instances, f.discard);
        for index in 0..ranges.len() {
            self.backend.feedback_range(context, index as u32, 0, 0, 0).map_err(errno)?;
        }
        self.refused(drawn)?;
        for r in ranges {
            let store = *stores.get(&r.buffer).ok_or(ENOENT)?;
            if store.twins[Twin::Element as usize] {
                self.backend
                    .seed_buffer(context, r.buffer, Twin::Other, store.size, webgl_usage(store.usage))
                    .map_err(errno)?;
            }
        }
        Ok(())
    }

    /// Compiles and links one program on the platform (module docs): a
    /// refusal is `EPROTO`, or `EIO` if the renderer was lost meanwhile.
    fn create_program(&mut self, view: &SubmissionView<'_>, p: &kgpu_stream::ProgramCreate, table: &[u8]) -> Result<(), i32> {
        let (mut vertex, mut fragment) = (Vec::new(), Vec::new());
        covering(view, p.vertex, entry_len(view, p.vertex)?, &mut vertex)?;
        covering(view, p.fragment, entry_len(view, p.fragment)?, &mut fragment)?;
        let table = prog::Interface::parse(table, p.attributes, p.uniforms, p.varyings, p.blocks).ok_or(EINVAL)?;
        let mut attributes = Vec::new();
        let mut uniforms = Vec::new();
        let mut varyings = Vec::new();
        let mut blocks = Vec::new();
        attributes.try_reserve_exact(p.attributes as usize).map_err(|_| ENOMEM)?;
        uniforms.try_reserve_exact(p.uniforms as usize).map_err(|_| ENOMEM)?;
        varyings.try_reserve_exact(p.varyings as usize).map_err(|_| ENOMEM)?;
        blocks.try_reserve_exact(p.blocks as usize).map_err(|_| ENOMEM)?;
        attributes.extend(table.attributes());
        uniforms.extend(table.uniforms().map(|(location, name, _)| (location, name)));
        varyings.extend(table.varyings());
        blocks.extend(table.blocks());
        let program = backend::ProgramSource {
            vertex: &vertex,
            fragment: &fragment,
            attributes: &attributes,
            uniforms: &uniforms,
            varyings: &varyings,
            mode: p.mode,
            blocks: &blocks,
        };
        let result = self.backend.create_program(view.header.context, p.program, &program);
        self.branch_check()?;
        match result {
            Ok(()) => Ok(()),
            Err(_) if self.backend.is_lost() => Err(EIO),
            Err(_) => Err(EPROTO),
        }
    }

    /// A sub-copy: one platform copy when no component changes size, else
    /// a blit or a copy through executor memory (module docs).
    fn copy_sub(&mut self, context: u32, t: &TextureCopySub) -> Result<(), i32> {
        // A flipped copy (stream version 18) is never WebGL's copy, which
        // cannot reverse rows: a blit with reversed destination y for RGB
        // and RGBA images, else rows reversed through executor memory.
        if !t.flip_y && !tex::copy_converts((t.source_format, t.source_type), (t.format, t.type_)) {
            return self.backend.texture_copy_sub(context, t).map_err(errno);
        }
        if matches!(t.format, tex::RGB | tex::RGBA) {
            let result = self.backend.texture_blit_sub(context, t);
            // The fallback is decided on the probe's result, so the run
            // is checked first (ruling G4).
            self.branch_check()?;
            match result {
                Ok(()) => return Ok(()),
                // The image cannot be a blit target; nothing was written.
                Err(ENOTSUP) => {}
                Err(status) => return Err(errno(status)),
            }
        }
        self.copy_sub_through_memory(context, t, None)
    }

    /// `glCopyTexSubImage3D` into one layer of a 3D or 2D array image: one
    /// platform copy when no component changes size and no row reverses,
    /// else through executor memory (WebGL 2 blits into no layer of these
    /// targets without a framebuffer of their own).
    fn copy_sub_layer(&mut self, context: u32, t: &TexCopySub) -> Result<(), i32> {
        if !t.flip_y && !tex::copy_converts((t.source_format, t.source_type), (t.format, t.type_)) {
            return self.backend.tex_copy_sub_3d(context, t).map_err(errno);
        }
        let copy = TextureCopySub {
            texture: t.texture, face: t.target, level: t.level, xoffset: t.xoffset, yoffset: t.yoffset, x: t.x,
            y: t.y, width: t.width, height: t.height, format: t.format, type_: t.type_,
            source_format: t.source_format, source_type: t.source_type, flip_y: t.flip_y,
        };
        self.copy_sub_through_memory(context, &copy, Some(t.zoffset))
    }

    /// `glCopyTexImage2D` from a window surface (`COPY_FLIP_Y`, stream
    /// version 18, ruling G9): the image is specified empty, then filled by
    /// a flipped sub-copy of the whole rectangle. The source is read as
    /// RGBA8 in either path, so its pair is given as RGBA. A sized image
    /// (`copy_format_ok`) is its base format's unsigned bytes.
    fn copy_flipped(&mut self, context: u32, t: &kgpu_stream::TextureCopy) -> Result<(), i32> {
        let (internalformat, format) = match tex::sized(t.internalformat) {
            Some(s) => (s.internalformat, s.base),
            None => (tex::internal_format(t.internalformat, tex::UNSIGNED_BYTE), t.internalformat),
        };
        let image = TextureImage {
            texture: t.texture, face: t.face, level: t.level, internalformat,
            width: t.width, height: t.height, format, type_: tex::UNSIGNED_BYTE,
            buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        };
        self.backend.texture_image(context, &image, None).map_err(errno)?;
        self.copy_sub(context, &TextureCopySub {
            texture: t.texture, face: t.face, level: t.level, xoffset: 0, yoffset: 0, x: t.x, y: t.y,
            width: t.width, height: t.height, format, type_: tex::UNSIGNED_BYTE,
            source_format: tex::RGBA, source_type: tex::UNSIGNED_BYTE, flip_y: true,
        })
    }

    /// `glCopyTexImage2D` into a `GL_EXT_texture_rg` image (stream version
    /// 22): the image is specified empty (`R8` or `RG8`), then filled
    /// through executor memory, which takes any fixed-point source.
    fn copy_rg(&mut self, context: u32, t: &kgpu_stream::TextureCopy) -> Result<(), i32> {
        let image = TextureImage {
            texture: t.texture, face: t.face, level: t.level,
            internalformat: tex::internal_format(t.internalformat, tex::UNSIGNED_BYTE),
            width: t.width, height: t.height, format: t.internalformat, type_: tex::UNSIGNED_BYTE,
            buffer: tex::NO_BUFFER,
            buffer_offset: 0,
        };
        self.backend.texture_image(context, &image, None).map_err(errno)?;
        self.copy_sub_through_memory(context, &TextureCopySub {
            texture: t.texture, face: t.face, level: t.level, xoffset: 0, yoffset: 0, x: t.x, y: t.y,
            width: t.width, height: t.height, format: t.internalformat, type_: tex::UNSIGNED_BYTE,
            source_format: tex::RGBA, source_type: tex::UNSIGNED_BYTE, flip_y: false,
        }, None)
    }

    /// Reads the copy's source rows as RGBA8 into executor memory, converts
    /// them to the image's pair and uploads them, `COPY_CHUNK_BYTES` of
    /// RGBA8 at a time. Rows run bottom to top, as GL reads and uploads;
    /// a flipped copy's chunk of source rows `[row, row + n)` lands at
    /// destination rows `[height - row - n, height - row)` in reverse.
    /// With `layer`, `t.face` is a 3D or 2D array target and the rows land
    /// in that layer of its image.
    fn copy_sub_through_memory(&mut self, context: u32, t: &TextureCopySub, layer: Option<i32>) -> Result<(), i32> {
        let bpp = tex::bytes_per_pixel(t.format, t.type_).ok_or(EINVAL)? as usize;
        let (width, height) = (t.width as usize, t.height as usize);
        if width == 0 || height == 0 {
            return Ok(());
        }
        let rows_per_chunk = (COPY_CHUNK_BYTES / (width * 4)).clamp(1, height);
        let mut rgba = Vec::new();
        let mut out = Vec::new();
        rgba.try_reserve_exact(rows_per_chunk * width * 4).map_err(|_| ENOMEM)?;
        out.try_reserve_exact(rows_per_chunk * width * bpp).map_err(|_| ENOMEM)?;
        rgba.resize(rows_per_chunk * width * 4, 0);
        out.resize(rows_per_chunk * width * bpp, 0);
        let mut row = 0;
        while row < height {
            let rows = rows_per_chunk.min(height - row);
            // `row` is below `height`, an i32, so these fit.
            let (y, yoffset, n) = (t.y + row as i32, t.yoffset + row as i32, rows as i32);
            let src = &mut rgba[..rows * width * 4];
            let result = self.backend.read_rgba8(context, t.x, y, t.width, n, src);
            // The rows are converted and uploaded: checked first.
            self.branch_check()?;
            result.map_err(errno)?;
            let dst = &mut out[..rows * width * bpp];
            for (px, o) in src.chunks_exact(4).zip(dst.chunks_exact_mut(bpp)) {
                tex::pack_rgba8(&[px[0], px[1], px[2], px[3]], t.format, t.type_, o);
            }
            let yoffset = if t.flip_y {
                // Reverse the chunk's rows in place, then place it.
                let line = width * bpp;
                for r in 0..rows / 2 {
                    let (top, bottom) = dst.split_at_mut((rows - 1 - r) * line);
                    top[r * line..(r + 1) * line].swap_with_slice(&mut bottom[..line]);
                }
                t.yoffset + (height - row - rows) as i32
            } else {
                yoffset
            };
            if let Some(z) = layer {
                let sub = TexSubImage {
                    texture: t.texture, target: t.face, level: t.level, x: t.xoffset, y: yoffset, z,
                    width: t.width, height: n, depth: 1, format: t.format, type_: t.type_, buffer: 0,
                    buffer_offset: 0,
                };
                self.backend.tex_sub_image_3d_bytes(context, &sub, dst).map_err(errno)?;
            } else {
                let sub = TextureSubImage {
                    texture: t.texture,
                    face: t.face,
                    level: t.level,
                    x: t.xoffset,
                    y: yoffset,
                    width: t.width,
                    height: n,
                    format: t.format,
                    type_: t.type_,
                    buffer: 0,
                    buffer_offset: 0,
                };
                self.backend.texture_sub_image_bytes(context, &sub, dst).map_err(errno)?;
            }
            row += rows;
        }
        Ok(())
    }

    /// Hands each field the block sets to the backend, in layout order.
    fn set_state(&mut self, context: u32, block: &StateBlock) {
        let b = &mut self.backend;
        if let Some([x, y, w, h]) = block.scissor_box {
            b.scissor(context, x, y, w, h);
        }
        if let Some(on) = block.scissor_test {
            b.set_enabled(context, backend::CAP_SCISSOR_TEST, on);
        }
        if let Some(on) = block.dither {
            b.set_enabled(context, backend::CAP_DITHER, on);
        }
        if let Some(rgba) = block.color_mask {
            b.color_mask(context, rgba);
        }
        if let Some(on) = block.depth_mask {
            b.depth_mask(context, on);
        }
        if let Some([front, back]) = block.stencil_mask {
            b.stencil_mask(context, front, back);
        }
        if let Some(depth) = block.clear_depth {
            b.clear_depth(context, depth);
        }
        if let Some(stencil) = block.clear_stencil {
            b.clear_stencil(context, stencil);
        }
    }

    /// Fault `context` (if it exists) and answer `ContextLost`, which also
    /// covers its submits still waiting for a fence: their `Retired`
    /// answers are dropped.
    fn fault(&mut self, context: u32, seqno: u64, status: i32) -> Completion {
        self.forget_queries(context);
        if let Some(state) = self.contexts.get_mut(&context) {
            let live = matches!(state, State::Live(_));
            let mut table = images::ContextImages::default();
            if let State::Live(live) = state {
                self.persistent -= live.footprint;
                self.ends_in_read = false;
                self.backend.destroy_context(context);
                table = core::mem::take(&mut live.images);
            }
            *state = State::Lost;
            if live {
                self.drop_context_images(context, &table);
                // The deletion is the context's last work, after its run's
                // check: a refusal in it belongs to no context.
                let status = self.check();
                self.device_checked(status);
                self.backend.release_bindings();
            }
        }
        self.open.retain(|&(c, _)| c != context);
        for batch in &mut self.fenced {
            batch.retire.retain(|&(c, _)| c != context);
        }
        self.ready
            .retain(|done| !(done.kind == CompletionKind::Retired && done.context == context));
        Completion {
            kind: CompletionKind::ContextLost,
            context,
            seqno,
            status,
            aux: 0,
            time_us: 0,
        }
    }
}

/// The errno's name, for diagnostics.
fn errno_name(status: i32) -> &'static str {
    match status {
        ENOMEM => "ENOMEM",
        EPROTO => "EPROTO",
        EIO => "EIO",
        // Validation's answers to a record it refuses (`plan`).
        EINVAL => "EINVAL",
        ENOENT => "ENOENT",
        EEXIST => "EEXIST",
        ENOSPC => "ENOSPC",
        _ => "error",
    }
}

fn completion(kind: CompletionKind, h: SubmissionHeader, status: i32) -> Completion {
    Completion {
        kind,
        context: h.context,
        seqno: h.seqno,
        status,
        aux: 0,
        time_us: 0,
    }
}

/// A backend failure is always a failure: a non-negative "error" becomes
/// `EIO` rather than reading as success on the kernel side.
fn errno(status: i32) -> i32 {
    if status < 0 { status } else { EIO }
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn le_u64(b: &[u8], at: usize) -> Option<u64> {
    let s = b.get(at..at.checked_add(8)?)?;
    let mut a = [0u8; 8];
    a.copy_from_slice(s);
    Some(u64::from_le_bytes(a))
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn pixel_bytes(w: i32, h: i32) -> Result<u64, i32> {
    if w < 0 || h < 0 {
        return Err(EINVAL);
    }
    // Two non-negative i32s times 4 fit in u64.
    Ok(w as u64 * h as u64 * 4)
}

/// The bytes a `ReadPixels` of `type_` writes: RGBA bytes, RGBA floats
/// (stream version 21) at four times the size, or one of OpenGL ES 3.0's
/// pairs (version 24, `fb::read_pixel_bytes`).
fn read_bytes(w: i32, h: i32, type_: u32) -> Result<u64, i32> {
    let bytes = fb::read_pixel_bytes(type_).ok_or(EINVAL)?;
    Ok(pixel_bytes(w, h)? / 4 * u64::from(bytes))
}

/// The bytes of one row of a `ReadPixelsToBuffer` and its unit's size
/// (`fb::read_unit`): a byte, or a 32-bit component or packed pixel.
fn pack_row(r: &kgpu_stream::ReadPixelsToBuffer) -> Result<(u64, u32), i32> {
    let unit = fb::read_unit(r.type_).ok_or(EINVAL)?;
    let bytes = fb::read_pixel_bytes(r.type_).ok_or(EINVAL)?;
    Ok((pixel_bytes(r.w, 1)? / 4 * u64::from(bytes), unit))
}

/// The end of the store bytes a `ReadPixelsToBuffer` writes: its offset
/// when it reads nothing.
fn pack_end(r: &kgpu_stream::ReadPixelsToBuffer) -> Result<u64, i32> {
    let (row, _) = pack_row(r)?;
    pixel_bytes(1, r.h)?;
    if row == 0 || r.h == 0 {
        return Ok(u64::from(r.offset));
    }
    Ok(u64::from(r.offset) + (r.h as u64 - 1) * u64::from(r.stride) + row)
}

/// The planned commands, the surface table they leave, and each other
/// table if they change it.
struct Planned {
    commands: Vec<Command>,
    /// The source of each `TextureCopy` of `commands`, in order.
    copies: Vec<CopySource>,
    /// The stream's version (`kgpu_stream::Decoded::version`).
    version: u16,
    surfaces: Surfaces,
    textures: Option<Textures>,
    buffers: Option<Buffers>,
    renderbuffers: Option<Renderbuffers>,
    framebuffers: Option<Framebuffers>,
    programs: Option<Programs>,
    samplers: Option<Samplers>,
    bo_surfaces: Option<BoSurfaces>,
    siblings: Option<Siblings>,
    units: Units,
    /// The BOs the stream's commands write (zero on fault, ruling G4).
    writes: Vec<u32>,
    /// The window depth, stencil and multisampled storage it makes (`BoPlan::depth`).
    depth: Vec<WindowStorageKey>,
    /// The image table it leaves, if changed, and its device effects.
    images: Option<images::ContextImages>,
    image_effects: ImageEffects,
}

/// What a stream does to the device's images, applied once it has run
/// (`images::ImagePlan`).
#[derive(Default)]
struct ImageEffects {
    next_key: u32,
    created: Vec<(u32, images::GlImage)>,
    refs: Vec<(u32, i32)>,
    taken: Vec<usize>,
    offers: Vec<images::Offer>,
    resolved: Vec<(usize, u32)>,
    /// `images::ImagePlan::sources`.
    sources: Vec<usize>,
}

/// Device image `key`, committed or made by the stream being run.
fn lookup_image(
    gl_images: &BTreeMap<u32, images::GlImage>,
    effects: &ImageEffects,
    key: u32,
) -> Result<images::GlImage, i32> {
    gl_images
        .get(&key)
        .copied()
        .or_else(|| effects.created.iter().find(|(k, _)| *k == key).map(|(_, i)| *i))
        .ok_or(EPROTO)
}

/// The table a `Cow` holds if it was changed.
fn changed<T: Clone>(table: Cow<'_, T>) -> Option<T> {
    match table {
        Cow::Borrowed(_) => None,
        Cow::Owned(table) => Some(table),
    }
}

/// What part of a stream `plan` refused, for the executor's diagnostic
/// (the guest sees only a faulted context, slice 6 Task 5).
#[derive(Clone, Copy, Debug, PartialEq)]
enum PlanCause {
    /// Before planning began.
    Stream,
    /// The stream is longer than `KGPU_MAX_STREAM`.
    Length,
    /// The record's stream extents do not describe the stream's length.
    Extents,
    /// The stream header: undecodable, or a reserved field, context or
    /// length that disagrees with the submission.
    Header(Option<kgpu_stream::StreamError>),
    /// More records than `kgpu_stream::MAX_RECORDS`.
    Records,
    /// Record `index` (from 0): undecodable, or refused by validation.
    Record { index: u32, error: Option<kgpu_stream::StreamError> },
}

impl core::fmt::Display for PlanCause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PlanCause::Stream => f.write_str("the stream"),
            PlanCause::Length => f.write_str("the stream is longer than KGPU_MAX_STREAM"),
            PlanCause::Extents => f.write_str("the stream extents do not add up to the stream's length"),
            PlanCause::Header(Some(error)) => write!(f, "the stream header does not decode ({error:?})"),
            PlanCause::Header(None) => {
                f.write_str("the stream header's reserved field, context or length disagrees with the submission")
            }
            PlanCause::Records => f.write_str("the stream has more records than MAX_RECORDS"),
            PlanCause::Record { index, error: Some(error) } => write!(f, "record {index} does not decode ({error:?})"),
            PlanCause::Record { index, error: None } => write!(f, "record {index} was refused"),
        }
    }
}

/// Decode and validate a whole stream into commands, or refuse it.
/// `live` holds the context's tables before the stream; the tables the
/// stream leaves are returned for the caller to keep once it has run.
fn plan(
    view: &SubmissionView<'_>,
    stream: &[u8],
    live: &Live,
    bos: &BTreeMap<u32, Bo>,
    device: &images::Device<'_>,
    next_key: u32,
    cause: &mut PlanCause,
) -> Result<Planned, i32> {
    let mut image_plan = images::ImagePlan {
        table: Cow::Borrowed(&live.images),
        next_key,
        created: Vec::new(),
        refs: Vec::new(),
        taken: Vec::new(),
        offers: Vec::new(),
        resolved: Vec::new(),
        orphan: None,
        sources: Vec::new(),
    };
    let mut surfaces = live.surfaces;
    let mut bo_plan = BoPlan {
        bo_surfaces: Cow::Borrowed(&live.bo_surfaces),
        siblings: Cow::Borrowed(&live.siblings),
        units: live.units,
        writes: Vec::new(),
        depth: Vec::new(),
    };
    let mut textures = Cow::Borrowed(&live.textures);
    let mut buffers = Cow::Borrowed(&live.buffers);
    let mut renderbuffers = Cow::Borrowed(&live.renderbuffers);
    let mut framebuffers = Cow::Borrowed(&live.framebuffers);
    let mut programs = Cow::Borrowed(&live.programs);
    let mut samplers = Cow::Borrowed(&live.samplers);
    let mut active = live.queries.each_ref().map(Option::is_some);
    let mut interface_bytes = 0;
    *cause = PlanCause::Length;
    if stream.len() > KGPU_MAX_STREAM as usize {
        return Err(EPROTO);
    }
    *cause = PlanCause::Extents;
    let mut described: u64 = 0;
    for i in 0..view.stream_extent_count() {
        let extent = view.stream_extent(i).ok_or(EPROTO)?;
        described = described.checked_add(u64::from(extent.len)).ok_or(EPROTO)?;
    }
    if described != stream.len() as u64 {
        return Err(EPROTO);
    }
    let decoded = kgpu_stream::decode(stream).map_err(|error| {
        *cause = PlanCause::Header(Some(error));
        EPROTO
    })?;
    *cause = PlanCause::Header(None);
    // `decode` has checked the header is present, so these reads succeed.
    let reserved = le_u16(stream, 6).ok_or(EPROTO)?;
    let record_bytes = le_u32(stream, 12).ok_or(EPROTO)?;
    if reserved != 0
        || decoded.context != view.header.context
        || STREAM_HEADER_SIZE as u64 + u64::from(record_bytes) != stream.len() as u64
    {
        return Err(EPROTO);
    }
    let mut commands = Vec::new();
    let mut copies = Vec::new();
    let mut records: u32 = 0;
    for item in decoded.records {
        // Stream version 20: the plan of a stream is bounded by its record
        // count (`kgpu_stream::MAX_RECORDS`), so it fits executor memory.
        records += 1;
        *cause = PlanCause::Record { index: records - 1, error: None };
        if records > kgpu_stream::MAX_RECORDS {
            *cause = PlanCause::Records;
            return Err(EPROTO);
        }
        // `decode` refuses every record flag but `COPY_FLIP_Y` on the two
        // copies (stream version 18), which the command carries.
        let command = item.map_err(|error| {
            *cause = PlanCause::Record { index: records - 1, error: Some(error) };
            EPROTO
        })?;
        check(view, &command, decoded.version)?;
        surfaces.apply(&command, framebuffers.bound != 0)?;
        apply_texture(&mut textures, &command)?;
        apply_buffer(&mut buffers, &command, decoded.version)?;
        apply_framebuffer(&mut renderbuffers, &mut framebuffers, &textures, &command, decoded.version, &mut commands)?;
        apply_program(&mut programs, view, &command, &mut interface_bytes)?;
        apply_sampler(&mut samplers, &command)?;
        apply_query(&mut active, &command)?;
        let storage = storage_object(&command);
        let identity = |bo_plan: &BoPlan<'_>, image_plan: &images::ImagePlan<'_>, object| {
            (sibling_bo(bo_plan, object), image_plan.role(object))
        };
        let before = storage.map(|object| identity(&bo_plan, &image_plan, object));
        apply_bo(&mut bo_plan, view, &command, bos, &surfaces, &textures, &renderbuffers, &framebuffers)?;
        let bo_sibling = |object| sibling_bo(&bo_plan, object).is_some();
        images::apply_image(
            &mut image_plan, device, view.header.context, commands.len(), &command, &textures, &renderbuffers,
            &bo_sibling,
        )?;
        if let Command::TextureCopy(_) = command {
            copies.try_reserve(1).map_err(|_| ENOMEM)?;
            copies.push(CopySource::of(&framebuffers));
        }
        commands.try_reserve(1).map_err(|_| ENOMEM)?;
        commands.push(command);
        if let (Some(object), Some(before)) = (storage, before) {
            let after = identity(&bo_plan, &image_plan, object);
            if after != before {
                reattach_everywhere(&framebuffers, object, after.0, view, &mut bo_plan, &mut commands)?;
            }
        }
    }
    Ok(Planned {
        commands,
        copies,
        version: decoded.version,
        surfaces,
        textures: changed(textures),
        buffers: changed(buffers),
        renderbuffers: changed(renderbuffers),
        framebuffers: changed(framebuffers),
        programs: changed(programs),
        samplers: changed(samplers),
        bo_surfaces: changed(bo_plan.bo_surfaces),
        siblings: changed(bo_plan.siblings),
        units: bo_plan.units,
        writes: bo_plan.writes,
        depth: bo_plan.depth,
        images: changed(image_plan.table),
        image_effects: ImageEffects {
            next_key: image_plan.next_key,
            created: image_plan.created,
            refs: image_plan.refs,
            taken: image_plan.taken,
            offers: image_plan.offers,
            resolved: image_plan.resolved,
            sources: image_plan.sources,
        },
    })
}

fn check(view: &SubmissionView<'_>, command: &Command, version: u16) -> Result<(), i32> {
    match *command {
        Command::Viewport { w, h, .. } => {
            pixel_bytes(w, h)?;
        }
        Command::ClearColor { .. }
        | Command::SurfaceCreate { .. }
        | Command::SurfaceDestroy { .. }
        | Command::SurfaceBind { .. }
        | Command::TextureDestroy { .. }
        | Command::TexCopySub(_)
        | Command::GenerateMipmap { .. }
        | Command::BufferCreate { .. }
        | Command::BufferDestroy { .. }
        | Command::RenderbufferCreate { .. }
        | Command::RenderbufferDestroy { .. }
        | Command::RenderbufferStorage { .. }
        | Command::RenderbufferStorageMultisample(_)
        | Command::FramebufferCreate { .. }
        | Command::FramebufferDestroy { .. }
        | Command::FramebufferAttach(_)
        | Command::FramebufferAttachLayer(_)
        | Command::FramebufferBuffers { .. }
        | Command::FramebufferBind { .. }
        | Command::ProgramCreate(_)
        | Command::ProgramDestroy { .. }
        | Command::ProgramUse { .. }
        | Command::SurfaceBo { .. }
        | Command::SurfaceColor { .. }
        | Command::SurfaceResolve { .. }
        | Command::TextureFromBo { .. }
        | Command::RenderbufferFromBo { .. }
        | Command::ImageCreate(_)
        | Command::ImageRelease { .. }
        | Command::ImageExport { .. }
        | Command::ImageImport { .. }
        | Command::TextureFromImage { .. }
        | Command::RenderbufferFromImage { .. }
        | Command::TextureOrphan { .. }
        | Command::TextureKeep(_)
        | Command::RequireEs3Limits
        | Command::BufferCopy { .. } => {}
        // WebGL 2 binds a range only at its renderer's offset alignment,
        // which REQUIRED_LIMITS_ES3 holds at most the driver's, and never
        // an empty one.
        Command::UniformBufferBind { index, offset, size, .. } => {
            if index >= kgpu_stream::limits::MAX_UNIFORM_BUFFER_BINDINGS as u32
                || offset % kgpu_stream::limits::UNIFORM_BUFFER_OFFSET_ALIGNMENT as u32 != 0
                || size == 0
            {
                return Err(EINVAL);
            }
        }
        // Stream version 20: a source is the bytes at its offset into the
        // entry; a record with no source has offset 0.
        Command::BufferData { size, src, src_offset, .. } => {
            if src != buf::NO_SOURCE {
                source_holds(view, src, src_offset, u64::from(size))?;
            } else if src_offset != 0 {
                return Err(EINVAL);
            }
        }
        Command::BufferSubData { size, src, src_offset, .. } => {
            source_holds(view, src, src_offset, u64::from(size))?;
        }
        // Stream version 24 adds ES 3.0's types; a packed one has size 4.
        Command::AttribPointer(p) => {
            let unit = vtx::type_size(p.type_).ok_or(EINVAL)?;
            let stride = u32::try_from(p.stride).map_err(|_| EINVAL)?;
            if p.index >= vtx::MAX_ATTRIBS
                || !vtx::type_since(p.type_).is_some_and(|since| since <= version)
                || (vtx::is_packed(p.type_) && p.size != 4)
                || !(1..=4).contains(&p.size)
                || p.stride > vtx::MAX_STRIDE
                || stride % unit != 0
                || p.offset % unit != 0
            {
                return Err(EINVAL);
            }
        }
        // WebGL 2 applies WebGL 1.0's stride limit and its offset and
        // stride requirements to vertexAttribIPointer as well.
        Command::AttribIPointer(p) => {
            let unit = vtx::integer_type_size(p.type_).ok_or(EINVAL)?;
            let stride = u32::try_from(p.stride).map_err(|_| EINVAL)?;
            if p.index >= vtx::MAX_ATTRIBS
                || !(1..=4).contains(&p.size)
                || p.stride > vtx::MAX_STRIDE
                || stride % unit != 0
                || p.offset % unit != 0
            {
                return Err(EINVAL);
            }
        }
        Command::AttribEnable { index, .. }
        | Command::AttribCurrent { index, .. }
        | Command::AttribCurrentI { index, .. }
        | Command::AttribDivisor { index, .. } => {
            if index >= vtx::MAX_ATTRIBS {
                return Err(EINVAL);
            }
        }
        Command::TextureImage(t) => {
            if t.buffer != tex::NO_BUFFER {
                let need = tex::tight_bytes(t.width, t.height, t.format, t.type_).ok_or(EINVAL)?;
                source_holds(view, t.buffer, t.buffer_offset, need)?;
            } else if t.buffer_offset != 0 {
                return Err(EINVAL);
            }
        }
        Command::TextureSubImage(t) => {
            let need = tex::tight_bytes(t.width, t.height, t.format, t.type_).ok_or(EINVAL)?;
            source_holds(view, t.buffer, t.buffer_offset, need)?;
        }
        Command::TexImage(t) => {
            if t.buffer != tex::NO_BUFFER {
                let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_).ok_or(EINVAL)?;
                source_holds(view, t.buffer, t.buffer_offset, need)?;
            } else if t.buffer_offset != 0 {
                return Err(EINVAL);
            }
        }
        Command::TexSubImage(t) => {
            let need = tex::es3_tight_bytes(t.width, t.height, t.depth, t.format, t.type_).ok_or(EINVAL)?;
            source_holds(view, t.buffer, t.buffer_offset, need)?;
        }
        // WebGL 2 takes an unpack buffer offset only as a multiple of the
        // type's element, and no `FLOAT_32_UNSIGNED_INT_24_8_REV` data,
        // which the executor draws only from the buffer table: the guest
        // driver stages such an upload from its copy of the store.
        Command::TexSubImageFromBuffer(t) => {
            let unit = tex::type_unit(t.type_).ok_or(EINVAL)?;
            if t.offset % unit != 0 || tex::unpack_end(&t).is_none() || !tex::webgl_takes_data(t.type_) {
                return Err(EINVAL);
            }
        }
        Command::TextureCreate { target, .. } => {
            if !tex::target_since(target).is_some_and(|since| since <= version) {
                return Err(EINVAL);
            }
        }
        // Copies into sized images are OpenGL ES 3.0's (a `TexCopySub` is
        // version 24's whatever it copies).
        Command::TextureCopy(t) => {
            if !tex::FORMATS.contains(&t.internalformat) && version < tex::SIZED_COPIES_SINCE {
                return Err(EINVAL);
            }
        }
        Command::TextureCopySub(t) => {
            if tex::ES3_COPY_PAIRS.contains(&(t.format, t.type_)) && version < tex::SIZED_COPIES_SINCE {
                return Err(EINVAL);
            }
        }
        Command::TextureParam { pname, value, .. } => {
            if !tex::param_since(pname).is_some_and(|since| since <= version) || !tex::param_valid(pname, value) {
                return Err(EINVAL);
            }
        }
        Command::TexStorage(t) => {
            if !t.valid() {
                return Err(EINVAL);
            }
        }
        Command::Clear { mask } => {
            if mask & !(CLEAR_COLOR_BIT | CLEAR_DEPTH_BIT | CLEAR_STENCIL_BIT) != 0 {
                return Err(EINVAL);
            }
        }
        Command::ClearBuffer(c) => {
            if !c.valid() {
                return Err(EINVAL);
            }
        }
        Command::BlitFramebuffer(b) => {
            if !b.valid() {
                return Err(EINVAL);
            }
        }
        Command::InvalidateFramebuffer(i) => {
            if !i.valid() {
                return Err(EINVAL);
            }
        }
        Command::FramebufferTexels(t) => {
            if !t.valid() {
                return Err(EINVAL);
            }
            let need = u64::from(t.texel_bytes().ok_or(EINVAL)?) * t.width as u64 * t.height as u64;
            source_holds(view, t.buffer, t.buffer_offset, need)?;
        }
        Command::SetState(block) => {
            if block.scissor_box.is_some_and(|[_, _, w, h]| w < 0 || h < 0) {
                return Err(EINVAL);
            }
            if block.clear_depth.is_some_and(|d| !(0.0..=1.0).contains(&d)) {
                return Err(EINVAL);
            }
        }
        Command::ReadPixels { w, h, type_, buffer, .. } => destination_holds(view, buffer, read_bytes(w, h, type_)?)?,
        // WebGL 2 reads into a pack buffer at an offset that is a multiple
        // of the type's size; the driver keeps each row there too.
        Command::ReadPixelsToBuffer(r) => {
            if !fb::read_type_since(r.type_).is_some_and(|since| since <= version) {
                return Err(EINVAL);
            }
            let (row, unit) = pack_row(&r)?;
            if r.offset % unit != 0 || r.stride % unit != 0 || (r.h > 1 && u64::from(r.stride) < row) {
                return Err(EINVAL);
            }
        }
        Command::DrawState(d) => check_draw_state(&d)?,
        // A unit samples a target the stream's version can create.
        Command::TextureBind { unit, target, .. } => {
            if unit >= draw::UNITS || !tex::target_since(target).is_some_and(|since| since <= version) {
                return Err(EINVAL);
            }
        }
        // A parameter a sampler object has, with a legal value.
        Command::SamplerParam { pname, value, .. } => {
            if !tex::sampler_param(pname) || !tex::param_valid(pname, value) {
                return Err(EINVAL);
            }
        }
        Command::SamplerBind { unit, .. } => {
            if unit >= draw::UNITS {
                return Err(EINVAL);
            }
        }
        Command::SamplerCreate { .. } | Command::SamplerDestroy { .. } => {}
        Command::TextureBindBlack { unit, target, kind } => {
            if unit >= draw::UNITS
                || !tex::target_since(target).is_some_and(|since| since <= version)
                || uni::SampleKind::of_black(kind).is_none()
            {
                return Err(EINVAL);
            }
        }
        Command::Draw { mode, first, count } => {
            if !draw::MODES.contains(&mode) || u64::from(first) + u64::from(count) > u64::from(draw::MAX_VERTICES) {
                return Err(EINVAL);
            }
        }
        Command::DrawIndexed { mode, count, type_, offset, .. } => {
            // WebGL requires the offset to be a multiple of the index size.
            let size = draw::index_size(type_).ok_or(EINVAL)?;
            if !draw::MODES.contains(&mode) || count > draw::MAX_VERTICES || offset % size != 0 {
                return Err(EINVAL);
            }
        }
        Command::DrawInstanced { mode, first, count, instances } => {
            if !draw::MODES.contains(&mode)
                || u64::from(first) + u64::from(count) > u64::from(draw::MAX_VERTICES)
                || instances > draw::MAX_INSTANCES
            {
                return Err(EINVAL);
            }
        }
        Command::DrawIndexedInstanced { mode, count, type_, offset, instances, .. } => {
            let size = draw::index_size(type_).ok_or(EINVAL)?;
            if !draw::MODES.contains(&mode)
                || count > draw::MAX_VERTICES
                || offset % size != 0
                || instances > draw::MAX_INSTANCES
            {
                return Err(EINVAL);
            }
        }
        // A capture writes whole components, so WebGL 2 takes ranges of
        // multiples of 4 (OpenGL ES 3.0.6 §2.15.2); the points used are a
        // prefix, each a distinct buffer (WebGL 2 refuses one bound at two
        // points), and the rest are empty.
        Command::FeedbackDraw(f) => {
            let used = f.points();
            let (ranges, unused) = f.ranges.split_at(used);
            if !draw::feedback_mode_ok(f.mode)
                || u64::from(f.first) + u64::from(f.count) > u64::from(draw::MAX_VERTICES)
                || !(1..=draw::MAX_INSTANCES).contains(&f.instances)
                || used == 0
                || unused.iter().any(|r| *r != kgpu_stream::FeedbackRange::default())
                || ranges.iter().any(|r| r.size == 0 || r.offset % 4 != 0 || r.size % 4 != 0)
                || (1..used).any(|i| ranges[..i].iter().any(|r| r.buffer == ranges[i].buffer))
            {
                return Err(EINVAL);
            }
        }
        Command::AttribDetach { index } => {
            if index >= vtx::MAX_ATTRIBS {
                return Err(EINVAL);
            }
        }
        Command::QueryBegin { target } => {
            query::index(target).ok_or(EINVAL)?;
        }
        Command::QueryEnd { target, dst } => {
            query::index(target).ok_or(EINVAL)?;
            if dst != query::NO_RESULT {
                destination_holds(view, dst, u64::from(query::RESULT_BYTES))?;
            }
        }
        Command::BufferRead { size, dst, .. } => destination_holds(view, dst, u64::from(size))?,
        Command::UniformData(u) => {
            let values = uni::values(u.type_, u.count).ok_or(EINVAL)?;
            let end = u.location.checked_add(u.count).ok_or(EINVAL)?;
            if end > prog::MAX_UNIFORM_LOCATIONS || (values <= uni::MAX_INLINE) != (u.src == uni::INLINE) {
                return Err(EINVAL);
            }
            if u.src != uni::INLINE {
                source_holds(view, u.src, u.src_offset, 4 * u64::from(values))?;
            } else if u.src_offset != 0 {
                return Err(EINVAL);
            }
            // Words the record does not use are zero, so a reader never
            // silently ignores a value.
            let used = if u.src == uni::INLINE { values as usize } else { 0 };
            if u.data[used..].iter().any(|&w| w != 0) {
                return Err(EINVAL);
            }
            // A sampler's value is its texture unit, which WebGL refuses at
            // or past MAX_COMBINED_TEXTURE_IMAGE_UNITS. A sampler run has at
            // most 16 elements (a stage links at most 16 samplers), so it
            // is always inline and checked here, before anything runs.
            if uni::sampler(u.type_).is_some() {
                let units = kgpu_stream::limits::MAX_COMBINED_TEXTURE_IMAGE_UNITS as u32;
                if u.src != uni::INLINE || u.data[..used].iter().any(|&unit| unit >= units) {
                    return Err(EINVAL);
                }
            }
        }
    }
    Ok(())
}

/// A `DrawState` WebGL 2 takes as the GLES 2.0 state it carries (module
/// docs): GLES enumerants, clamped values in [0, 1], a depth range WebGL
/// accepts (near at most far, WebGL 1.0 §6.12 as WebGL 2 keeps it), a
/// positive line width, finite polygon offsets, and blend factors that
/// are no `draw::constant_blend_conflict`. Otherwise `EINVAL`.
fn check_draw_state(d: &kgpu_stream::DrawState) -> Result<(), i32> {
    let unit = |v: f32| (0.0..=1.0).contains(&v);
    let [src, dst, src_a, dst_a] = d.blend_func;
    // ES 3.0, which WebGL 2 follows, takes `SRC_ALPHA_SATURATE` as either
    // factor; the driver keeps a GLES 2.0 context to sources.
    let factor = |f: u32| draw::BLEND_FACTORS.contains(&f) || f == draw::SRC_ALPHA_SATURATE;
    let ok = d.blend_equation.iter().all(|e| draw::BLEND_EQUATIONS.contains(e))
        && [src, dst, src_a, dst_a].into_iter().all(factor)
        && d.blend_color.iter().all(|&c| unit(c))
        && !draw::constant_blend_conflict(d.blend_func)
        && draw::COMPARE_FUNCS.contains(&d.depth_func)
        && d.depth_range.iter().all(|&r| unit(r))
        && d.depth_range[0] <= d.depth_range[1]
        && d.stencil_ops.iter().all(|[func, ops @ ..]| {
            draw::COMPARE_FUNCS.contains(func) && ops.iter().all(|op| draw::STENCIL_OPS.contains(op))
        })
        && [draw::FRONT, draw::BACK, draw::FRONT_AND_BACK].contains(&d.cull_face)
        && (d.front_face == draw::CW || d.front_face == draw::CCW)
        && unit(d.sample_coverage_value)
        && d.polygon_offset.iter().all(|v| v.is_finite())
        && d.line_width > 0.0
        && d.line_width.is_finite();
    if ok { Ok(()) } else { Err(EINVAL) }
}

/// Entry `buffer` of the table may be written and holds `need` bytes.
fn destination_holds(view: &SubmissionView<'_>, buffer: u32, need: u64) -> Result<(), i32> {
    let target = view.buffer(buffer).ok_or(EINVAL)?;
    if target.access & KGPU_ACCESS_WRITE == 0 {
        return Err(EINVAL);
    }
    let mut have: u64 = 0;
    for i in 0..target.extent_count() {
        have = have.saturating_add(u64::from(target.extent(i).ok_or(EPROTO)?.len));
    }
    if have < need { Err(EINVAL) } else { Ok(()) }
}

/// The bytes entry `buffer` of the table holds.
fn entry_len(view: &SubmissionView<'_>, buffer: u32) -> Result<u64, i32> {
    let entry = view.buffer(buffer).ok_or(EINVAL)?;
    let mut have: u64 = 0;
    for i in 0..entry.extent_count() {
        have = have.saturating_add(u64::from(entry.extent(i).ok_or(EPROTO)?.len));
    }
    Ok(have)
}

/// Entry `buffer` of the table may be read and holds `need` bytes from
/// byte `offset` on (stream version 20).
fn source_holds(view: &SubmissionView<'_>, buffer: u32, offset: u32, need: u64) -> Result<(), i32> {
    let need = need.checked_add(u64::from(offset)).ok_or(EINVAL)?;
    let source = view.buffer(buffer).ok_or(EINVAL)?;
    if source.access & KGPU_ACCESS_READ == 0 {
        return Err(EINVAL);
    }
    let mut have: u64 = 0;
    for i in 0..source.extent_count() {
        have = have.saturating_add(u64::from(source.extent(i).ok_or(EPROTO)?.len));
    }
    if have < need { Err(EINVAL) } else { Ok(()) }
}

/// The first `need` bytes of entry `buffer` of the submission's table, as a
/// readback's target (ruling G5): a WRITE entry that holds them.
fn read_target(view: &SubmissionView<'_>, buffer: u32, need: u64) -> Result<ReadTarget, i32> {
    destination_holds(view, buffer, need)?;
    let len = u32::try_from(need).map_err(|_| EINVAL)?;
    Ok(ReadTarget { seqno: view.header.seqno, buffer, offset: 0, len })
}

/// The extents of `buffer` that cover exactly its first `need` bytes, so a
/// backend is handed no more of the guest's memory than a read writes or
/// an upload reads.
fn covering(
    view: &SubmissionView<'_>,
    buffer: u32,
    need: u64,
    out: &mut Vec<Extent>,
) -> Result<(), i32> {
    covering_at(view, buffer, 0, need, out)
}

/// As `covering`, for the `need` bytes at byte `offset` of `buffer`: an
/// upload's source in a staging arena entry (stream version 20).
fn covering_at(
    view: &SubmissionView<'_>,
    buffer: u32,
    offset: u32,
    need: u64,
    out: &mut Vec<Extent>,
) -> Result<(), i32> {
    out.clear();
    let target = view.buffer(buffer).ok_or(EINVAL)?;
    let mut skip = u64::from(offset);
    let mut left = need;
    for i in 0..target.extent_count() {
        if left == 0 {
            break;
        }
        let mut extent = target.extent(i).ok_or(EPROTO)?;
        if skip >= u64::from(extent.len) {
            skip -= u64::from(extent.len);
            continue;
        }
        // `skip` < `extent.len`, a u32, so both fit.
        extent.offset += skip;
        extent.len -= skip as u32;
        skip = 0;
        if u64::from(extent.len) > left {
            extent.len = left as u32;
        }
        left -= u64::from(extent.len);
        out.try_reserve(1).map_err(|_| ENOMEM)?;
        out.push(extent);
    }
    if left != 0 { Err(EINVAL) } else { Ok(()) }
}

#[cfg(test)]
mod tests;
