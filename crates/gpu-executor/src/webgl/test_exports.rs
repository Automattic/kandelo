//! `WebglBackend`'s methods as exports, for the host's tests of the renderer
//! against its WebGL 2 double (`host/test/support/kgpu-webgl-backend.ts`).
//! Built only by `build-wasm.sh --renderer-tests`.
//!
//! Each `be_<name>` takes its method's arguments as plain numbers, a record's
//! fields in order. Bytes and text are a pointer and a length in this module's
//! memory, a missing pointer meaning none; the test's shell reads "guest"
//! extents there too.
#![allow(non_snake_case, clippy::too_many_arguments)]

use core::cell::UnsafeCell;

use alloc::vec::Vec;

use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, BlitResolve, ClearBuffer, DrawState, FramebufferAttach,
    FramebufferAttachLayer, ImageCreate, ImageDesc, InvalidateFramebuffer, RenderbufferStorageMultisample, TexCopySub,
    TexImage, TexStorage, TexSubImage, TexSubImageFromBuffer, TextureCopy, TextureCopySub, TextureImage, TextureKeep,
    TextureSubImage,
};
use wasm_posix_shared::kgpu::Extent;

use super::WebglBackend;
use super::objects::bytes_of;
use crate::backend::{
    Backend, CursorImage, DepthStencilRegion, Present, PresentCursor, PresentSource, ProgramSource, ReadTarget, Twin,
};

struct Renderer(UnsafeCell<WebglBackend>);
// One test drives one module on one thread.
unsafe impl Sync for Renderer {}
static RENDERER: Renderer = Renderer(UnsafeCell::new(WebglBackend::new()));

/// What a method answers, as the host's numbers.
trait Answer {
    fn answer(self) -> i32;
}
impl Answer for () {
    fn answer(self) -> i32 {
        0
    }
}
impl Answer for i32 {
    fn answer(self) -> i32 {
        self
    }
}
impl Answer for u32 {
    fn answer(self) -> i32 {
        self as i32
    }
}
impl Answer for bool {
    fn answer(self) -> i32 {
        i32::from(self)
    }
}
impl<T: Answer> Answer for Result<T, i32> {
    fn answer(self) -> i32 {
        self.map_or_else(|errno| errno, T::answer)
    }
}

unsafe fn slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 { &[] } else { unsafe { core::slice::from_raw_parts(ptr, len) } }
}
fn guest(ptr: u32, len: u32) -> [Extent; 1] {
    [Extent { offset: u64::from(ptr), len, pad: 0 }]
}
fn twin(twin: u32) -> Twin {
    if twin == 0 { Twin::Other } else { Twin::Element }
}
fn text<'a>(ptr: u32, len: u32) -> &'a str {
    core::str::from_utf8(unsafe { slice(ptr as usize as *const u8, len as usize) }).unwrap_or("?")
}
/// Lines of `number name`.
fn names<'a>(ptr: u32, len: u32) -> Vec<(u32, &'a str)> {
    let line = |line: &'a str| line.split_once(' ').map(|(n, name)| (n.parse().unwrap_or(u32::MAX), name));
    text(ptr, len).lines().filter_map(line).collect()
}

fn copy_sub(texture: u32, face: u32, level: i32, [xoffset, yoffset, x, y, width, height]: [i32; 6], flip: u32)
    -> TextureCopySub {
    TextureCopySub { texture, face, level, xoffset, yoffset, x, y, width, height, format: 0, type_: 0,
        source_format: 0, source_type: 0, flip_y: flip != 0 }
}

macro_rules! exports {
    ($($name:ident($($arg:ident: $ty:ty),*) => |$b:ident| $body:expr;)*) => {
        $(#[unsafe(no_mangle)]
        pub extern "C" fn $name($($arg: $ty),*) -> i32 {
            let $b = unsafe { &mut *RENDERER.0.get() };
            Answer::answer($body)
        })*
    };
}

