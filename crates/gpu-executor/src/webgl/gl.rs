//! The WebGL 2 calls the renderer makes, as imports of the module `gl`, and
//! the few host services beside them, as imports of `shell`.
//!
//! Each `gl` import is the WebGL 2 call of its name, which is why the names
//! are camel case. An object is named by the number its `create` call
//! answered (`host/src/kgpu/gl-imports.ts` keeps the table), and 0 is null.
//! Nothing is decided on the other side: it looks objects up, makes the call
//! and moves bytes.
#![allow(non_snake_case)]

use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_shared::kgpu::Extent;

#[link(wasm_import_module = "gl")]
unsafe extern "C" {
    pub safe fn createFramebuffer() -> u32;
    pub safe fn deleteFramebuffer(framebuffer: u32);
    pub safe fn bindFramebuffer(target: u32, framebuffer: u32);
    /// Whether `getParameter(pname)` is `framebuffer`.
    pub safe fn framebufferIsBound(pname: u32, framebuffer: u32) -> u32;
    pub safe fn framebufferRenderbuffer(target: u32, attachment: u32, renderbuffer_target: u32, renderbuffer: u32);
    pub safe fn framebufferTexture2D(target: u32, attachment: u32, textarget: u32, texture: u32, level: i32);
    pub safe fn framebufferTextureLayer(target: u32, attachment: u32, texture: u32, level: i32, layer: i32);
    pub safe fn checkFramebufferStatus(target: u32) -> u32;
    safe fn drawBuffers(buffers: *const u32, count: usize);
    pub safe fn readBuffer(source: u32);
    pub safe fn blitFramebuffer(sx0: i32, sy0: i32, sx1: i32, sy1: i32, dx0: i32, dy0: i32, dx1: i32, dy1: i32,
        mask: u32, filter: u32);
    safe fn invalidateSubFramebuffer(target: u32, attachments: *const u32, count: usize, x: i32, y: i32, w: i32,
        h: i32);

    pub safe fn createRenderbuffer() -> u32;
    pub safe fn deleteRenderbuffer(renderbuffer: u32);
    pub safe fn bindRenderbuffer(target: u32, renderbuffer: u32);
    pub safe fn renderbufferStorage(target: u32, format: u32, width: i32, height: i32);
    pub safe fn renderbufferStorageMultisample(target: u32, samples: i32, format: u32, width: i32, height: i32);

    pub safe fn createTexture() -> u32;
    pub safe fn deleteTexture(texture: u32);
    pub safe fn bindTexture(target: u32, texture: u32);
    pub safe fn activeTexture(unit: u32);
    pub safe fn texParameteri(target: u32, pname: u32, value: i32);
    pub safe fn texParameterf(target: u32, pname: u32, value: f32);
    pub safe fn generateMipmap(target: u32);
    pub safe fn pixelStorei(pname: u32, value: i32);
    safe fn texImage2D(target: u32, level: i32, internalformat: u32, width: i32, height: i32, format: u32,
        type_: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    safe fn texSubImage2D(target: u32, level: i32, x: i32, y: i32, width: i32, height: i32, format: u32,
        type_: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    safe fn texImage3D(target: u32, level: i32, internalformat: u32, width: i32, height: i32, depth: i32,
        format: u32, type_: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    safe fn texSubImage3D(target: u32, level: i32, x: i32, y: i32, z: i32, width: i32, height: i32, depth: i32,
        format: u32, type_: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    pub safe fn texStorage2D(target: u32, levels: i32, internalformat: u32, width: i32, height: i32);
    pub safe fn texStorage3D(target: u32, levels: i32, internalformat: u32, width: i32, height: i32, depth: i32);
    pub safe fn copyTexImage2D(target: u32, level: i32, internalformat: u32, x: i32, y: i32, width: i32,
        height: i32);
    pub safe fn copyTexSubImage2D(target: u32, level: i32, xoffset: i32, yoffset: i32, x: i32, y: i32, width: i32,
        height: i32);
    pub safe fn copyTexSubImage3D(target: u32, level: i32, xoffset: i32, yoffset: i32, zoffset: i32, x: i32,
        y: i32, width: i32, height: i32);

    pub safe fn createSampler() -> u32;
    pub safe fn deleteSampler(sampler: u32);
    pub safe fn bindSampler(unit: u32, sampler: u32);
    pub safe fn samplerParameteri(sampler: u32, pname: u32, value: i32);
    pub safe fn samplerParameterf(sampler: u32, pname: u32, value: f32);

    pub safe fn createBuffer() -> u32;
    pub safe fn deleteBuffer(buffer: u32);
    pub safe fn bindBuffer(target: u32, buffer: u32);
    pub safe fn bindBufferBase(target: u32, index: u32, buffer: u32);
    pub safe fn bindBufferRange(target: u32, index: u32, buffer: u32, offset: u32, size: u32);
    /// `src` `SRC_NONE`: a zero-filled store of `size` bytes.
    safe fn bufferData(target: u32, size: u32, usage: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    safe fn bufferSubData(target: u32, offset: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    pub safe fn copyBufferSubData(read: u32, write: u32, read_offset: u32, write_offset: u32, size: u32);
    /// `getBufferSubData` of `from`'s first `size` bytes, then `bufferData`
    /// of them at `to`.
    pub safe fn seedBufferData(from: u32, to: u32, size: u32, usage: u32);
    /// `getBufferSubData` into a readback for byte `at` of entry `entry` of
    /// submission `seqno`.
    pub safe fn getBufferSubData(target: u32, offset: u32, context: u32, seqno: u64, entry: u32, at: u32, len: u32);
    /// `getBufferSubData` of the first `size` bytes of `target`'s buffer,
    /// appended to the snapshot bytes the shell keeps for a checkpoint:
    /// where they begin there, or a negative errno.
    pub safe fn getBufferSubDataToSnapshot(target: u32, size: u32) -> i32;

    pub safe fn createVertexArray() -> u32;
    pub safe fn deleteVertexArray(vertex_array: u32);
    pub safe fn bindVertexArray(vertex_array: u32);
    pub safe fn vertexAttribPointer(index: u32, size: i32, type_: u32, normalized: u32, stride: i32, offset: u32);
    pub safe fn vertexAttribIPointer(index: u32, size: i32, type_: u32, stride: i32, offset: u32);
    pub safe fn enableVertexAttribArray(index: u32);
    pub safe fn disableVertexAttribArray(index: u32);
    pub safe fn vertexAttribDivisor(index: u32, divisor: u32);
    pub safe fn vertexAttrib4f(index: u32, x: f32, y: f32, z: f32, w: f32);
    pub safe fn vertexAttribI4i(index: u32, x: i32, y: i32, z: i32, w: i32);
    pub safe fn vertexAttribI4ui(index: u32, x: u32, y: u32, z: u32, w: u32);

    pub safe fn createShader(type_: u32) -> u32;
    pub safe fn deleteShader(shader: u32);
    safe fn shaderSource(shader: u32, src: u32, ptr: *const u8, len: usize) -> i32;
    pub safe fn compileShader(shader: u32);
    pub safe fn getShaderParameter(shader: u32, pname: u32) -> u32;
    /// Writes at most `cap` bytes of the log and answers how many.
    safe fn getShaderInfoLog(shader: u32, out: *mut u8, cap: usize) -> usize;
    pub safe fn createProgram() -> u32;
    pub safe fn deleteProgram(program: u32);
    pub safe fn attachShader(program: u32, shader: u32);
    /// `getShaderSource` of the shader of type `type_` that is attached to
    /// `program`, appended to the snapshot bytes the shell keeps for a
    /// checkpoint: where it begins there, or a negative errno. Writes its
    /// length in bytes to `len`.
    safe fn getShaderSourceToSnapshot(program: u32, type_: u32, len: *mut u32) -> i32;
    /// `getUniform`: writes each component of the value to `out` as a
    /// word, a float's bits if `float` is 1 and an integer otherwise (a
    /// boolean is 0 or 1), and answers how many, or 0 past `cap` words.
    safe fn getUniform(program: u32, location: u32, float: u32, out: *mut u32, cap: usize) -> usize;
    safe fn bindAttribLocation(program: u32, index: u32, name: *const u8, len: usize);
    /// The names are separated by newlines.
    safe fn transformFeedbackVaryings(program: u32, names: *const u8, len: usize, mode: u32);
    pub safe fn linkProgram(program: u32);
    pub safe fn getProgramParameter(program: u32, pname: u32) -> u32;
    safe fn getProgramInfoLog(program: u32, out: *mut u8, cap: usize) -> usize;
    safe fn getUniformLocation(program: u32, name: *const u8, len: usize) -> u32;
    /// Forget a uniform location's number: WebGL has no call that deletes one.
    pub safe fn forgetUniformLocation(location: u32);
    safe fn getUniformBlockIndex(program: u32, name: *const u8, len: usize) -> u32;
    pub safe fn uniformBlockBinding(program: u32, index: u32, binding: u32);
    pub safe fn useProgram(program: u32);
    safe fn uniform1fv(location: u32, values: *const u32, words: usize);
    safe fn uniform2fv(location: u32, values: *const u32, words: usize);
    safe fn uniform3fv(location: u32, values: *const u32, words: usize);
    safe fn uniform4fv(location: u32, values: *const u32, words: usize);
    safe fn uniform1iv(location: u32, values: *const u32, words: usize);
    safe fn uniform2iv(location: u32, values: *const u32, words: usize);
    safe fn uniform3iv(location: u32, values: *const u32, words: usize);
    safe fn uniform4iv(location: u32, values: *const u32, words: usize);
    safe fn uniform1uiv(location: u32, values: *const u32, words: usize);
    safe fn uniform2uiv(location: u32, values: *const u32, words: usize);
    safe fn uniform3uiv(location: u32, values: *const u32, words: usize);
    safe fn uniform4uiv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix2fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix3fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix4fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix2x3fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix2x4fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix3x2fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix3x4fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix4x2fv(location: u32, values: *const u32, words: usize);
    safe fn uniformMatrix4x3fv(location: u32, values: *const u32, words: usize);

    pub safe fn viewport(x: i32, y: i32, w: i32, h: i32);
    pub safe fn scissor(x: i32, y: i32, w: i32, h: i32);
    pub safe fn enable(cap: u32);
    pub safe fn disable(cap: u32);
    pub safe fn colorMask(r: u32, g: u32, b: u32, a: u32);
    pub safe fn depthMask(on: u32);
    pub safe fn stencilMask(mask: u32);
    pub safe fn stencilMaskSeparate(face: u32, mask: u32);
    pub safe fn clearColor(r: f32, g: f32, b: f32, a: f32);
    pub safe fn clearDepth(depth: f32);
    pub safe fn clearStencil(stencil: i32);
    pub safe fn clear(mask: u32);
    /// Each `clearBuffer` call reads four words at `values`.
    pub safe fn clearBufferfv(buffer: u32, drawbuffer: i32, values: *const u32);
    pub safe fn clearBufferiv(buffer: u32, drawbuffer: i32, values: *const u32);
    pub safe fn clearBufferuiv(buffer: u32, drawbuffer: i32, values: *const u32);
    pub safe fn clearBufferfi(buffer: u32, drawbuffer: i32, depth: f32, stencil: i32);
    pub safe fn blendEquationSeparate(rgb: u32, alpha: u32);
    pub safe fn blendFuncSeparate(src_rgb: u32, dst_rgb: u32, src_alpha: u32, dst_alpha: u32);
    pub safe fn blendColor(r: f32, g: f32, b: f32, a: f32);
    pub safe fn depthFunc(func: u32);
    pub safe fn depthRange(near: f32, far: f32);
    pub safe fn stencilFuncSeparate(face: u32, func: u32, reference: i32, mask: u32);
    pub safe fn stencilOpSeparate(face: u32, fail: u32, zfail: u32, zpass: u32);
    pub safe fn cullFace(mode: u32);
    pub safe fn frontFace(mode: u32);
    pub safe fn polygonOffset(factor: f32, units: f32);
    pub safe fn sampleCoverage(value: f32, invert: u32);
    pub safe fn lineWidth(width: f32);

    pub safe fn drawArrays(mode: u32, first: u32, count: u32);
    pub safe fn drawElements(mode: u32, count: u32, type_: u32, offset: u32);
    pub safe fn drawArraysInstanced(mode: u32, first: u32, count: u32, instances: u32);
    pub safe fn drawElementsInstanced(mode: u32, count: u32, type_: u32, offset: u32, instances: u32);
    pub safe fn beginTransformFeedback(mode: u32);
    pub safe fn endTransformFeedback();

    /// `readPixels` into a readback for byte `at` of entry `entry` of
    /// submission `seqno`.
    #[allow(clippy::too_many_arguments)]
    pub safe fn readPixels(x: i32, y: i32, w: i32, h: i32, format: u32, type_: u32, context: u32, seqno: u64,
        entry: u32, at: u32, len: u32);
    /// `readPixels` into this module's memory.
    safe fn readPixelsHere(x: i32, y: i32, w: i32, h: i32, format: u32, type_: u32, out: *mut u8, len: usize);
    /// `readPixels` of RGBA bytes, appended to the snapshot bytes the shell
    /// keeps for a checkpoint: where they begin there, or a negative errno.
    pub safe fn readPixelsToSnapshot(x: i32, y: i32, w: i32, h: i32) -> i32;
    /// `readPixels` into the buffer bound to PIXEL_PACK_BUFFER.
    pub safe fn readPixelsToBuffer(x: i32, y: i32, w: i32, h: i32, format: u32, type_: u32, offset: u32);

    pub safe fn createQuery() -> u32;
    pub safe fn deleteQuery(query: u32);
    pub safe fn beginQuery(target: u32, query: u32);
    pub safe fn endQuery(target: u32);
    pub safe fn getQueryParameter(query: u32, pname: u32) -> u32;
    pub safe fn fenceSync(condition: u32, flags: u32) -> u32;
    pub safe fn deleteSync(sync: u32);
    /// Fails the worker if `sync` names nothing: only a defect of this
    /// module could ask.
    pub safe fn getSyncParameter(sync: u32, pname: u32) -> u32;
    pub safe fn flush();
    pub safe fn getError() -> u32;
    pub safe fn isContextLost() -> u32;
    /// Component `index` of `getParameter(pname)` as a number, or NaN.
    pub safe fn getParameter(pname: u32, index: u32) -> f64;
    safe fn getExtension(name: *const u8, len: usize) -> u32;

    /// Give the canvas the frame's size; 0 if there is no canvas to
    /// present on, which the shell says once on the console.
    pub safe fn canvasSize(width: u32, height: u32) -> u32;
}

#[link(wasm_import_module = "shell")]
unsafe extern "C" {
    /// The frame just drawn is ready: the shell takes the canvas's bitmap,
    /// or none if `drawn` is 0 (a machine with no renderer).
    #[allow(clippy::too_many_arguments)]
    pub safe fn frame(drawn: u32, width: u32, height: u32, mode_w: u32, mode_h: u32, vx: u32, vy: u32, vw: u32, vh: u32);
    /// Copy the rows of a CPU plane into the shell's staging bytes for
    /// `plane` (`Source::Plane`): 0, or a negative errno.
    #[allow(clippy::too_many_arguments)]
    pub safe fn stagePlane(plane: u32, extents: *const Extent, count: usize, offset: u32, pitch: u32, x: u32, y: u32,
        w: u32, h: u32, bytes_per_pixel: u32) -> i32;
    safe fn readGuest(extents: *const Extent, count: usize, out: *mut u8, len: usize) -> i32;
    pub safe fn postReadback(context: u32, seqno: u64, entry: u32, at: u32, ptr: *const u8, len: usize) -> i32;
    /// 1: post the run's staged readbacks; 0: drop them.
    pub safe fn runChecked(ok: u32);
    safe fn diag(ptr: *const u8, len: usize);
    /// Fails the worker: this module found its own state broken.
    safe fn defect(ptr: *const u8, len: usize) -> !;
    /// No upload reads the snapshot bytes the shell was started with any
    /// more (`Source::Snapshot`): it lets them go.
    pub safe fn snapshotRelease();
    /// Append bytes of this module's memory to the snapshot bytes the shell
    /// keeps for a checkpoint: where they begin there, or a negative errno.
    safe fn snapshotKeep(ptr: *const u8, len: usize) -> i32;
    /// 1: from now on an extent names bytes of the snapshot the shell was
    /// started with (`Source::Guest`, `readGuest`), each a run that one
    /// call appended or the start of it. 0: the group backing again.
    pub safe fn snapshotSource(on: u32);
    pub safe fn captureWrite(ptr: *const u8, len: usize);
    pub safe fn captureCopy(offset: u64, len: u32);
    pub safe fn replayBacking(bytes: u64) -> i32;
    pub safe fn replayPoke(at: u64, ptr: *const u8, len: usize) -> i32;
}

/// Where an upload's bytes are.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// None: unspecified contents, or a zero-filled store.
    None,
    /// In guest memory. The shell reads them once, into a copy of its own,
    /// so the guest cannot change what the renderer receives.
    Guest(&'a [Extent]),
    /// In this module's memory.
    Bytes(&'a [u8]),
    /// In the shell's staging bytes for a CPU plane (`stagePlane`).
    Plane(u32),
    /// In the buffer bound to PIXEL_UNPACK_BUFFER, from this offset.
    Buffer(u32),
    /// In the snapshot bytes the shell was started with, from this offset.
    Snapshot(u32),
}

impl<'a> Source<'a> {
    pub fn guest(src: Option<&'a [Extent]>) -> Self {
        src.map_or(Source::None, Source::Guest)
    }
    fn parts(self) -> (u32, *const u8, usize) {
        match self {
            Source::None => (0, core::ptr::null(), 0),
            Source::Guest(e) => (1, e.as_ptr().cast(), e.len()),
            Source::Bytes(b) => (2, b.as_ptr(), b.len()),
            Source::Plane(plane) => (3, core::ptr::null(), plane as usize),
            Source::Buffer(offset) => (4, core::ptr::null(), offset as usize),
            Source::Snapshot(at) => (5, core::ptr::null(), at as usize),
        }
    }
}

fn status(code: i32) -> Result<(), i32> {
    if code < 0 { Err(code) } else { Ok(()) }
}

#[allow(clippy::too_many_arguments)]
pub fn tex_image_2d(target: u32, level: i32, internalformat: u32, width: i32, height: i32, format: u32, type_: u32,
    src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(texImage2D(target, level, internalformat, width, height, format, type_, kind, ptr, len))
}
#[allow(clippy::too_many_arguments)]
pub fn tex_sub_image_2d(target: u32, level: i32, x: i32, y: i32, width: i32, height: i32, format: u32, type_: u32,
    src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(texSubImage2D(target, level, x, y, width, height, format, type_, kind, ptr, len))
}
#[allow(clippy::too_many_arguments)]
pub fn tex_image_3d(target: u32, level: i32, internalformat: u32, [width, height, depth]: [i32; 3], format: u32,
    type_: u32, src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(texImage3D(target, level, internalformat, width, height, depth, format, type_, kind, ptr, len))
}
#[allow(clippy::too_many_arguments)]
pub fn tex_sub_image_3d(target: u32, level: i32, [x, y, z]: [i32; 3], [width, height, depth]: [i32; 3], format: u32,
    type_: u32, src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(texSubImage3D(target, level, x, y, z, width, height, depth, format, type_, kind, ptr, len))
}
pub fn buffer_data(target: u32, size: u32, usage: u32, src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(bufferData(target, size, usage, kind, ptr, len))
}
pub fn buffer_sub_data(target: u32, offset: u32, src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(bufferSubData(target, offset, kind, ptr, len))
}
pub fn shader_source(shader: u32, src: Source<'_>) -> Result<(), i32> {
    let (kind, ptr, len) = src.parts();
    status(shaderSource(shader, kind, ptr, len))
}
pub fn draw_buffers(buffers: &[u32]) {
    drawBuffers(buffers.as_ptr(), buffers.len());
}
pub fn invalidate_sub_framebuffer(target: u32, attachments: &[u32], x: i32, y: i32, w: i32, h: i32) {
    invalidateSubFramebuffer(target, attachments.as_ptr(), attachments.len(), x, y, w, h);
}
pub fn read_pixels_here(x: i32, y: i32, w: i32, h: i32, format: u32, type_: u32, out: &mut [u8]) {
    readPixelsHere(x, y, w, h, format, type_, out.as_mut_ptr(), out.len());
}
pub fn read_floats_here(x: i32, y: i32, w: i32, h: i32, out: &mut [f32]) {
    readPixelsHere(x, y, w, h, super::consts::RGBA, super::consts::FLOAT, out.as_mut_ptr().cast(), size_of_val(out));
}
pub fn read_words_here(x: i32, y: i32, w: i32, h: i32, format: u32, type_: u32, out: &mut [u32]) {
    readPixelsHere(x, y, w, h, format, type_, out.as_mut_ptr().cast(), size_of_val(out));
}
pub fn snapshot_keep(bytes: &[u8]) -> Result<u32, i32> {
    let at = snapshotKeep(bytes.as_ptr(), bytes.len());
    u32::try_from(at).map_err(|_| at)
}

pub fn read_guest(src: &[Extent], out: &mut [u8]) -> Result<(), i32> {
    status(readGuest(src.as_ptr(), src.len(), out.as_mut_ptr(), out.len()))
}
pub fn bind_attrib_location(program: u32, index: u32, name: &str) {
    bindAttribLocation(program, index, name.as_ptr(), name.len());
}
pub fn transform_feedback_varyings(program: u32, names: &[&str], mode: u32) {
    let names = names.join("\n");
    transformFeedbackVaryings(program, names.as_ptr(), names.len(), mode);
}
pub fn uniform_location(program: u32, name: &str) -> u32 {
    getUniformLocation(program, name.as_ptr(), name.len())
}
/// Where the source of the shader of type `type_` of `program` begins in the
/// snapshot bytes, and its length.
pub fn source_to_snapshot(program: u32, type_: u32) -> Result<(u32, u32), i32> {
    let mut len = 0;
    let at = getShaderSourceToSnapshot(program, type_, &mut len);
    u32::try_from(at).map(|at| (at, len)).map_err(|_| at)
}
/// Read the value of the uniform at `location` of `program`, of GL type
/// `type_` (`kgpu_stream::uni::TYPES`), into `out`: whether WebGL gave as
/// many words as `out` holds.
pub fn uniform_words(program: u32, location: u32, type_: u32, out: &mut [u32]) -> bool {
    let float = matches!(type_, 0x1406 | 0x8b50..=0x8b52 | 0x8b5a..=0x8b5c | 0x8b65..=0x8b6a);
    getUniform(program, location, u32::from(float), out.as_mut_ptr(), out.len()) == out.len()
}
pub fn uniform_block_index(program: u32, name: &str) -> u32 {
    getUniformBlockIndex(program, name.as_ptr(), name.len())
}
pub fn extension(name: &str) -> bool {
    getExtension(name.as_ptr(), name.len()) != 0
}
/// One line on the console.
pub fn say(line: &str) {
    diag(line.as_ptr(), line.len());
}
/// Stop here with `what` as the worker's failure: a defect of this module or of
/// the executor, whose state can no longer be trusted.
pub fn broken(what: &str) -> ! {
    defect(what.as_ptr(), what.len())
}

/// The longest info log worth a developer's console.
const LOG_BYTES: usize = 16 << 10;
fn log(read: impl FnOnce(*mut u8, usize) -> usize) -> String {
    let mut bytes: Vec<u8> = alloc::vec![0; LOG_BYTES];
    let len = read(bytes.as_mut_ptr(), bytes.len()).min(LOG_BYTES);
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}
pub fn shader_log(shader: u32) -> String {
    log(|out, cap| getShaderInfoLog(shader, out, cap))
}
pub fn program_log(program: u32) -> String {
    log(|out, cap| getProgramInfoLog(program, out, cap))
}

/// Set the uniform at `location`, of GL type `type_` (`kgpu_stream::uni::TYPES`),
/// of the program in use, from `values`, the record's words. False for a type
/// that has no call.
pub fn uniform(location: u32, type_: u32, values: &[u32]) -> bool {
    let (v, n) = (values.as_ptr(), values.len());
    match type_ {
        0x1406 => uniform1fv(location, v, n),
        0x8b50 => uniform2fv(location, v, n),
        0x8b51 => uniform3fv(location, v, n),
        0x8b52 => uniform4fv(location, v, n),
        // Integers, booleans, and each sampler type.
        0x1404 | 0x8b56 | 0x8b5e..=0x8b60 | 0x8b62 | 0x8dc1 | 0x8dc4 | 0x8dc5 | 0x8dca..=0x8dcc | 0x8dcf
        | 0x8dd2..=0x8dd4 | 0x8dd7 => uniform1iv(location, v, n),
        0x8b53 | 0x8b57 => uniform2iv(location, v, n),
        0x8b54 | 0x8b58 => uniform3iv(location, v, n),
        0x8b55 | 0x8b59 => uniform4iv(location, v, n),
        0x1405 => uniform1uiv(location, v, n),
        0x8dc6 => uniform2uiv(location, v, n),
        0x8dc7 => uniform3uiv(location, v, n),
        0x8dc8 => uniform4uiv(location, v, n),
        0x8b5a => uniformMatrix2fv(location, v, n),
        0x8b5b => uniformMatrix3fv(location, v, n),
        0x8b5c => uniformMatrix4fv(location, v, n),
        0x8b65 => uniformMatrix2x3fv(location, v, n),
        0x8b66 => uniformMatrix2x4fv(location, v, n),
        0x8b67 => uniformMatrix3x2fv(location, v, n),
        0x8b68 => uniformMatrix3x4fv(location, v, n),
        0x8b69 => uniformMatrix4x2fv(location, v, n),
        0x8b6a => uniformMatrix4x3fv(location, v, n),
        _ => return false,
    }
    true
}
