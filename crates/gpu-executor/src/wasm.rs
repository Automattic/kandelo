//! The executor's Wasm boundary: the `ge_*` exports the GPU worker shell
//! calls, and the `kgpu_backend` imports that carry backend calls out to the
//! worker's platform renderer.
//!
//! Ownership: the shell owns transport and the platform renderer; this file
//! owns only the crossing. It adapts raw pointers into slices and the
//! imported functions into a `Backend`, then hands every decision to
//! `crate::Executor`.
//!
//! WHY the exports police pointers: the module has a private memory the
//! shell writes into, and the executor promises never to trap. Every pointer
//! the shell passes must therefore lie inside a live `ge_alloc` allocation;
//! anything else is refused with `-EFAULT` instead of becoming an
//! out-of-bounds access, an alias of the executor's own heap, or a corrupt
//! `free`. The shell treats a negative `ge_handle` result as a transport
//! fault, not as a completion.
//!
//! Single-threaded by construction: one GPU worker instantiates one module
//! and calls it from its event loop, never re-entrantly.

extern crate alloc;

use alloc::collections::BTreeMap;
use core::alloc::Layout;
use core::cell::UnsafeCell;

use wasm_posix_shared::Errno;
use wasm_posix_shared::kgpu::{
    COMPLETION_SIZE, EXTENT_SIZE, Extent, KGPU_MAX_EXTENTS, KGPU_PROTOCOL_VERSION, encode_completion,
};

use crate::Executor;
use crate::clock::VblankClock;
use crate::intake::Intake;
use crate::backend::{Backend, DepthStencilRegion, ProgramSource, ReadTarget, Twin};
use alloc::vec::Vec;
use kgpu_stream::DrawState;
use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, ClearBuffer, FramebufferAttach, FramebufferAttachLayer, ImageCreate,
    InvalidateFramebuffer, RenderbufferStorageMultisample, TexCopySub, TexImage, TexStorage, TexSubImage,
    TexSubImageFromBuffer, TextureCopy, TextureCopySub, TextureImage, TextureKeep, TextureSubImage,
};

// The backend's upload imports read extent arrays in place, in the record
// wire layout.
const _: () = assert!(core::mem::size_of::<Extent>() == EXTENT_SIZE);