exports! {
    be_open(display: u32) => |b| b.open(display != 0);
    be_isLost() => |b| b.is_lost();
    be_extension(ptr: u32, len: u32) => |b| b.extension(text(ptr, len));
    // One flag, as a drain reads it.
    be_getError() => |_b| super::gl::getError();
    be_releaseBindings() => |b| b.release_bindings();
    be_forgetState() => |b| b.run_checked(false);
    be_createContext(context: u32) => |b| b.create_context(context);
    be_destroyContext(context: u32) => |b| b.destroy_context(context);
    be_createSurface(context: u32, name: u32, w: u32, h: u32, depth: u32, stencil: u32, rgb: u32) =>
        |b| b.create_surface(context, name, w, h, depth as u8, stencil as u8, rgb != 0);
    be_destroySurface(context: u32, name: u32) => |b| b.destroy_surface(context, name);
    be_bindSurface(context: u32, name: u32) => |b| b.bind_surface(context, name);
    be_viewport(context: u32, x: i32, y: i32, w: i32, h: i32) => |b| b.viewport(context, x, y, w, h);
    be_scissor(context: u32, x: i32, y: i32, w: i32, h: i32) => |b| b.scissor(context, x, y, w, h);
    be_clearColor(context: u32, r: f32, g: f32, bl: f32, a: f32) => |b| b.clear_color(context, [r, g, bl, a]);
    be_setEnabled(context: u32, cap: u32, on: u32) => |b| b.set_enabled(context, cap, on != 0);
    be_colorMask(context: u32, r: u32, g: u32, bl: u32, a: u32) =>
        |b| b.color_mask(context, [r, g, bl, a].map(|v| v != 0));
    be_depthMask(context: u32, on: u32) => |b| b.depth_mask(context, on != 0);
    be_stencilMask(context: u32, front: u32, back: u32) => |b| b.stencil_mask(context, front, back);
    be_clearDepth(context: u32, depth: f32) => |b| b.clear_depth(context, depth);
    be_clearStencil(context: u32, stencil: i32) => |b| b.clear_stencil(context, stencil);
    be_clear(context: u32, mask: u32) => |b| b.clear(context, mask);
    be_clearBuffer(context: u32, buffer: u32, drawbuffer: i32, kind: u32, v0: u32, v1: u32, v2: u32, v3: u32,
        depth: f32, stencil: i32) =>
        |b| b.clear_buffer(context, &ClearBuffer { buffer, drawbuffer, kind, value: [v0, v1, v2, v3], depth, stencil });
    be_blitFramebuffer(context: u32, read: u32, draw: u32, sx0: i32, sy0: i32, sx1: i32, sy1: i32, dx0: i32, dy0: i32,
        dx1: i32, dy1: i32, mask: u32, filter: u32, width: i32, height: i32, color: u32, depth: u32, stencil: u32) =>
        |b| b.blit_framebuffer(context, &BlitFramebuffer {
            read, draw, src: [sx0, sy0, sx1, sy1], dst: [dx0, dy0, dx1, dy1], mask, filter,
            resolve: BlitResolve { width, height, color, depth, stencil },
        });
    be_invalidateFramebuffer(context: u32, framebuffer: u32, attachments: u32, x: i32, y: i32, w: i32, h: i32) =>
        |b| b.invalidate_framebuffer(context, &InvalidateFramebuffer { framebuffer, attachments, x, y, w, h });
    be_readPixels(context: u32, x: i32, y: i32, w: i32, h: i32, type_: u32, len: u32) =>
        |b| b.read_pixels(context, x, y, w, h, type_, ReadTarget { seqno: 0, buffer: 0, offset: 0, len });
    be_readBuffer(context: u32, buffer: u32, which: u32, offset: u32, len: u32) =>
        |b| b.read_buffer(context, buffer, twin(which), offset, ReadTarget { seqno: 0, buffer: 0, offset: 0, len });
    be_createTexture(context: u32, name: u32, target: u32) => |b| b.create_texture(context, name, target);
    be_destroyTexture(context: u32, name: u32) => |b| b.destroy_texture(context, name);
    be_textureImage(context: u32, texture: u32, face: u32, level: i32, internalformat: u32, width: i32, height: i32,
        format: u32, type_: u32, ptr: u32, len: u32) => |b| {
        let image = TextureImage { texture, face, level, internalformat, width, height, format, type_, buffer: 0,
            buffer_offset: 0 };
        b.texture_image(context, &image, (ptr != 0).then_some(&guest(ptr, len)[..]))
    };
    be_textureSubImage(context: u32, texture: u32, face: u32, level: i32, x: i32, y: i32, width: i32, height: i32,
        format: u32, type_: u32, ptr: u32, len: u32) => |b| {
        let image = TextureSubImage { texture, face, level, x, y, width, height, format, type_, buffer: 0,
            buffer_offset: 0 };
        b.texture_sub_image(context, &image, &guest(ptr, len))
    };
    be_texImage3D(context: u32, texture: u32, target: u32, level: i32, internalformat: u32, width: i32, height: i32,
        depth: i32, format: u32, type_: u32, ptr: u32, len: u32) => |b| {
        let image = TexImage { texture, target, level, internalformat, width, height, depth, format, type_, buffer: 0,
            buffer_offset: 0 };
        b.tex_image_3d(context, &image, (ptr != 0).then_some(&guest(ptr, len)[..]))
    };
    be_texSubImage3D(context: u32, texture: u32, target: u32, level: i32, x: i32, y: i32, z: i32, width: i32,
        height: i32, depth: i32, format: u32, type_: u32, ptr: u32, len: u32) => |b| {
        let image = TexSubImage { texture, target, level, x, y, z, width, height, depth, format, type_, buffer: 0,
            buffer_offset: 0 };
        b.tex_sub_image_3d(context, &image, &guest(ptr, len))
    };
    be_depthStencilSubImage(context: u32, texture: u32, target: u32, level: i32, x: i32, y: i32, layer: i32,
        width: i32, height: i32, depth: *const f32, depth_bytes: usize, stencil: *const u8, stencils: usize) => |b| {
        let region = DepthStencilRegion { texture, target, level, x, y, layer, width, height };
        let (depth, stencil) = unsafe { (slice(depth, depth_bytes / 4), slice(stencil, stencils)) };
        b.depth_stencil_sub_image(context, &region, depth, stencil)
    };
    be_textureCopy(context: u32, texture: u32, face: u32, level: i32, internalformat: u32, x: i32, y: i32, width: i32,
        height: i32) => |b| b.texture_copy(context, &TextureCopy { texture, face, level, internalformat, x, y, width,
            height, flip_y: false });
    be_textureCopySub(context: u32, texture: u32, face: u32, level: i32, xoffset: i32, yoffset: i32, x: i32, y: i32,
        width: i32, height: i32) =>
        |b| b.texture_copy_sub(context, &copy_sub(texture, face, level, [xoffset, yoffset, x, y, width, height], 0));
    be_textureBlitSub(context: u32, texture: u32, face: u32, level: i32, xoffset: i32, yoffset: i32, x: i32, y: i32,
        width: i32, height: i32, flip: u32) =>
        |b| b.texture_blit_sub(context, &copy_sub(texture, face, level, [xoffset, yoffset, x, y, width, height], flip));
    be_textureCopySub3D(context: u32, texture: u32, target: u32, level: i32, xoffset: i32, yoffset: i32, zoffset: i32,
        x: i32, y: i32, width: i32, height: i32) => |b| b.tex_copy_sub_3d(context, &TexCopySub { texture, target, level,
            xoffset, yoffset, zoffset, x, y, width, height, format: 0, type_: 0, source_format: 0, source_type: 0,
            flip_y: false });
    be_textureSubImageFromBuffer(context: u32, texture: u32, target: u32, level: i32, x: i32, y: i32, z: i32,
        width: i32, height: i32, depth: i32, format: u32, type_: u32, buffer: u32, offset: u32, row_length: i32,
        image_height: i32, alignment: u32) =>
        |b| b.tex_sub_image_from_buffer(context, &TexSubImageFromBuffer { texture, target, level, x, y, z, width,
            height, depth, format, type_, buffer, offset, row_length, image_height, alignment });
    be_textureParam(context: u32, name: u32, pname: u32, value: u32) => |b| b.texture_param(context, name, pname, value);
    be_textureParamF(context: u32, name: u32, pname: u32, value: f32) =>
        |b| b.texture_param_f(context, name, pname, value);
    be_texStorage(context: u32, texture: u32, target: u32, levels: i32, internalformat: u32, width: i32, height: i32,
        depth: i32) =>
        |b| b.tex_storage(context, &TexStorage { texture, target, levels, internalformat, width, height, depth });
    be_generateMipmap(context: u32, name: u32) => |b| b.generate_mipmap(context, name);
    be_createBuffer(context: u32, name: u32, which: u32) => |b| b.create_buffer(context, name, twin(which));
    be_destroyBuffer(context: u32, name: u32, which: u32) => |b| b.destroy_buffer(context, name, twin(which));
    be_bufferData(context: u32, name: u32, which: u32, size: u32, usage: u32, ptr: u32, len: u32) =>
        |b| b.buffer_data(context, name, twin(which), size, usage, (ptr != 0).then_some(&guest(ptr, len)[..]));
    be_bufferSubData(context: u32, name: u32, which: u32, offset: u32, ptr: u32, len: u32) =>
        |b| b.buffer_sub_data(context, name, twin(which), offset, &guest(ptr, len));
    be_seedBuffer(context: u32, name: u32, from: u32, size: u32, usage: u32) =>
        |b| b.seed_buffer(context, name, twin(from), size, usage);
    be_copyBuffer(context: u32, which: u32, read: u32, write: u32, read_at: u32, write_at: u32, size: u32) =>
        |b| b.copy_buffer(context, twin(which), read, write, read_at, write_at, size);
    be_readPixelsToBuffer(context: u32, x: i32, y: i32, w: i32, h: i32, type_: u32, buffer: u32, offset: u32) =>
        |b| b.read_pixels_to_buffer(context, x, y, w, h, type_, buffer, offset);
    be_createProgram(context: u32, name: u32, vertex: u32, vertex_len: u32, fragment: u32, fragment_len: u32,
        attributes: u32, attributes_len: u32, uniforms: u32, uniforms_len: u32, varyings: u32, varyings_len: u32,
        mode: u32, blocks: u32, blocks_len: u32) => |b| {
        let lines = |ptr, len| text(ptr, len).lines().collect::<Vec<_>>();
        b.create_program(context, name, &ProgramSource {
            vertex: &guest(vertex, vertex_len),
            fragment: &guest(fragment, fragment_len),
            attributes: &names(attributes, attributes_len),
            uniforms: &names(uniforms, uniforms_len),
            varyings: &lines(varyings, varyings_len),
            mode,
            blocks: &lines(blocks, blocks_len),
        })
    };
    be_destroyProgram(context: u32, name: u32) => |b| b.destroy_program(context, name);
    be_useProgram(context: u32, name: u32) => |b| b.use_program(context, name);
    be_uniform(context: u32, program: u32, location: u32, type_: u32, count: u32, ptr: *const u32, bytes: usize) =>
        |b| b.uniform(context, program, location, type_, count, unsafe { slice(ptr, bytes / 4) });
    be_uniformBuffer(context: u32, index: u32, name: u32, offset: u32, size: u32) =>
        |b| b.uniform_buffer(context, index, name, offset, size);
    be_attribPointer(context: u32, index: u32, buffer: u32, size: i32, type_: u32, normalized: u32, stride: i32,
        offset: u32) => |b| b.attrib_pointer(context, &AttribPointer { index, buffer, size, type_,
            normalized: normalized != 0, stride, offset });
    be_attribIPointer(context: u32, index: u32, buffer: u32, size: i32, type_: u32, stride: i32, offset: u32) =>
        |b| b.attrib_i_pointer(context, &AttribIPointer { index, buffer, size, type_, stride, offset });
    be_attribEnable(context: u32, index: u32, on: u32) => |b| b.attrib_enable(context, index, on != 0);
    be_attribCurrent(context: u32, index: u32, x: f32, y: f32, z: f32, w: f32) =>
        |b| b.attrib_current(context, index, [x, y, z, w]);
    be_attribCurrentI(context: u32, index: u32, unsigned: u32, x: u32, y: u32, z: u32, w: u32) =>
        |b| b.attrib_current_i(context, index, unsigned != 0, [x, y, z, w]);
    be_attribDivisor(context: u32, index: u32, divisor: u32) => |b| b.attrib_divisor(context, index, divisor);
    be_attribDetach(context: u32, index: u32) => |b| b.attrib_detach(context, index);
    be_drawState(context: u32, ptr: *const u32, bytes: usize) => |b| {
        let state = DrawState::from_words(bytes_of(unsafe { slice(ptr, bytes / 4) }));
        b.draw_state(context, &state)
    };
    be_textureBind(context: u32, unit: u32, target: u32, name: u32) => |b| b.texture_bind(context, unit, target, name);
    be_textureBindBlack(context: u32, unit: u32, target: u32, kind: u32) =>
        |b| b.texture_bind_black(context, unit, target, kind);
    be_createSampler(context: u32, name: u32) => |b| b.create_sampler(context, name);
    be_destroySampler(context: u32, name: u32) => |b| b.destroy_sampler(context, name);
    be_samplerParam(context: u32, name: u32, pname: u32, value: u32) => |b| b.sampler_param(context, name, pname, value);
    be_samplerParamF(context: u32, name: u32, pname: u32, value: f32) =>
        |b| b.sampler_param_f(context, name, pname, value);
    be_samplerBind(context: u32, unit: u32, name: u32) => |b| b.sampler_bind(context, unit, name);
    be_draw(context: u32, mode: u32, first: u32, count: u32) => |b| b.draw(context, mode, first, count);
    be_drawIndexed(context: u32, mode: u32, count: u32, type_: u32, name: u32, offset: u32) =>
        |b| b.draw_indexed(context, mode, count, type_, name, offset);
    be_drawInstanced(context: u32, mode: u32, first: u32, count: u32, instances: u32) =>
        |b| b.draw_instanced(context, mode, first, count, instances);
    be_drawIndexedInstanced(context: u32, mode: u32, count: u32, type_: u32, name: u32, offset: u32,
        instances: u32) => |b| b.draw_indexed_instanced(context, mode, count, type_, name, offset, instances);
    be_feedbackRange(context: u32, index: u32, name: u32, offset: u32, size: u32) =>
        |b| b.feedback_range(context, index, name, offset, size);
    be_feedbackDraw(context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: u32) =>
        |b| b.feedback_draw(context, mode, first, count, instances, discard != 0);
    be_queryBegin(context: u32, segment: u32, target: u32) => |b| b.query_begin(context, segment, target);
    be_queryEnd(context: u32, target: u32) => |b| b.query_end(context, target);
    be_queryResult(context: u32, segment: u32) => |b| b.query_result(context, segment);
    be_queryDelete(context: u32, segment: u32) => |b| b.query_delete(context, segment);
    be_createRenderbuffer(context: u32, name: u32) => |b| b.create_renderbuffer(context, name);
    be_destroyRenderbuffer(context: u32, name: u32) => |b| b.destroy_renderbuffer(context, name);
    be_renderbufferStorage(context: u32, name: u32, format: u32, width: i32, height: i32) =>
        |b| b.renderbuffer_storage(context, name, format, width, height);
    be_renderbufferStorageMultisample(context: u32, renderbuffer: u32, samples: i32, internalformat: u32, width: i32,
        height: i32) => |b| b.renderbuffer_storage_multisample(context, &RenderbufferStorageMultisample { renderbuffer,
            samples, internalformat, width, height });
    be_createFramebuffer(context: u32, name: u32) => |b| b.create_framebuffer(context, name);
    be_destroyFramebuffer(context: u32, name: u32) => |b| b.destroy_framebuffer(context, name);
    be_bindFramebuffer(context: u32, name: u32) => |b| b.bind_framebuffer(context, name);
    be_framebufferAttach(context: u32, framebuffer: u32, attachment: u32, kind: u32, name: u32, target: u32,
        level: i32) =>
        |b| b.framebuffer_attach(context, &FramebufferAttach { framebuffer, attachment, kind, name, target, level });
    be_framebufferAttachLayer(context: u32, framebuffer: u32, attachment: u32, texture: u32, level: i32, layer: i32) =>
        |b| b.framebuffer_attach_layer(context, &FramebufferAttachLayer { framebuffer, attachment, texture, level,
            layer });
    be_framebufferBuffers(context: u32, name: u32, draw: u32, read: u32) =>
        |b| b.framebuffer_buffers(context, name, draw, read);
    be_fenceInsert() => |b| b.fence_insert();
    be_fenceStatus(fence: u32) => |b| b.fence_status(fence);
    be_fenceDelete(fence: u32) => |b| b.fence_delete(fence);
    be_boCreate(bo: u32, width: u32, height: u32, rgb: u32) => |b| b.bo_create(bo, width, height, rgb != 0);
    be_boDestroy(bo: u32) => |b| b.bo_destroy(bo);
    be_surfaceBo(context: u32, name: u32, anchor: u32, width: u32, height: u32, rgb: u32, depth: u32, stencil: u32,
        samples: u32) => |b| b.surface_bo(context, name, anchor, width, height, rgb != 0, depth as u8, stencil as u8,
            samples as u8);
    be_surfaceColor(context: u32, name: u32, bo: u32) =>
        |b| b.surface_color(context, name, (bo != kgpu_stream::SURFACE_COLOR_NONE).then_some(bo));
    be_surfaceResolve(context: u32, name: u32) => |b| b.surface_resolve(context, name);
    be_zeroBo(bo: u32) => |b| b.zero_bo(bo);
    be_boRead(bo: u32, width: u32, height: u32) => |b| b.bo_read(bo, width, height).map(|at| at.unwrap_or(u32::MAX));
    be_boFill(bo: u32, width: u32, height: u32, rgb: u32, at: u32) => |b| b.bo_fill(bo, width, height, rgb != 0, at);
    be_snapshotRelease() => |b| b.snapshot_release();
    be_surfaceRead(context: u32, name: u32, width: u32, height: u32) => |b| b.surface_read(context, name, width, height);
    be_storeRead(context: u32, buffer: u32, which: u32, size: u32) => |b| b.store_read(context, buffer, twin(which), size);
    be_textureRead(context: u32, texture: u32, face: u32, level: i32, layer: i32, width: u32, height: u32, format: u32,
        type_: u32) => |b| b.texture_read(context, texture, face, level, layer, [width, height], (format, type_));
    be_textureDepthRead(context: u32, texture: u32, face: u32, level: i32, width: u32, height: u32,
        internalformat: u32, format: u32, type_: u32) =>
        |b| b.texture_depth_read(context, texture, face, level, [width, height], internalformat, (format, type_));
    be_renderbufferRead(context: u32, renderbuffer: u32, width: u32, height: u32, internalformat: u32,
        samples: i32) => |b| b.renderbuffer_read(context, renderbuffer, [width, height], internalformat, samples);
    be_renderbufferDepthRead(context: u32, renderbuffer: u32, width: u32, height: u32, internalformat: u32,
        format: u32, type_: u32, samples: i32) =>
        |b| b.renderbuffer_depth_read(context, renderbuffer, [width, height], internalformat, samples, (format, type_));
    be_renderbufferTexelRead(context: u32, renderbuffer: u32, width: u32, height: u32, format: u32, type_: u32) =>
        |b| b.renderbuffer_texel_read(context, renderbuffer, [width, height], (format, type_));
    be_surfaceDepthRead(context: u32, surface: u32, width: u32, height: u32, internalformat: u32, format: u32,
        type_: u32, samples: i32) =>
        |b| b.surface_depth_read(context, surface, [width, height], internalformat, samples, (format, type_));
    be_surfaceSamplesRead(context: u32, surface: u32, width: u32, height: u32) =>
        |b| b.surface_samples_read(context, surface, [width, height]);
    be_framebufferColor(context: u32, framebuffer: u32, width: i32, height: i32, ptr: u32, len: u32) =>
        |b| b.framebuffer_color(context, framebuffer, [width, height], &guest(ptr, len));
    be_framebufferDepthStencil(context: u32, framebuffer: u32, x: i32, y: i32, width: i32, height: i32,
        depth: *const f32, depth_bytes: usize, stencil: *const u8, stencils: usize) => |b| {
        let depth = (!depth.is_null()).then(|| unsafe { slice(depth, depth_bytes / 4) });
        let stencil = (!stencil.is_null()).then(|| unsafe { slice(stencil, stencils) });
        b.framebuffer_depth_stencil(context, framebuffer, [x, y, width, height], depth, stencil)
    };
    be_sourceRead(context: u32, program: u32, fragment: u32) => |b| b.source_read(context, program, fragment != 0).map(|(at, _)| at);
    // Word `word` of the value, or `u32::MAX` for an inactive location.
    be_uniformRead(context: u32, program: u32, location: u32, type_: u32, word: u32) => |b| {
        let mut out = [0; kgpu_stream::uni::MAX_INLINE as usize];
        let words = kgpu_stream::uni::values(type_, 1).unwrap_or(0) as usize;
        b.uniform_read(context, program, location, type_, &mut out[..words])
            .map(|active| if active { out[word as usize] } else { u32::MAX })
    };
    be_textureFromBo(context: u32, name: u32, bo: u32) => |b| b.texture_from_bo(context, name, bo);
    be_renderbufferFromBo(context: u32, name: u32, bo: u32) => |b| b.renderbuffer_from_bo(context, name, bo);
    be_imageCreate(context: u32, key: u32, kind: u32, object: u32, face: u32, level: i32, width: i32, height: i32,
        format: u32, type_: u32) => |b| b.image_create(context, key, &ImageCreate { image: key, kind, object, face,
            level, desc: ImageDesc { width, height, format, type_ } });
    be_imageDestroy(key: u32) => |b| b.image_destroy(key);
    be_textureFromImage(context: u32, name: u32, key: u32) => |b| b.texture_from_image(context, name, key);
    be_renderbufferFromImage(context: u32, name: u32, key: u32) => |b| b.renderbuffer_from_image(context, name, key);
    be_textureOrphan(context: u32, name: u32) => |b| b.texture_orphan(context, name);
    be_textureKeep(context: u32, texture: u32, face: u32, level: i32, width: i32, height: i32, internalformat: u32,
        format: u32, type_: u32) => |b| b.texture_keep(context, &TextureKeep { texture, face, level,
            desc: ImageDesc { width, height, format, type_ } }, internalformat);
    // `source` 0: black, else kgpu BO `bo`; `cursor` 2: kgpu BO `cursor_bo`.
    be_present(source: u32, bo: u32, sx: u32, sy: u32, sw: u32, sh: u32, mw: u32, mh: u32, cursor: u32, cursor_bo: u32, cx: i32,
        cy: i32, cw: u32, ch: u32, gamma: u32, dw: u32, dh: u32, vx: u32, vy: u32, vw: u32, vh: u32) =>
        |b| b.present(&Present {
            source: if source == 0 { PresentSource::Black } else { PresentSource::Kgpu(bo) },
            src: [sx, sy, sw, sh],
            mode: [mw, mh],
            cursor: (cursor == 2).then_some(PresentCursor { image: CursorImage::Kgpu(cursor_bo), x: cx, y: cy, w: cw,
                h: ch }),
            gamma: gamma != 0,
            display: [dw, dh],
            viewport: [vx, vy, vw, vh],
        });
}

#[unsafe(no_mangle)]
pub extern "C" fn be_getParameter(pname: u32, index: u32) -> f64 {
    unsafe { &mut *RENDERER.0.get() }.parameter(pname, index)
}