#[link(wasm_import_module = "kgpu_backend")]
unsafe extern "C" {
    /// Regression replays (slice 7 J8, `crate::replay`), test-only: append
    /// `len` bytes of executor memory to the capture.
    #[link_name = "capture_write"]
    fn import_capture_write(ptr: u32, len: u32);
    /// Append `len` bytes of the group backing at `offset` to the capture.
    #[link_name = "capture_copy"]
    fn import_capture_copy(offset: u64, len: u32);
    /// Make the replay's backing `bytes` zero bytes, standing for the
    /// memory group's: 0, or a negative errno.
    #[link_name = "replay_backing"]
    fn import_replay_backing(bytes: u64) -> i32;
    /// Copy `len` bytes of executor memory at `ptr` to `at` of the replay's
    /// backing: 0, or a negative errno.
    #[link_name = "replay_poke"]
    fn import_replay_poke(at: u64, ptr: u32, len: u32) -> i32;
    #[link_name = "create_context"]
    fn import_create_context(context: u32) -> i32;
    #[link_name = "destroy_context"]
    fn import_destroy_context(context: u32);
    #[link_name = "create_surface"]
    fn import_create_surface(
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u32,
        stencil_bits: u32,
        rgb: u32,
    ) -> i32;
    #[link_name = "destroy_surface"]
    fn import_destroy_surface(context: u32, surface: u32);
    #[link_name = "bind_surface"]
    fn import_bind_surface(context: u32, surface: u32);
    #[link_name = "viewport"]
    fn import_viewport(context: u32, x: i32, y: i32, w: i32, h: i32);
    #[link_name = "clear_color"]
    fn import_clear_color(context: u32, r: f32, g: f32, b: f32, a: f32);
    #[link_name = "scissor"]
    fn import_scissor(context: u32, x: i32, y: i32, w: i32, h: i32);
    #[link_name = "set_enabled"]
    fn import_set_enabled(context: u32, cap: u32, on: u32);
    #[link_name = "color_mask"]
    fn import_color_mask(context: u32, r: u32, g: u32, b: u32, a: u32);
    #[link_name = "depth_mask"]
    fn import_depth_mask(context: u32, on: u32);
    #[link_name = "stencil_mask"]
    fn import_stencil_mask(context: u32, front: u32, back: u32);
    #[link_name = "clear_depth"]
    fn import_clear_depth(context: u32, depth: f32);
    #[link_name = "clear_stencil"]
    fn import_clear_stencil(context: u32, stencil: i32);
    #[link_name = "get_parameter"]
    fn import_get_parameter(pname: u32, index: u32) -> f64;
    /// The shell enables the WebGL 2 extension named by the UTF-8 bytes at
    /// `name_ptr` in executor memory and answers 1 if the renderer has it
    /// (`Backend::extension`).
    #[link_name = "extension"]
    fn import_extension(name_ptr: u32, name_len: u32) -> i32;
    #[link_name = "clear"]
    fn import_clear(context: u32, mask: u32) -> i32;
    /// The shell reads the pixels into a fresh buffer and posts it for the
    /// kernel worker to write at entry `buffer` of submission `seqno`, at
    /// byte `offset` (`Backend::read_pixels`, ruling G5).
    #[link_name = "read_pixels"]
    fn import_read_pixels(
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        seqno: u64,
        buffer: u32,
        offset: u32,
        len: u32,
    ) -> i32;
    #[link_name = "create_texture"]
    fn import_create_texture(context: u32, texture: u32, target: u32) -> i32;
    #[link_name = "destroy_texture"]
    fn import_destroy_texture(context: u32, texture: u32);
    /// `has_src` 0: unspecified contents, and the extent arguments are 0.
    #[link_name = "texture_image"]
    fn import_texture_image(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        internalformat: u32,
        width: i32,
        height: i32,
        format: u32,
        type_: u32,
        has_src: u32,
        extents_ptr: u32,
        extent_count: u32,
    ) -> i32;
    #[link_name = "texture_sub_image"]
    fn import_texture_sub_image(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        type_: u32,
        extents_ptr: u32,
        extent_count: u32,
    ) -> i32;
    #[link_name = "texture_copy"]
    fn import_texture_copy(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        internalformat: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> i32;
    #[link_name = "texture_copy_sub"]
    fn import_texture_copy_sub(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> i32;
    #[link_name = "texture_blit_sub"]
    fn import_texture_blit_sub(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flip_y: u32,
    ) -> i32;
    /// `has_src` 0: unspecified contents, and the extent arguments are 0.
    #[link_name = "tex_image_3d"]
    fn import_tex_image_3d(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        internalformat: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        type_: u32,
        has_src: u32,
        extents_ptr: u32,
        extent_count: u32,
    ) -> i32;
    #[link_name = "tex_sub_image_3d"]
    fn import_tex_sub_image_3d(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        type_: u32,
        extents_ptr: u32,
        extent_count: u32,
    ) -> i32;
    /// Writes `count` f32 depths at `depth_ptr` and `count` stencil
    /// indices at `stencil_ptr` of executor memory into a depth-stencil
    /// image (`Backend::depth_stencil_sub_image`).
    #[link_name = "depth_stencil_sub_image"]
    fn import_depth_stencil_sub_image(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        layer: i32,
        width: i32,
        height: i32,
        depth_ptr: u32,
        stencil_ptr: u32,
        count: u32,
    ) -> i32;
    /// Uploads `[ptr, ptr+len)` of executor memory.
    #[link_name = "tex_sub_image_3d_bytes"]
    fn import_tex_sub_image_3d_bytes(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        type_: u32,
        ptr: u32,
        len: u32,
    ) -> i32;
    #[link_name = "tex_copy_sub_3d"]
    fn import_tex_copy_sub_3d(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        xoffset: i32,
        yoffset: i32,
        zoffset: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> i32;
    #[link_name = "tex_sub_image_from_buffer"]
    fn import_tex_sub_image_from_buffer(
        context: u32,
        texture: u32,
        target: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        row_length: i32,
        image_height: i32,
        alignment: u32,
    ) -> i32;
    /// Reads into `[ptr, ptr+len)` of executor memory.
    #[link_name = "read_rgba8"]
    fn import_read_rgba8(context: u32, x: i32, y: i32, w: i32, h: i32, ptr: u32, len: u32) -> i32;
    /// Uploads `[ptr, ptr+len)` of executor memory.
    #[link_name = "texture_sub_image_bytes"]
    fn import_texture_sub_image_bytes(
        context: u32,
        texture: u32,
        face: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        type_: u32,
        ptr: u32,
        len: u32,
    ) -> i32;
    #[link_name = "tex_storage"]
    fn import_tex_storage(
        context: u32,
        texture: u32,
        target: u32,
        levels: i32,
        internalformat: u32,
        width: i32,
        height: i32,
        depth: i32,
    ) -> i32;
    #[link_name = "texture_param"]
    fn import_texture_param(context: u32, texture: u32, pname: u32, value: u32) -> i32;
    #[link_name = "texture_param_f"]
    fn import_texture_param_f(context: u32, texture: u32, pname: u32, value: f32) -> i32;
    #[link_name = "generate_mipmap"]
    fn import_generate_mipmap(context: u32, texture: u32) -> i32;
    #[link_name = "create_buffer"]
    fn import_create_buffer(context: u32, buffer: u32, twin: u32) -> i32;
    #[link_name = "destroy_buffer"]
    fn import_destroy_buffer(context: u32, buffer: u32, twin: u32);
    /// `has_src` 0: a zero-filled store, and the extent arguments are 0.
    #[link_name = "buffer_data"]
    fn import_buffer_data(context: u32, buffer: u32, twin: u32, size: u32, usage: u32, has_src: u32, extents_ptr: u32, extent_count: u32) -> i32;
    #[link_name = "buffer_sub_data"]
    fn import_buffer_sub_data(context: u32, buffer: u32, twin: u32, offset: u32, extents_ptr: u32, extent_count: u32) -> i32;
    #[link_name = "seed_buffer"]
    fn import_seed_buffer(context: u32, buffer: u32, from: u32, size: u32, usage: u32) -> i32;
    /// Copies the extents' bytes into `[out_ptr, out_ptr + len)` of
    /// executor memory (`Backend::read_guest`).
    #[link_name = "read_guest"]
    fn import_read_guest(extents_ptr: u32, extent_count: u32, out_ptr: u32, len: u32) -> i32;
    /// `names_ptr` holds `attributes + uniforms` (location, name pointer,
    /// name length) triples of u32 in executor memory, attributes first.
    #[link_name = "create_program"]
    fn import_create_program(
        context: u32,
        program: u32,
        vertex_ptr: u32,
        vertex_count: u32,
        fragment_ptr: u32,
        fragment_count: u32,
        names_ptr: u32,
        attributes: u32,
        uniforms: u32,
    ) -> i32;
    /// `create_program` of a program that captures `varyings` in
    /// transform feedback in buffer mode `mode` (0 and 0 for none), or
    /// declares `blocks` uniform blocks (at least one of the two): their
    /// triples follow the uniforms', the varyings' in capture order with
    /// each index as its location, then the blocks' in block order with
    /// each block index as its location (`ProgramSource`). A separate
    /// import rather than three more arguments to `create_program`, so a
    /// shell that predates it fails to instantiate the executor instead of
    /// dropping them.
    #[link_name = "create_program_es3"]
    fn import_create_program_es3(
        context: u32,
        program: u32,
        vertex_ptr: u32,
        vertex_count: u32,
        fragment_ptr: u32,
        fragment_count: u32,
        names_ptr: u32,
        attributes: u32,
        uniforms: u32,
        varyings: u32,
        mode: u32,
        blocks: u32,
    ) -> i32;
    #[link_name = "destroy_program"]
    fn import_destroy_program(context: u32, program: u32);
    #[link_name = "use_program"]
    fn import_use_program(context: u32, program: u32);
    /// `values_ptr` and `value_count` are 32-bit words in executor memory
    /// (`Backend::uniform`).
    #[link_name = "uniform"]
    fn import_uniform(context: u32, program: u32, location: u32, type_: u32, count: u32, values_ptr: u32, value_count: u32) -> i32;
    /// Posts the region, as `read_pixels` does (`Backend::read_buffer`).
    #[link_name = "read_buffer"]
    fn import_read_buffer(context: u32, buffer: u32, twin: u32, offset: u32, seqno: u64, entry: u32, at: u32, len: u32) -> i32;
    #[link_name = "copy_buffer"]
    fn import_copy_buffer(context: u32, twin: u32, read: u32, write: u32, read_offset: u32, write_offset: u32, size: u32) -> i32;
    #[link_name = "read_pixels_to_buffer"]
    fn import_read_pixels_to_buffer(context: u32, x: i32, y: i32, w: i32, h: i32, type_: u32, buffer: u32, offset: u32) -> i32;
    #[link_name = "uniform_buffer"]
    fn import_uniform_buffer(context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> i32;
    #[link_name = "attrib_pointer"]
    fn import_attrib_pointer(context: u32, index: u32, buffer: u32, size: i32, type_: u32, normalized: u32, stride: i32, offset: u32) -> i32;
    #[link_name = "attrib_enable"]
    fn import_attrib_enable(context: u32, index: u32, enabled: u32);
    #[link_name = "attrib_current"]
    fn import_attrib_current(context: u32, index: u32, x: f32, y: f32, z: f32, w: f32);
    #[link_name = "draw_state"]
    fn import_draw_state(context: u32, words_ptr: u32, words: u32);
    #[link_name = "texture_bind"]
    fn import_texture_bind(context: u32, unit: u32, target: u32, texture: u32);
    #[link_name = "texture_bind_black"]
    fn import_texture_bind_black(context: u32, unit: u32, target: u32, kind: u32);
    #[link_name = "create_sampler"]
    fn import_create_sampler(context: u32, sampler: u32) -> i32;
    #[link_name = "destroy_sampler"]
    fn import_destroy_sampler(context: u32, sampler: u32);
    #[link_name = "sampler_param"]
    fn import_sampler_param(context: u32, sampler: u32, pname: u32, value: u32) -> i32;
    #[link_name = "sampler_param_f"]
    fn import_sampler_param_f(context: u32, sampler: u32, pname: u32, value: f32) -> i32;
    #[link_name = "sampler_bind"]
    fn import_sampler_bind(context: u32, unit: u32, sampler: u32);
    #[link_name = "draw"]
    fn import_draw(context: u32, mode: u32, first: u32, count: u32) -> i32;
    #[link_name = "draw_indexed"]
    fn import_draw_indexed(context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32) -> i32;
    #[link_name = "attrib_i_pointer"]
    fn import_attrib_i_pointer(context: u32, index: u32, buffer: u32, size: i32, type_: u32, stride: i32, offset: u32) -> i32;
    /// `unsigned` is 0 or 1; the components are the words' bits.
    #[link_name = "attrib_current_i"]
    fn import_attrib_current_i(context: u32, index: u32, unsigned: u32, x: u32, y: u32, z: u32, w: u32);
    #[link_name = "attrib_divisor"]
    fn import_attrib_divisor(context: u32, index: u32, divisor: u32);
    #[link_name = "draw_instanced"]
    fn import_draw_instanced(context: u32, mode: u32, first: u32, count: u32, instances: u32) -> i32;
    #[link_name = "feedback_range"]
    fn import_feedback_range(context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> i32;
    /// `discard` is 0 or 1.
    #[link_name = "feedback_draw"]
    fn import_feedback_draw(context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: u32) -> i32;
    #[link_name = "attrib_detach"]
    fn import_attrib_detach(context: u32, index: u32);
    #[link_name = "query_begin"]
    fn import_query_begin(context: u32, segment: u32, target: u32) -> i32;
    #[link_name = "query_end"]
    fn import_query_end(context: u32, target: u32);
    #[link_name = "query_result"]
    fn import_query_result(context: u32, segment: u32) -> i32;
    #[link_name = "query_delete"]
    fn import_query_delete(context: u32, segment: u32);
    /// The bytes are `[ptr, ptr+len)` of executor memory, copied at once.
    #[link_name = "post_readback"]
    fn import_post_readback(context: u32, seqno: u64, entry: u32, at: u32, ptr: u32, len: u32) -> i32;
    #[link_name = "draw_indexed_instanced"]
    fn import_draw_indexed_instanced(
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        instances: u32,
    ) -> i32;
    #[link_name = "create_renderbuffer"]
    fn import_create_renderbuffer(context: u32, renderbuffer: u32) -> i32;
    #[link_name = "destroy_renderbuffer"]
    fn import_destroy_renderbuffer(context: u32, renderbuffer: u32);
    #[link_name = "renderbuffer_storage"]
    fn import_renderbuffer_storage(context: u32, renderbuffer: u32, internalformat: u32, width: i32, height: i32) -> i32;
    #[link_name = "create_framebuffer"]
    fn import_create_framebuffer(context: u32, framebuffer: u32) -> i32;
    #[link_name = "destroy_framebuffer"]
    fn import_destroy_framebuffer(context: u32, framebuffer: u32);
    #[link_name = "framebuffer_attach"]
    fn import_framebuffer_attach(context: u32, framebuffer: u32, attachment: u32, kind: u32, name: u32, target: u32, level: i32) -> i32;
    #[link_name = "bind_framebuffer"]
    fn import_bind_framebuffer(context: u32, framebuffer: u32);
    #[link_name = "framebuffer_attach_layer"]
    fn import_framebuffer_attach_layer(context: u32, framebuffer: u32, attachment: u32, texture: u32, level: i32, layer: i32) -> i32;
    #[link_name = "framebuffer_buffers"]
    fn import_framebuffer_buffers(context: u32, framebuffer: u32, draw: u32, read: u32) -> i32;
    /// `value` is the color's four words, a float's bits for
    /// `fb::CLEAR_FLOAT`.
    #[link_name = "clear_buffer"]
    #[allow(clippy::too_many_arguments)]
    fn import_clear_buffer(context: u32, buffer: u32, drawbuffer: i32, kind: u32, v0: u32, v1: u32, v2: u32, v3: u32,
        depth: f32, stencil: i32) -> i32;
    /// `src` and `dst` are each rectangle's x0, y0, x1, y1; the last five
    /// are `BlitResolve`'s width, height, color, depth and stencil, all 0
    /// for a direct blit.
    #[link_name = "blit_framebuffer"]
    #[allow(clippy::too_many_arguments)]
    fn import_blit_framebuffer(context: u32, read: u32, draw: u32, sx0: i32, sy0: i32, sx1: i32, sy1: i32, dx0: i32,
        dy0: i32, dx1: i32, dy1: i32, mask: u32, filter: u32, resolve_width: i32, resolve_height: i32,
        resolve_color: u32, resolve_depth: u32, resolve_stencil: u32) -> i32;
    /// `attachments` has bit `i` for `fb::ATTACHMENTS[i]`.
    #[link_name = "invalidate_framebuffer"]
    #[allow(clippy::too_many_arguments)]
    fn import_invalidate_framebuffer(context: u32, framebuffer: u32, attachments: u32, x: i32, y: i32, w: i32, h: i32)
        -> i32;
    #[link_name = "renderbuffer_storage_multisample"]
    fn import_renderbuffer_storage_multisample(context: u32, renderbuffer: u32, samples: i32, internalformat: u32,
        width: i32, height: i32) -> i32;
    #[link_name = "is_lost"]
    fn import_is_lost() -> i32;
    /// A fence id (nonzero), or a negative errno.
    #[link_name = "fence_insert"]
    fn import_fence_insert() -> i32;
    #[link_name = "fence_status"]
    fn import_fence_status(fence: u32) -> i32;
    #[link_name = "fence_delete"]
    fn import_fence_delete(fence: u32);
    /// One GL error flag (`getError`), or 0 (`Backend::check` drains them).
    #[link_name = "get_error"]
    fn import_get_error() -> u32;
    #[link_name = "release_bindings"]
    fn import_release_bindings();
    /// 1: post the run's staged readbacks; 0: drop them.
    #[link_name = "run_checked"]
    fn import_run_checked(ok: u32);
    /// A UTF-8 diagnostic line in executor memory, for the console.
    #[link_name = "diag"]
    fn import_diag(ptr: u32, len: u32);
    /// 0, or a negative errno (slice 5 ruling G9).
    #[link_name = "bo_create"]
    fn import_bo_create(bo: u32, width: u32, height: u32, rgb_only: u32) -> i32;
    #[link_name = "bo_destroy"]
    fn import_bo_destroy(bo: u32);
    #[link_name = "surface_bo"]
    fn import_surface_bo(context: u32, surface: u32, anchor: u32, width: u32, height: u32, rgb_only: u32,
        depth_bits: u32, stencil_bits: u32, samples: u32) -> i32;
    #[link_name = "surface_color"]
    fn import_surface_color(context: u32, surface: u32, bo: u32) -> i32;
    #[link_name = "surface_resolve"]
    fn import_surface_resolve(context: u32, surface: u32) -> i32;
    #[link_name = "zero_bo"]
    fn import_zero_bo(bo: u32) -> i32;
    #[link_name = "texture_from_bo"]
    fn import_texture_from_bo(context: u32, texture: u32, bo: u32) -> i32;
    #[link_name = "renderbuffer_from_bo"]
    fn import_renderbuffer_from_bo(context: u32, renderbuffer: u32, bo: u32) -> i32;
    #[link_name = "image_create"]
    fn import_image_create(context: u32, key: u32, kind: u32, object: u32, face: u32, level: i32, width: i32,
        height: i32, format: u32, type_: u32) -> i32;
    #[link_name = "image_destroy"]
    fn import_image_destroy(key: u32);
    #[link_name = "texture_from_image"]
    fn import_texture_from_image(context: u32, texture: u32, key: u32) -> i32;
    #[link_name = "renderbuffer_from_image"]
    fn import_renderbuffer_from_image(context: u32, renderbuffer: u32, key: u32) -> i32;
    #[link_name = "texture_orphan"]
    fn import_texture_orphan(context: u32, texture: u32) -> i32;
    #[link_name = "texture_keep"]
    fn import_texture_keep(context: u32, texture: u32, face: u32, level: i32, width: i32, height: i32,
        internal_format: u32, format: u32, type_: u32) -> i32;
    #[link_name = "scanout_upload"]
    fn import_scanout_upload(extents: u32, count: u32, internal_format: u32, format: u32, type_: u32,
        bytes_per_pixel: u32, x: u32, y: u32, w: u32, h: u32, pitch: u32, offset: u32) -> i32;
    #[link_name = "cursor_upload"]
    fn import_cursor_upload(extents: u32, count: u32, width: u32, height: u32) -> i32;
    #[link_name = "gamma_upload"]
    fn import_gamma_upload(lut: u32, entries: u32) -> i32;
    #[link_name = "present"]
    fn import_present(source: u32, source_arg: u32, sx: u32, sy: u32, sw: u32, sh: u32, mw: u32, mh: u32,
        cursor: u32, cursor_bo: u32, cx: i32, cy: i32, cw: u32, ch: u32, gamma: u32, dw: u32, dh: u32, vx: u32, vy: u32,
        vw: u32, vh: u32) -> i32;
}

/// `present`'s `source` argument: what the primary plane shows.
const PRESENT_BLACK: u32 = 0;
const PRESENT_KGPU: u32 = 1;
const PRESENT_CPU: u32 = 2;
/// `present`'s `cursor` argument.
const CURSOR_NONE: u32 = 0;
const CURSOR_CPU: u32 = 1;
const CURSOR_KGPU: u32 = 2;

fn status(code: i32) -> Result<(), i32> {
    if code == 0 { Ok(()) } else { Err(code) }
}

/// The backend the GPU worker supplies through `kgpu_backend` imports.
/// Status-returning imports answer 0 or a negative errno.
pub struct ImportBackend;

impl Backend for ImportBackend {
    fn create_context(&mut self, context: u32) -> Result<(), i32> {
        match unsafe { import_create_context(context) } {
            0 => Ok(()),
            status => Err(status),
        }
    }
    fn destroy_context(&mut self, context: u32) {
        unsafe { import_destroy_context(context) }
    }
    fn create_surface(
        &mut self,
        context: u32,
        surface: u32,
        width: u32,
        height: u32,
        depth_bits: u8,
        stencil_bits: u8,
        rgb: bool,
    ) -> Result<(), i32> {
        let (depth, stencil) = (u32::from(depth_bits), u32::from(stencil_bits));
        match unsafe { import_create_surface(context, surface, width, height, depth, stencil, u32::from(rgb)) } {
            0 => Ok(()),
            status => Err(status),
        }
    }
    fn destroy_surface(&mut self, context: u32, surface: u32) {
        unsafe { import_destroy_surface(context, surface) }
    }
    fn bind_surface(&mut self, context: u32, surface: u32) {
        unsafe { import_bind_surface(context, surface) }
    }
    fn viewport(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        unsafe { import_viewport(context, x, y, w, h) }
    }
    fn clear_color(&mut self, context: u32, rgba: [f32; 4]) {
        unsafe { import_clear_color(context, rgba[0], rgba[1], rgba[2], rgba[3]) }
    }
    fn scissor(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        unsafe { import_scissor(context, x, y, w, h) }
    }
    fn set_enabled(&mut self, context: u32, cap: u32, on: bool) {
        unsafe { import_set_enabled(context, cap, u32::from(on)) }
    }
    fn color_mask(&mut self, context: u32, [r, g, b, a]: [bool; 4]) {
        unsafe { import_color_mask(context, r.into(), g.into(), b.into(), a.into()) }
    }
    fn depth_mask(&mut self, context: u32, on: bool) {
        unsafe { import_depth_mask(context, u32::from(on)) }
    }
    fn stencil_mask(&mut self, context: u32, front: u32, back: u32) {
        unsafe { import_stencil_mask(context, front, back) }
    }
    fn clear_depth(&mut self, context: u32, depth: f32) {
        unsafe { import_clear_depth(context, depth) }
    }
    fn clear_stencil(&mut self, context: u32, stencil: i32) {
        unsafe { import_clear_stencil(context, stencil) }
    }
    fn clear(&mut self, context: u32, mask: u32) -> Result<(), i32> {
        status(unsafe { import_clear(context, mask) })
    }
    fn read_pixels(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        dst: ReadTarget,
    ) -> Result<(), i32> {
        let status =
            unsafe { import_read_pixels(context, x, y, w, h, type_, dst.seqno, dst.buffer, dst.offset, dst.len) };
        if status == 0 { Ok(()) } else { Err(status) }
    }
    fn create_texture(&mut self, context: u32, texture: u32, target: u32) -> Result<(), i32> {
        status(unsafe { import_create_texture(context, texture, target) })
    }
    fn destroy_texture(&mut self, context: u32, texture: u32) {
        unsafe { import_destroy_texture(context, texture) }
    }
    fn texture_image(
        &mut self,
        context: u32,
        t: &TextureImage,
        src: Option<&[Extent]>,
    ) -> Result<(), i32> {
        let (has, ptr, count) = match src {
            Some(src) => (1, src.as_ptr() as u32, src.len() as u32),
            None => (0, 0, 0),
        };
        status(unsafe {
            import_texture_image(
                context,
                t.texture,
                t.face,
                t.level,
                t.internalformat,
                t.width,
                t.height,
                t.format,
                t.type_,
                has,
                ptr,
                count,
            )
        })
    }
    fn texture_sub_image(
        &mut self,
        context: u32,
        t: &TextureSubImage,
        src: &[Extent],
    ) -> Result<(), i32> {
        status(unsafe {
            import_texture_sub_image(
                context,
                t.texture,
                t.face,
                t.level,
                t.x,
                t.y,
                t.width,
                t.height,
                t.format,
                t.type_,
                src.as_ptr() as u32,
                src.len() as u32,
            )
        })
    }
    fn texture_copy(&mut self, context: u32, t: &TextureCopy) -> Result<(), i32> {
        status(unsafe {
            import_texture_copy(
                context,
                t.texture,
                t.face,
                t.level,
                t.internalformat,
                t.x,
                t.y,
                t.width,
                t.height,
            )
        })
    }
    fn texture_copy_sub(&mut self, context: u32, t: &TextureCopySub) -> Result<(), i32> {
        status(unsafe {
            import_texture_copy_sub(
                context, t.texture, t.face, t.level, t.xoffset, t.yoffset, t.x, t.y, t.width,
                t.height,
            )
        })
    }
    fn texture_blit_sub(&mut self, context: u32, t: &TextureCopySub) -> Result<(), i32> {
        status(unsafe {
            import_texture_blit_sub(
                context, t.texture, t.face, t.level, t.xoffset, t.yoffset, t.x, t.y, t.width, t.height,
                u32::from(t.flip_y),
            )
        })
    }
    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32> {
        status(unsafe { import_read_rgba8(context, x, y, w, h, out.as_mut_ptr() as u32, out.len() as u32) })
    }
    fn texture_sub_image_bytes(&mut self, context: u32, t: &TextureSubImage, src: &[u8]) -> Result<(), i32> {
        status(unsafe {
            import_texture_sub_image_bytes(
                context,
                t.texture,
                t.face,
                t.level,
                t.x,
                t.y,
                t.width,
                t.height,
                t.format,
                t.type_,
                src.as_ptr() as u32,
                src.len() as u32,
            )
        })
    }
    fn tex_image_3d(&mut self, context: u32, t: &TexImage, src: Option<&[Extent]>) -> Result<(), i32> {
        let (has, ptr, count) = match src {
            Some(src) => (1, src.as_ptr() as u32, src.len() as u32),
            None => (0, 0, 0),
        };
        status(unsafe {
            import_tex_image_3d(
                context, t.texture, t.target, t.level, t.internalformat, t.width, t.height, t.depth, t.format,
                t.type_, has, ptr, count,
            )
        })
    }
    fn tex_sub_image_3d(&mut self, context: u32, t: &TexSubImage, src: &[Extent]) -> Result<(), i32> {
        status(unsafe {
            import_tex_sub_image_3d(
                context, t.texture, t.target, t.level, t.x, t.y, t.z, t.width, t.height, t.depth, t.format,
                t.type_, src.as_ptr() as u32, src.len() as u32,
            )
        })
    }
    fn depth_stencil_sub_image(&mut self, context: u32, r: &DepthStencilRegion, depth: &[f32], stencil: &[u8])
        -> Result<(), i32> {
        // One depth and one stencil index per texel.
        if depth.len() != stencil.len() {
            return Err(-(Errno::EINVAL as i32));
        }
        status(unsafe {
            import_depth_stencil_sub_image(
                context, r.texture, r.target, r.level, r.x, r.y, r.layer, r.width, r.height, depth.as_ptr() as u32,
                stencil.as_ptr() as u32, depth.len() as u32,
            )
        })
    }
    fn tex_sub_image_3d_bytes(&mut self, context: u32, t: &TexSubImage, src: &[u8]) -> Result<(), i32> {
        status(unsafe {
            import_tex_sub_image_3d_bytes(
                context, t.texture, t.target, t.level, t.x, t.y, t.z, t.width, t.height, t.depth, t.format,
                t.type_, src.as_ptr() as u32, src.len() as u32,
            )
        })
    }
    fn tex_copy_sub_3d(&mut self, context: u32, t: &TexCopySub) -> Result<(), i32> {
        status(unsafe {
            import_tex_copy_sub_3d(
                context, t.texture, t.target, t.level, t.xoffset, t.yoffset, t.zoffset, t.x, t.y, t.width,
                t.height,
            )
        })
    }
    fn tex_sub_image_from_buffer(&mut self, context: u32, t: &TexSubImageFromBuffer) -> Result<(), i32> {
        status(unsafe {
            import_tex_sub_image_from_buffer(
                context, t.texture, t.target, t.level, t.x, t.y, t.z, t.width, t.height, t.depth, t.format,
                t.type_, t.buffer, t.offset, t.row_length, t.image_height, t.alignment,
            )
        })
    }
    fn tex_storage(&mut self, context: u32, t: &TexStorage) -> Result<(), i32> {
        status(unsafe {
            import_tex_storage(context, t.texture, t.target, t.levels, t.internalformat, t.width, t.height, t.depth)
        })
    }
    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32> {
        status(unsafe { import_texture_param(context, texture, pname, value) })
    }
    fn texture_param_f(&mut self, context: u32, texture: u32, pname: u32, value: f32) -> Result<(), i32> {
        status(unsafe { import_texture_param_f(context, texture, pname, value) })
    }
    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        status(unsafe { import_generate_mipmap(context, texture) })
    }
    fn create_buffer(&mut self, context: u32, buffer: u32, twin: Twin) -> Result<(), i32> {
        status(unsafe { import_create_buffer(context, buffer, twin as u32) })
    }
    fn destroy_buffer(&mut self, context: u32, buffer: u32, twin: Twin) {
        unsafe { import_destroy_buffer(context, buffer, twin as u32) }
    }
    fn buffer_data(&mut self, context: u32, buffer: u32, twin: Twin, size: u32, usage: u32, src: Option<&[Extent]>)
        -> Result<(), i32> {
        let (has, ptr, count) = match src {
            Some(src) => (1, src.as_ptr() as u32, src.len() as u32),
            None => (0, 0, 0),
        };
        status(unsafe { import_buffer_data(context, buffer, twin as u32, size, usage, has, ptr, count) })
    }
    fn buffer_sub_data(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, src: &[Extent]) -> Result<(), i32> {
        status(unsafe { import_buffer_sub_data(context, buffer, twin as u32, offset, src.as_ptr() as u32, src.len() as u32) })
    }
    fn seed_buffer(&mut self, context: u32, buffer: u32, from: Twin, size: u32, usage: u32) -> Result<(), i32> {
        status(unsafe { import_seed_buffer(context, buffer, from as u32, size, usage) })
    }
    fn read_guest(&mut self, src: &[Extent], out: &mut [u8]) -> Result<(), i32> {
        status(unsafe { import_read_guest(src.as_ptr() as u32, src.len() as u32, out.as_mut_ptr() as u32, out.len() as u32) })
    }
    fn create_program(&mut self, context: u32, name: u32, p: &ProgramSource<'_>) -> Result<(), i32> {
        let mut names: Vec<[u32; 3]> = Vec::new();
        let count = p.attributes.len() + p.uniforms.len() + p.varyings.len() + p.blocks.len();
        names.try_reserve_exact(count).map_err(|_| -(Errno::ENOMEM as i32))?;
        for &(location, n) in p.attributes.iter().chain(p.uniforms) {
            names.push([location, n.as_ptr() as u32, n.len() as u32]);
        }
        for (i, n) in p.varyings.iter().enumerate().chain(p.blocks.iter().enumerate()) {
            names.push([i as u32, n.as_ptr() as u32, n.len() as u32]);
        }
        let (vertex, fragment) = (p.vertex.as_ptr() as u32, p.fragment.as_ptr() as u32);
        let (vertex_count, fragment_count) = (p.vertex.len() as u32, p.fragment.len() as u32);
        let (attributes, uniforms) = (p.attributes.len() as u32, p.uniforms.len() as u32);
        let names_ptr = names.as_ptr() as u32;
        status(unsafe {
            if p.varyings.is_empty() && p.blocks.is_empty() {
                import_create_program(context, name, vertex, vertex_count, fragment, fragment_count, names_ptr, attributes, uniforms)
            } else {
                import_create_program_es3(
                    context,
                    name,
                    vertex,
                    vertex_count,
                    fragment,
                    fragment_count,
                    names_ptr,
                    attributes,
                    uniforms,
                    p.varyings.len() as u32,
                    p.mode,
                    p.blocks.len() as u32,
                )
            }
        })
    }
    fn destroy_program(&mut self, context: u32, name: u32) {
        unsafe { import_destroy_program(context, name) }
    }
    fn use_program(&mut self, context: u32, name: u32) {
        unsafe { import_use_program(context, name) }
    }
    fn uniform(&mut self, context: u32, program: u32, location: u32, type_: u32, count: u32, values: &[u32]) -> Result<(), i32> {
        status(unsafe { import_uniform(context, program, location, type_, count, values.as_ptr() as u32, values.len() as u32) })
    }
    fn read_buffer(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, dst: ReadTarget) -> Result<(), i32> {
        status(unsafe { import_read_buffer(context, buffer, twin as u32, offset, dst.seqno, dst.buffer, dst.offset, dst.len) })
    }
    fn copy_buffer(
        &mut self,
        context: u32,
        twin: Twin,
        read: u32,
        write: u32,
        read_offset: u32,
        write_offset: u32,
        size: u32,
    ) -> Result<(), i32> {
        status(unsafe { import_copy_buffer(context, twin as u32, read, write, read_offset, write_offset, size) })
    }
    fn read_pixels_to_buffer(
        &mut self,
        context: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        type_: u32,
        buffer: u32,
        offset: u32,
    ) -> Result<(), i32> {
        status(unsafe { import_read_pixels_to_buffer(context, x, y, w, h, type_, buffer, offset) })
    }
    fn uniform_buffer(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        status(unsafe { import_uniform_buffer(context, index, buffer, offset, size) })
    }
    fn attrib_pointer(&mut self, context: u32, p: &AttribPointer) -> Result<(), i32> {
        let normalized = u32::from(p.normalized);
        status(unsafe { import_attrib_pointer(context, p.index, p.buffer, p.size, p.type_, normalized, p.stride, p.offset) })
    }
    fn attrib_enable(&mut self, context: u32, index: u32, enabled: bool) {
        unsafe { import_attrib_enable(context, index, u32::from(enabled)) }
    }
    fn attrib_current(&mut self, context: u32, index: u32, [x, y, z, w]: [f32; 4]) {
        unsafe { import_attrib_current(context, index, x, y, z, w) }
    }
    fn draw_state(&mut self, context: u32, state: &DrawState) {
        // The block's words in wire order, in executor memory for the
        // shell to read during the call.
        let words = state.to_words();
        unsafe { import_draw_state(context, words.as_ptr() as u32, words.len() as u32) }
    }
    fn texture_bind(&mut self, context: u32, unit: u32, target: u32, texture: u32) {
        unsafe { import_texture_bind(context, unit, target, texture) }
    }
    fn texture_bind_black(&mut self, context: u32, unit: u32, target: u32, kind: u32) {
        unsafe { import_texture_bind_black(context, unit, target, kind) }
    }
    fn create_sampler(&mut self, context: u32, sampler: u32) -> Result<(), i32> {
        status(unsafe { import_create_sampler(context, sampler) })
    }
    fn destroy_sampler(&mut self, context: u32, sampler: u32) {
        unsafe { import_destroy_sampler(context, sampler) }
    }
    fn sampler_param(&mut self, context: u32, sampler: u32, pname: u32, value: u32) -> Result<(), i32> {
        status(unsafe { import_sampler_param(context, sampler, pname, value) })
    }
    fn sampler_param_f(&mut self, context: u32, sampler: u32, pname: u32, value: f32) -> Result<(), i32> {
        status(unsafe { import_sampler_param_f(context, sampler, pname, value) })
    }
    fn sampler_bind(&mut self, context: u32, unit: u32, sampler: u32) {
        unsafe { import_sampler_bind(context, unit, sampler) }
    }
    fn draw(&mut self, context: u32, mode: u32, first: u32, count: u32) -> Result<(), i32> {
        status(unsafe { import_draw(context, mode, first, count) })
    }
    fn draw_indexed(&mut self, context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32) -> Result<(), i32> {
        status(unsafe { import_draw_indexed(context, mode, count, type_, buffer, offset) })
    }
    fn attrib_i_pointer(&mut self, context: u32, p: &AttribIPointer) -> Result<(), i32> {
        status(unsafe { import_attrib_i_pointer(context, p.index, p.buffer, p.size, p.type_, p.stride, p.offset) })
    }
    fn attrib_current_i(&mut self, context: u32, index: u32, unsigned: bool, [x, y, z, w]: [u32; 4]) {
        unsafe { import_attrib_current_i(context, index, u32::from(unsigned), x, y, z, w) }
    }
    fn attrib_divisor(&mut self, context: u32, index: u32, divisor: u32) {
        unsafe { import_attrib_divisor(context, index, divisor) }
    }
    fn draw_instanced(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32) -> Result<(), i32> {
        status(unsafe { import_draw_instanced(context, mode, first, count, instances) })
    }
    fn feedback_range(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        status(unsafe { import_feedback_range(context, index, buffer, offset, size) })
    }
    fn feedback_draw(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: bool)
        -> Result<(), i32> {
        status(unsafe { import_feedback_draw(context, mode, first, count, instances, u32::from(discard)) })
    }
    fn attrib_detach(&mut self, context: u32, index: u32) {
        unsafe { import_attrib_detach(context, index) }
    }
    fn query_begin(&mut self, context: u32, segment: u32, target: u32) -> Result<(), i32> {
        status(unsafe { import_query_begin(context, segment, target) })
    }
    fn query_end(&mut self, context: u32, target: u32) {
        unsafe { import_query_end(context, target) }
    }
    fn query_result(&mut self, context: u32, segment: u32) -> i32 {
        unsafe { import_query_result(context, segment) }
    }
    fn query_delete(&mut self, context: u32, segment: u32) {
        unsafe { import_query_delete(context, segment) }
    }
    fn post_readback(&mut self, context: u32, dst: ReadTarget, bytes: &[u8]) -> Result<(), i32> {
        let (ptr, len) = (bytes.as_ptr() as u32, bytes.len() as u32);
        status(unsafe { import_post_readback(context, dst.seqno, dst.buffer, dst.offset, ptr, len) })
    }
    fn draw_indexed_instanced(
        &mut self,
        context: u32,
        mode: u32,
        count: u32,
        type_: u32,
        buffer: u32,
        offset: u32,
        instances: u32,
    ) -> Result<(), i32> {
        status(unsafe { import_draw_indexed_instanced(context, mode, count, type_, buffer, offset, instances) })
    }
    fn create_renderbuffer(&mut self, context: u32, renderbuffer: u32) -> Result<(), i32> {
        status(unsafe { import_create_renderbuffer(context, renderbuffer) })
    }
    fn destroy_renderbuffer(&mut self, context: u32, renderbuffer: u32) {
        unsafe { import_destroy_renderbuffer(context, renderbuffer) }
    }
    fn renderbuffer_storage(&mut self, context: u32, renderbuffer: u32, internalformat: u32, width: i32, height: i32)
        -> Result<(), i32> {
        status(unsafe { import_renderbuffer_storage(context, renderbuffer, internalformat, width, height) })
    }
    fn create_framebuffer(&mut self, context: u32, framebuffer: u32) -> Result<(), i32> {
        status(unsafe { import_create_framebuffer(context, framebuffer) })
    }
    fn destroy_framebuffer(&mut self, context: u32, framebuffer: u32) {
        unsafe { import_destroy_framebuffer(context, framebuffer) }
    }
    fn framebuffer_attach(&mut self, context: u32, a: &FramebufferAttach) -> Result<(), i32> {
        status(unsafe {
            import_framebuffer_attach(context, a.framebuffer, a.attachment, a.kind, a.name, a.target, a.level)
        })
    }
    fn bind_framebuffer(&mut self, context: u32, framebuffer: u32) {
        unsafe { import_bind_framebuffer(context, framebuffer) }
    }
    fn framebuffer_attach_layer(&mut self, context: u32, a: &FramebufferAttachLayer) -> Result<(), i32> {
        status(unsafe { import_framebuffer_attach_layer(context, a.framebuffer, a.attachment, a.texture, a.level, a.layer) })
    }
    fn framebuffer_buffers(&mut self, context: u32, framebuffer: u32, draw: u32, read: u32) -> Result<(), i32> {
        status(unsafe { import_framebuffer_buffers(context, framebuffer, draw, read) })
    }
    fn clear_buffer(&mut self, context: u32, c: &ClearBuffer) -> Result<(), i32> {
        let [v0, v1, v2, v3] = c.value;
        status(unsafe { import_clear_buffer(context, c.buffer, c.drawbuffer, c.kind, v0, v1, v2, v3, c.depth, c.stencil) })
    }
    fn blit_framebuffer(&mut self, context: u32, b: &BlitFramebuffer) -> Result<(), i32> {
        let ([sx0, sy0, sx1, sy1], [dx0, dy0, dx1, dy1], r) = (b.src, b.dst, &b.resolve);
        status(unsafe {
            import_blit_framebuffer(context, b.read, b.draw, sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, b.mask, b.filter,
                r.width, r.height, r.color, r.depth, r.stencil)
        })
    }
    fn invalidate_framebuffer(&mut self, context: u32, i: &InvalidateFramebuffer) -> Result<(), i32> {
        status(unsafe { import_invalidate_framebuffer(context, i.framebuffer, i.attachments, i.x, i.y, i.w, i.h) })
    }
    fn renderbuffer_storage_multisample(&mut self, context: u32, r: &RenderbufferStorageMultisample)
        -> Result<(), i32> {
        status(unsafe {
            import_renderbuffer_storage_multisample(context, r.renderbuffer, r.samples, r.internalformat, r.width,
                r.height)
        })
    }
    fn is_lost(&self) -> bool {
        unsafe { import_is_lost() != 0 }
    }
    fn parameter(&mut self, pname: u32, index: u32) -> f64 {
        unsafe { import_get_parameter(pname, index) }
    }
    fn extension(&mut self, name: &str) -> bool {
        unsafe { import_extension(name.as_ptr() as u32, name.len() as u32) == 1 }
    }
    fn fence_insert(&mut self) -> Result<u32, i32> {
        match unsafe { import_fence_insert() } {
            fence if fence > 0 => Ok(fence as u32),
            // 0 names no fence: a shell defect, reported as a failure.
            0 => Err(-(Errno::EIO as i32)),
            status => Err(status),
        }
    }
    fn fence_status(&mut self, fence: u32) -> i32 {
        unsafe { import_fence_status(fence) }
    }
    fn fence_delete(&mut self, fence: u32) {
        unsafe { import_fence_delete(fence) }
    }
    fn check(&mut self) -> i32 {
        crate::backend::drain_errors(|| unsafe { import_get_error() }, || unsafe { import_is_lost() != 0 })
    }
    fn release_bindings(&mut self) {
        unsafe { import_release_bindings() }
    }
    fn run_checked(&mut self, ok: bool) {
        unsafe { import_run_checked(u32::from(ok)) }
    }
    fn diag(&mut self, line: &str) {
        unsafe { import_diag(line.as_ptr() as u32, line.len() as u32) }
    }
    fn bo_create(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<(), i32> {
        status(unsafe { import_bo_create(bo, width, height, u32::from(rgb_only)) })
    }
    fn bo_destroy(&mut self, bo: u32) {
        unsafe { import_bo_destroy(bo) }
    }
    fn surface_bo(&mut self, context: u32, surface: u32, anchor: u32, width: u32, height: u32, rgb_only: bool,
        depth_bits: u8, stencil_bits: u8, samples: u8) -> Result<(), i32> {
        status(unsafe {
            import_surface_bo(context, surface, anchor, width, height, u32::from(rgb_only), u32::from(depth_bits),
                u32::from(stencil_bits), u32::from(samples))
        })
    }
    fn surface_resolve(&mut self, context: u32, surface: u32) -> Result<(), i32> {
        status(unsafe { import_surface_resolve(context, surface) })
    }
    fn surface_color(&mut self, context: u32, surface: u32, bo: Option<u32>) -> Result<(), i32> {
        // The import names a detach by SURFACE_COLOR_NONE, as the stream does.
        status(unsafe { import_surface_color(context, surface, bo.unwrap_or(kgpu_stream::SURFACE_COLOR_NONE)) })
    }
    fn zero_bo(&mut self, bo: u32) -> Result<(), i32> {
        status(unsafe { import_zero_bo(bo) })
    }
    fn texture_from_bo(&mut self, context: u32, texture: u32, bo: u32) -> Result<(), i32> {
        status(unsafe { import_texture_from_bo(context, texture, bo) })
    }
    fn renderbuffer_from_bo(&mut self, context: u32, renderbuffer: u32, bo: u32) -> Result<(), i32> {
        status(unsafe { import_renderbuffer_from_bo(context, renderbuffer, bo) })
    }
    fn image_create(&mut self, context: u32, key: u32, image: &ImageCreate) -> Result<(), i32> {
        let d = image.desc;
        status(unsafe {
            import_image_create(context, key, image.kind, image.object, image.face, image.level, d.width, d.height,
                d.format, d.type_)
        })
    }
    fn image_destroy(&mut self, key: u32) {
        unsafe { import_image_destroy(key) }
    }
    fn texture_from_image(&mut self, context: u32, texture: u32, key: u32) -> Result<(), i32> {
        status(unsafe { import_texture_from_image(context, texture, key) })
    }
    fn renderbuffer_from_image(&mut self, context: u32, renderbuffer: u32, key: u32) -> Result<(), i32> {
        status(unsafe { import_renderbuffer_from_image(context, renderbuffer, key) })
    }
    fn texture_orphan(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        status(unsafe { import_texture_orphan(context, texture) })
    }
    fn texture_keep(&mut self, context: u32, keep: &TextureKeep, internalformat: u32) -> Result<(), i32> {
        let d = keep.desc;
        status(unsafe {
            import_texture_keep(context, keep.texture, keep.face, keep.level, d.width, d.height, internalformat,
                d.format, d.type_)
        })
    }
    fn scanout_upload(&mut self, src: &[Extent], decode: crate::scanout::ScanoutDecode, rect: [u32; 4], pitch: u32,
        offset: u32) -> Result<(), i32> {
        let upload = decode.upload();
        status(unsafe {
            import_scanout_upload(src.as_ptr() as u32, src.len() as u32, upload.internal_format, upload.format,
                upload.type_, decode.bytes_per_pixel(), rect[0], rect[1], rect[2], rect[3], pitch, offset)
        })
    }
    fn cursor_upload(&mut self, src: &[Extent], width: u32, height: u32) -> Result<(), i32> {
        status(unsafe { import_cursor_upload(src.as_ptr() as u32, src.len() as u32, width, height) })
    }
    fn gamma_upload(&mut self, lut: Option<&[u16]>) -> Result<(), i32> {
        let (ptr, len) = lut.map_or((0, 0), |lut| (lut.as_ptr() as u32, lut.len() as u32));
        status(unsafe { import_gamma_upload(ptr, len) })
    }
    fn capture_write(&mut self, bytes: &[u8]) {
        unsafe { import_capture_write(bytes.as_ptr() as u32, bytes.len() as u32) }
    }
    fn capture_copy(&mut self, e: &Extent) {
        unsafe { import_capture_copy(e.offset, e.len) }
    }
    fn replay_backing(&mut self, bytes: u64) -> Result<(), i32> {
        status(unsafe { import_replay_backing(bytes) })
    }
    fn replay_poke(&mut self, at: u64, bytes: &[u8]) -> Result<(), i32> {
        status(unsafe { import_replay_poke(at, bytes.as_ptr() as u32, bytes.len() as u32) })
    }
    fn present(&mut self, p: &crate::backend::Present) -> Result<bool, i32> {
        use crate::backend::{CursorImage, PresentSource};
        let (source, arg) = match p.source {
            PresentSource::Black => (PRESENT_BLACK, 0),
            PresentSource::Kgpu(bo) => (PRESENT_KGPU, bo),
            PresentSource::Cpu(decode) => (PRESENT_CPU, decode.shader()),
        };
        let (cursor, cursor_bo, cx, cy, cw, ch) = match p.cursor {
            None => (CURSOR_NONE, 0, 0, 0, 0, 0),
            Some(c) => match c.image {
                CursorImage::Cpu => (CURSOR_CPU, 0, c.x, c.y, c.w, c.h),
                CursorImage::Kgpu(bo) => (CURSOR_KGPU, bo, c.x, c.y, c.w, c.h),
            },
        };
        let answer = unsafe {
            import_present(source, arg, p.src[0], p.src[1], p.src[2], p.src[3], p.mode[0], p.mode[1], cursor,
                cursor_bo, cx, cy, cw, ch, u32::from(p.gamma), p.display[0], p.display[1], p.viewport[0], p.viewport[1],
                p.viewport[2], p.viewport[3])
        };
        if answer < 0 { Err(answer) } else { Ok(answer != 0) }
    }
}

struct Global<T>(UnsafeCell<T>);
// One GPU worker, one thread: see the module comment.
unsafe impl<T> Sync for Global<T> {}

static EXECUTOR: Global<Executor<ImportBackend>> =
    Global(UnsafeCell::new(Executor::new(ImportBackend)));
static INTAKE: Global<Intake> = Global(UnsafeCell::new(Intake::new()));
static CLOCK: Global<VblankClock> = Global(UnsafeCell::new(VblankClock::new()));
/// Live `ge_alloc` allocations, start -> length.
static ALLOCATIONS: Global<BTreeMap<u32, u32>> = Global(UnsafeCell::new(BTreeMap::new()));

/// Bounds one allocation. A maximal submission record (`KGPU_MAX_BUFFERS`
/// buffers of `KGPU_MAX_EXTENTS` extents) is about 4.2 MiB and a maximal
/// stream 1 MiB, so 16 MiB leaves headroom without letting one request
/// claim most of the 256 MiB memory.
const MAX_ALLOCATION: u32 = 16 << 20;
const ALIGN: usize = 8;
const EFAULT: i32 = -(Errno::EFAULT as i32);

fn allocations() -> &'static mut BTreeMap<u32, u32> {
    unsafe { &mut *ALLOCATIONS.0.get() }
}

/// Whether `[ptr, ptr+len)` lies inside one live allocation.
fn inside_allocation(ptr: u32, len: u32) -> bool {
    let Some((&start, &size)) = allocations().range(..=ptr).next_back() else {
        return false;
    };
    u64::from(ptr) + u64::from(len) <= u64::from(start) + u64::from(size)
}

fn region<'a>(ptr: u32, len: u32) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if !inside_allocation(ptr, len) {
        return None;
    }
    Some(unsafe { core::slice::from_raw_parts(ptr as usize as *const u8, len as usize) })
}

#[unsafe(no_mangle)]
pub extern "C" fn ge_version() -> u32 {
    KGPU_PROTOCOL_VERSION
}

/// `crate::GE_INTERFACE_VERSION`, which the shell checks with `ge_version`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_interface() -> u32 {
    crate::GE_INTERFACE_VERSION
}

/// Allocate `len` bytes for the shell to fill, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn ge_alloc(len: u32) -> u32 {
    if len == 0 || len > MAX_ALLOCATION {
        return 0;
    }
    let Ok(layout) = Layout::from_size_align(len as usize, ALIGN) else {
        return 0;
    };
    let ptr = unsafe { alloc::alloc::alloc(layout) } as usize as u32;
    if ptr != 0 {
        allocations().insert(ptr, len);
    }
    ptr
}

/// Free an allocation by its exact `ge_alloc` pointer and length; anything
/// else is ignored rather than corrupting the heap.
#[unsafe(no_mangle)]
pub extern "C" fn ge_free(ptr: u32, len: u32) {
    if allocations().get(&ptr) != Some(&len) {
        return;
    }
    allocations().remove(&ptr);
    unsafe {
        alloc::alloc::dealloc(
            ptr as usize as *mut u8,
            Layout::from_size_align_unchecked(len as usize, ALIGN),
        )
    }
}

/// The least room `ge_handle` takes: a context whose run the record's
/// owner change ended with a failed check, then the record's own. It
/// writes every completion it decided, up to `out_cap` (interface 4).
pub const HANDLE_COMPLETIONS: u32 = 2;

/// `GE_DEVICE_FAULT` as the signed answer of `ge_handle` and `ge_poll`.
const DEVICE_FAULT: i32 = crate::GE_DEVICE_FAULT as i32;

/// Take the next `len` bytes of forwarded submissions from `ptr`: 0, or
/// `-EFAULT` for a bad range.
#[unsafe(no_mangle)]
pub extern "C" fn ge_submissions(ptr: u32, len: u32) -> i32 {
    let Some(chunk) = region(ptr, len) else { return EFAULT };
    unsafe { &mut *INTAKE.0.get() }.push(chunk);
    0
}

/// `ge_next`'s answer when no whole record is left.
pub const NO_RECORD: i32 = -1;
/// The room `ge_next` needs: the record's place, then its stream's extents.
pub const NEXT_BYTES: u32 = 16 + KGPU_MAX_EXTENTS * EXTENT_SIZE as u32;

/// Find the next whole submission, which `ge_handle` then takes. Writes to `out_ptr`
/// (`cap` bytes, at least `NEXT_BYTES`) where the record lies in this memory
/// (offset u32, length u32, 8 bytes of padding) and then the extents of its
/// command stream, whose bytes the shell copies out of the group's backing. Returns
/// how many extents, `NO_RECORD`, `-EFAULT` for a bad range, or `-EPROTO` for bytes
/// that are no record.
#[unsafe(no_mangle)]
pub extern "C" fn ge_next(out_ptr: u32, cap: u32) -> i32 {
    if cap < NEXT_BYTES || !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let intake = unsafe { &mut *INTAKE.0.get() };
    let extents = match intake.next() {
        Ok(Some(extents)) => extents,
        Ok(None) => return NO_RECORD,
        Err(_) => return -(Errno::EPROTO as i32),
    };
    let record = intake.record().unwrap_or_default();
    // SAFETY: `inside_allocation` proved `cap` bytes at `out_ptr`, and a decoded
    // record has at most `KGPU_MAX_EXTENTS` extents.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, cap as usize) };
    out[..4].copy_from_slice(&(record.as_ptr() as usize as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(record.len() as u32).to_le_bytes());
    for (slot, extent) in out[16..].chunks_exact_mut(EXTENT_SIZE).zip(&extents) {
        slot[..8].copy_from_slice(&extent.offset.to_le_bytes());
        slot[8..12].copy_from_slice(&extent.len.to_le_bytes());
        slot[12..].fill(0);
    }
    extents.len() as i32
}

/// Handle the submission `ge_next` found, whose stream's bytes the shell put at
/// `stream_ptr`, and write the completions it decided now
/// to `out_ptr` (`out_cap` bytes, at least `HANDLE_COMPLETIONS` of them):
/// first any context the record's owner change faulted (ruling G4), then
/// the record's own, unless it is a submit that ran (its `Retired` comes
/// from `ge_poll`). Returns the bytes written, `-EFAULT` (writing nothing)
/// if there is no such submission, any range is not inside a live allocation, or
/// the completions do not fit `out_cap`, or `GE_DEVICE_FAULT`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_handle(stream_ptr: u32, stream_len: u32, out_ptr: u32, out_cap: u32) -> i32 {
    let need = HANDLE_COMPLETIONS * COMPLETION_SIZE as u32;
    if out_cap < need || !inside_allocation(out_ptr, out_cap) {
        return EFAULT;
    }
    let intake = unsafe { &mut *INTAKE.0.get() };
    let (Some(record), Some(stream)) = (intake.record(), region(stream_ptr, stream_len)) else {
        return EFAULT;
    };
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let done = executor.handle(record, stream);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    intake.note(&done);
    // SAFETY: `inside_allocation` proved `out_cap` bytes at `out_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, out_cap as usize) };
    match crate::encode_completions(out, &done) {
        Some(len) => len as i32,
        // More than the shell gave room for: fail loudly, never drop one.
        None => EFAULT,
    }
}

/// End the pump's batch (`Executor::flush`): 0, or `GE_DEVICE_FAULT`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_flush() -> u32 {
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    executor.flush();
    if executor.device_faulted() { crate::GE_DEVICE_FAULT } else { 0 }
}

/// Write up to `cap / COMPLETION_SIZE` decided completions to `out_ptr`;
/// returns the bytes written, or `-EFAULT` (polling nothing) if the range
/// is not inside a live allocation.
#[unsafe(no_mangle)]
pub extern "C" fn ge_poll(out_ptr: u32, cap: u32) -> i32 {
    // A capacity below one completion polls nothing and names no memory,
    // so no slice is made over a possibly null `out_ptr`.
    if cap < COMPLETION_SIZE as u32 {
        return 0;
    }
    if !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let done = executor.poll(cap as usize / COMPLETION_SIZE);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    unsafe { &mut *INTAKE.0.get() }.note(&done);
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, done.len() * COMPLETION_SIZE) };
    for (bytes, completion) in out.chunks_exact_mut(COMPLETION_SIZE).zip(&done) {
        if encode_completion(bytes, completion).is_err() {
            return EFAULT;
        }
    }
    out.len() as i32
}

/// One vblank of the shell's clock at `time_us` (`Executor::vblank`,
/// slice 5 Tasks 8a and 8b): the presenter draws at `display_w` x
/// `display_h` (0 x 0: the mode's size) if the screen changed and
/// `sink_ready` is 1. Write its `Vblank` completion to `out_ptr` (`cap`
/// bytes, at least one completion). Returns the bytes written, `-EFAULT`
/// if the range is not inside a live allocation, or `GE_DEVICE_FAULT`
/// (also when the presenter's device work failed).
#[unsafe(no_mangle)]
pub extern "C" fn ge_vblank(time_us: u64, display_w: u32, display_h: u32, sink_ready: u32, out_ptr: u32, cap: u32)
    -> i32 {
    if cap < COMPLETION_SIZE as u32 || !inside_allocation(out_ptr, cap) {
        return EFAULT;
    }
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    let done = executor.vblank(time_us, [display_w, display_h], sink_ready != 0);
    if executor.device_faulted() {
        return DEVICE_FAULT;
    }
    // SAFETY: `inside_allocation` proved `cap` bytes at `out_ptr`.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, COMPLETION_SIZE) };
    match encode_completion(out, &done) {
        Ok(len) => len as i32,
        Err(_) => EFAULT,
    }
}

/// Run the display's clock while the executor needs vblanks (`VblankClock::sync`):
/// when the shell's timer must fire, on the clock of `now` (ms), or -1 while the
/// clock is stopped. `frames`: whether the shell can request display frames. While
/// the clock runs, the shell keeps one requested.
#[unsafe(no_mangle)]
pub extern "C" fn ge_clock(now: f64, frames: u32) -> f64 {
    let wanted = unsafe { &*EXECUTOR.0.get() }.clock_wanted();
    unsafe { &mut *CLOCK.0.get() }.sync(wanted, frames != 0, now).unwrap_or(-1.0)
}

/// The display showed a frame with timestamp `time`: 1 if it is a vblank.
#[unsafe(no_mangle)]
pub extern "C" fn ge_frame(time: f64) -> u32 {
    u32::from(unsafe { &mut *CLOCK.0.get() }.frame(time))
}

/// The shell's timer fired at `now`: 1 if that is a vblank.
#[unsafe(no_mangle)]
pub extern "C" fn ge_timer(now: f64) -> u32 {
    u32::from(unsafe { &mut *CLOCK.0.get() }.timer(now))
}

/// Whether the shell must poll again (`Executor::pending`).
#[unsafe(no_mangle)]
pub extern "C" fn ge_pending() -> u32 {
    unsafe { &*EXECUTOR.0.get() }.pending()
}

/// The replay being fed (`ge_replay_feed`), and the last failure's message.
static REPLAYER: Global<Option<crate::replay::Replayer>> = Global(UnsafeCell::new(None));
static REPLAY_MESSAGE: Global<alloc::string::String> = Global(UnsafeCell::new(alloc::string::String::new()));

/// Regression replays (slice 7 J8), test-only. `op` 1 starts capturing
/// what the executor consumes (the shell's `capture_*` imports receive
/// it); 2 names the last frame drawn as a present the capture may be
/// packed at, and keeps capturing; 0 ends the capture there.
#[unsafe(no_mangle)]
pub extern "C" fn ge_capture(op: u32) {
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    match op {
        1 if !executor.capturing() => executor.capture_start(),
        2 => executor.capture_mark(),
        0 => executor.capture_end(),
        _ => {}
    }
}

/// Feed the next `len` bytes of a replay (`crate::replay::Replayer`) to
/// this fresh executor, from `ptr` inside a live allocation: 0 when every
/// whole record has run (feed more), 1 when the presenter drew a recorded
/// frame (the shell takes it, then feeds again, with no bytes if none are
/// left), 2 at the named present, `-EFAULT` for a bad range, or -1 on a
/// failure whose message `ge_replay_message` copies out.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_feed(ptr: u32, len: u32) -> i32 {
    let Some(bytes) = region(ptr, len) else { return EFAULT };
    let executor = unsafe { &mut *EXECUTOR.0.get() };
    let replayer = unsafe { &mut *REPLAYER.0.get() }.get_or_insert_with(crate::replay::Replayer::new);
    let message = unsafe { &mut *REPLAY_MESSAGE.0.get() };
    match replayer.feed(executor, bytes) {
        Ok(crate::replay::Step::More) => 0,
        Ok(crate::replay::Step::Frame(_)) => 1,
        Ok(crate::replay::Step::End(_)) => 2,
        Err(fault) => {
            *message = fault.0;
            -1
        }
    }
}

/// The shell has fed every byte of the replay: 2 if it reached its named
/// present, else -1 with the reason for `ge_replay_message`.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_finish() -> i32 {
    let replayer = unsafe { &mut *REPLAYER.0.get() }.get_or_insert_with(crate::replay::Replayer::new);
    match replayer.finish() {
        Ok(_) => 2,
        Err(fault) => {
            *unsafe { &mut *REPLAY_MESSAGE.0.get() } = fault.0;
            -1
        }
    }
}

/// Copy the last replay failure's UTF-8 message to `out_ptr` (at most
/// `cap` bytes, inside a live allocation); returns the bytes written.
#[unsafe(no_mangle)]
pub extern "C" fn ge_replay_message(out_ptr: u32, cap: u32) -> i32 {
    let message = unsafe { &*REPLAY_MESSAGE.0.get() };
    let n = message.len().min(cap as usize) as u32;
    if n == 0 {
        return 0;
    }
    if !inside_allocation(out_ptr, n) {
        return EFAULT;
    }
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr as usize as *mut u8, n as usize) };
    out.copy_from_slice(&message.as_bytes()[..n as usize]);
    n as i32
}
