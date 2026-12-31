//! The renderer over WebGL 2 (`Backend`), for a GPU worker.
//!
//! Ownership: one GPU worker owns one WebGL 2 context (from an
//! `OffscreenCanvas(1, 1)` in browsers, or an embedder's factory on Node) and
//! this renderer owns every GL object in it. Each kgpu surface, keyed by
//! `(context, surface)`, is a framebuffer object with an RGBA8 renderbuffer
//! of its size and, for the depth configs, a DEPTH_COMPONENT24 or
//! DEPTH24_STENCIL8 renderbuffer; binding a surface makes it the target of
//! that context's clears and reads. Each kgpu texture, renderbuffer and
//! framebuffer object is a WebGL one; with a framebuffer object bound it is
//! the target of the context's clears, reads and copies, and otherwise the
//! bound surface is. Uploads arrive in tight rows and are made with
//! UNPACK_ALIGNMENT 1, except an upload from a buffer, made with the record's
//! own layout for that call.
//!
//! Each kgpu buffer has up to two WebGL buffers, its twins: WebGL 2 fixes a
//! buffer's type at its first bind ("Buffer Object Binding") and copies
//! nothing between element and other data, while a GLES 2.0 buffer may hold
//! both. The executor decides which twins exist and when one is seeded from
//! the other; here an other-data twin is bound only to COPY_WRITE_BUFFER,
//! ARRAY_BUFFER, COPY_READ_BUFFER and, for one read or upload,
//! PIXEL_PACK_BUFFER or PIXEL_UNPACK_BUFFER, and an element twin to
//! ELEMENT_ARRAY_BUFFER with this renderer's upload vertex array object bound,
//! since that binding is vertex array state, and to COPY_READ_BUFFER. A copy
//! goes between twins of one type. Each kgpu context has one vertex array
//! object, which holds its arrays.
//!
//! WHY per-context state is kept here: all kgpu contexts share one GL context,
//! whose clear values, viewport, scissor, write masks, dither, framebuffer
//! binding, generic attribute values and program in use are global, so each
//! kgpu context's values are recorded and applied whenever that context's work
//! runs. Nothing a guest can observe is decided here; the executor validated
//! every call before making it, including that a surface is bound before a
//! clear or read, and it compares `parameter` with the limits the guest driver
//! reports.
//!
//! Error checks: no call here asks WebGL whether it refused. Each kgpu
//! context's refusals stay pending as GL error flags, which the executor
//! drains once per context run (`check`), before any other context's work, and
//! after the calls it branches on. A refused bind would leave `Held` naming a
//! binding GL never made, so the executor also releases every binding at the
//! end of each run (`release_bindings`): a refusal can then leave only the
//! run's own object, or nothing, bound.
//!
//! Until `open` there is no renderer: every context is refused with `ENODEV`,
//! and a present is a frame with no picture, so the frame path (skips, relay,
//! sink, acknowledgements) runs on a machine with nothing to draw on.

mod consts;
mod copies;
pub mod gl;
mod held;
mod objects;
mod present;
mod table;
#[cfg(feature = "renderer-tests")]
pub mod test_exports;

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, ClearBuffer, DrawState, FramebufferAttach, FramebufferAttachLayer,
    ImageCreate, InvalidateFramebuffer, RenderbufferStorageMultisample, TexCopySub, TexImage, TexStorage,
    TexSubImage, TexSubImageFromBuffer, TextureCopy, TextureCopySub, TextureImage, TextureKeep, TextureSubImage, img,
};
use wasm_posix_shared::kgpu::Extent;

use crate::backend::{
    Backend, CAP_DITHER, CAP_SCISSOR_TEST, DepthStencilRegion, Present, ProgramSource, QUERY_NONE, QUERY_PASSED,
    QUERY_PENDING, ReadTarget, Twin,
};
use crate::scanout::ScanoutDecode;
use consts::*;
use copies::{Copies, DepthSource, scratch_framebuffer};
use gl::Source;
use held::{ATTRIBS, Held, ValueKind};
use objects::*;
use table::Table;

/// The largest readback the shell stages. A 4096x4096 RGBA8 image is exactly
/// this, and so is the largest buffer store (`kgpu_stream::buf::MAX_SIZE`).
const MAX_READBACK_BYTES: u32 = 64 << 20;

/// The attachment points an invalidation's mask names, bit by bit: the
/// executor's attachment table order (`fb::ATTACHMENTS`).
const INVALIDATE_POINTS: [u32; 6] = [0x8ce0, 0x8d00, 0x8d20, 0x8ce1, 0x8ce2, 0x8ce3];

/// Window depth and stencil storage, by (anchor, depth bits, stencil bits,
/// samples): one per window, beside whichever frame BO is its color, freed
/// with its anchor. A multisampled window's holds its color samples too, which
/// every frame BO is resolved from.
type WindowStorage = Vec<((u32, u8, u8, u8), WindowBuffers)>;

#[derive(Clone, Copy)]
struct WindowBuffers {
    color: u32,
    depth_stencil: u32,
}

/// The old storage `texture_orphan` gave a source up, which the run's
/// `texture_keep` calls copy from, with the parameters its object holds.
struct Orphan {
    shared: Rc<Shared>,
    target: u32,
    params: Vec<(u32, Param)>,
}

pub struct WebglBackend {
    /// `open` was called: there is a renderer.
    opened: bool,
    held: Held,
    contexts: Table<Context>,
    /// Each kgpu BO's storage, by kernel BO id: a texture that no context's
    /// table holds.
    bos: Table<u32>,
    windows: WindowStorage,
    /// EGLImages of GL objects by the executor's device key.
    images: Table<ImageStorage>,
    orphan: Option<Orphan>,
    black: BlackTextures,
    copies: Copies,
    /// The framebuffers of `texture_blit_sub`, `blit_framebuffer`'s resolve and
    /// `zero_bo`, each holding an image only for the length of its call.
    blit_target: u32,
    resolve_target: u32,
    zero_target: u32,
    display: present::Display,
}

impl WebglBackend {
    pub const fn new() -> Self {
        WebglBackend {
            opened: false,
            held: Held::new(),
            contexts: Table::new(),
            bos: Table::new(),
            windows: Vec::new(),
            images: Table::new(),
            orphan: None,
            black: Vec::new(),
            copies: Copies::new(),
            blit_target: 0,
            resolve_target: 0,
            zero_target: 0,
            display: present::Display::new(),
        }
    }

    /// The shell has a WebGL 2 context for this renderer. On a `display`
    /// machine the present program starts compiling at once, not at the first
    /// frame.
    pub fn open(&mut self, display: bool) {
        self.opened = true;
        self.held.open();
        if display && !self.is_lost() {
            // A failure is found, and said, by the first frame.
            let _ = self.display.begin_compile();
        }
    }

    fn alive(&self) -> Result<(), i32> {
        if self.is_lost() { Err(EIO) } else { Ok(()) }
    }

    fn context(&mut self, context: u32) -> Result<(&mut Context, &mut Held), i32> {
        let state = self.contexts.get_mut(context).ok_or(ENOENT)?;
        Ok((state, &mut self.held))
    }

    /// Append the depth and the stencil of the renderbuffer object `from`
    /// to the snapshot bytes, as `Backend::renderbuffer_depth_read` does.
    fn depth_read(&mut self, from: u32, size: [u32; 2], internalformat: u32, samples: i32, texels: (u32, u32))
        -> Result<u32, i32> {
        let [width, height] = size.map(|side| side as i32);
        let texel = crate::depth_stencil::texel_bytes(texels.1);
        self.alive()?;
        let Self { held, copies, .. } = self;
        let resolved = if samples == 0 { None } else { Some(copies.resolved(held, from, internalformat, width, height)?) };
        let from = DepthSource::Renderbuffer(resolved.unwrap_or(from));
        let read = copies.depth_stencil_read(held, from, internalformat, texels, width, height);
        if let Some(resolved) = resolved {
            held.delete_renderbuffer(resolved);
        }
        depth_rows(read?, texel, texels.1)
    }

    /// Append the RGBA8 pixels of the color renderbuffer object `from` to
    /// the snapshot bytes, as `Backend::renderbuffer_read` does.
    fn color_read(&mut self, from: u32, size: [u32; 2], internalformat: u32, samples: i32) -> Result<u32, i32> {
        let [width, height] = size.map(|side| side as i32);
        self.alive()?;
        let framebuffer = scratch_framebuffer(&mut self.zero_target)?;
        let Self { held, copies, .. } = self;
        let resolved = if samples == 0 { None } else { Some(copies.resolved(held, from, internalformat, width, height)?) };
        let mut at = EIO;
        if held.bind_framebuffer(READ_FRAMEBUFFER, framebuffer) {
            gl::framebufferRenderbuffer(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, resolved.unwrap_or(from));
            gl::readBuffer(COLOR_ATTACHMENT0);
            gl::pixelStorei(PACK_ALIGNMENT, 4);
            at = gl::readPixelsToSnapshot(0, 0, width, height);
            gl::framebufferRenderbuffer(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, 0);
            held.bind_sentinel();
        }
        if let Some(resolved) = resolved {
            held.delete_renderbuffer(resolved);
        }
        u32::try_from(at).map_err(|_| at)
    }

    /// The context's texture `name`, bound to its target for GL work.
    fn bound_texture(&mut self, context: u32, name: u32) -> Result<&mut Texture, i32> {
        let (state, held) = self.context(context)?;
        let texture = state.textures.get_mut(name).ok_or(ENOENT)?;
        held.bind_texture(texture.target, texture.object);
        Ok(texture)
    }

    /// The same for a call that gives it new storage.
    fn respecified_texture(&mut self, context: u32, name: u32) -> Result<&mut Texture, i32> {
        let (state, held) = self.context(context)?;
        state.textures.get_mut(name).ok_or(ENOENT)?.orphan(held)?;
        self.bound_texture(context, name)
    }

    /// The same, with the context's read target bound for a copy.
    fn copied_texture(&mut self, context: u32, name: u32) -> Result<(), i32> {
        self.bound_texture(context, name)?;
        let (state, held) = self.context(context)?;
        state.bind_read_target(held)
    }

    /// Set one of a kgpu texture's parameters: on its own sampler for a sibling
    /// (never on the shared texture object, which other holders sample too),
    /// else on its texture object.
    fn set_texture_param(&mut self, context: u32, name: u32, pname: u32, value: Param) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let texture = state.textures.get_mut(name).ok_or(ENOENT)?;
        match texture.params.iter_mut().find(|p| p.0 == pname) {
            Some(slot) => slot.1 = value,
            None => texture.params.push((pname, value)),
        }
        if let Some(sampler) = texture.sampler {
            set_sampler_param(sampler, pname, value);
            return Ok(());
        }
        held.bind_texture(texture.target, texture.object);
        match value {
            Param::Int(v) => gl::texParameteri(texture.target, pname, v),
            Param::Float(v) => gl::texParameterf(texture.target, pname, v),
        }
        Ok(())
    }

    /// Bind a twin of the context's buffer `name` for a store or a first bind,
    /// and answer the target.
    fn bind_twin(&mut self, context: u32, name: u32, twin: Twin) -> Result<u32, i32> {
        let (state, held) = self.context(context)?;
        let buffer = state.twin(name, twin)?;
        let target = match twin {
            Twin::Other => COPY_WRITE_BUFFER,
            Twin::Element => {
                held.bind_upload_vertex_array()?;
                ELEMENT_ARRAY_BUFFER
            }
        };
        held.bind_buffer(target, buffer);
        Ok(target)
    }

    /// Bind everything a draw of `context` reads, which other contexts' work
    /// shares: the target, the clear-time and draw-time state, the program, the
    /// vertex array object, the current values and the sampled units. Then make
    /// the draw, with `elements`, the name of the buffer it reads indices from.
    fn draw_with(&mut self, context: u32, elements: Option<u32>, call: impl FnOnce(&mut Held)) -> Result<(), i32> {
        let Self { contexts, held, black, .. } = self;
        let state = contexts.get(context).ok_or(ENOENT)?;
        let elements = elements.map(|name| state.twin(name, Twin::Element)).transpose()?;
        state.bind_target(held)?;
        let words = state.fixed_words();
        if held.fixed != Some(words) {
            state.apply_fixed();
            held.fixed = Some(words);
        }
        held.use_program(state.programs.get(state.program).map_or(0, |p| p.object));
        held.bind_vertex_array(state.vertex_array);
        held.vertex_attribs(&state.current);
        for (unit, bound) in state.units.iter() {
            held.active_texture(unit);
            let texture = state.textures.get(bound.texture);
            let object = match bound.texture {
                0 => black_texture(black, held, bound.target, bound.black),
                _ => texture.map_or(0, |t| t.object),
            };
            held.bind_texture(bound.target, object);
            // The guest driver chose the unit's sampling parameters: a sampler
            // object of its own, or the texture's. A texture keeps its own on
            // its texture object, so no sampler is bound for it, except a
            // sibling, whose texture object is shared storage: its own are on
            // its sampler. Every unit binds, since another context's draw may
            // have left a sampler on it.
            let sampler = match state.unit_samplers.get(unit) {
                Some(&name) => state.samplers.get(name).copied(),
                None => texture.and_then(|t| t.sampler),
            };
            held.bind_sampler(unit, sampler.unwrap_or(0));
        }
        if let Some(buffer) = elements {
            // The element binding is vertex array object state: the context's
            // own holds its indices, never the upload one.
            held.bind_buffer(ELEMENT_ARRAY_BUFFER, buffer);
        }
        call(held);
        held.arrays_read(state.enabled);
        Ok(())
    }

    /// Give kgpu renderbuffer `name` storage of `samples` samples (0: single
    /// sampled).
    fn store_renderbuffer(&mut self, context: u32, name: u32, samples: i32, format: u32, width: i32, height: i32)
        -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let renderbuffer = state.renderbuffers.get_mut(name).ok_or(ENOENT)?;
        // Re-specifying a sibling orphans it: it has its own storage again, in
        // a fresh object, since a sibling let go of its own. An image's source
        // keeps its storage for the image, and the renderbuffer gets a fresh
        // object too.
        renderbuffer.end_sibling(held);
        if renderbuffer.shared.is_some() || renderbuffer.object == 0 {
            let fresh = gl::createRenderbuffer();
            if fresh == 0 {
                return Err(ENOMEM);
            }
            renderbuffer.drop_own(held);
            renderbuffer.object = fresh;
        }
        held.bind_renderbuffer(renderbuffer.object);
        renderbuffer_storage(samples, format, width, height);
        Ok(())
    }

    /// Write "why" and a program's sources where the developer of the guest
    /// driver finds them: the guest learns of a refusal only as a faulted
    /// context.
    fn say_refused(&self, context: u32, name: u32, p: &ProgramSource<'_>, why: &str) {
        let source = |extents: &[Extent]| -> String {
            let mut bytes = alloc::vec![0; extents.iter().map(|e| e.len as usize).sum()];
            match gl::read_guest(extents, &mut bytes) {
                Ok(()) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(errno) => alloc::format!("(unreadable: {errno})"),
            }
        };
        let (vertex, fragment) = (source(p.vertex), source(p.fragment));
        gl::say(&alloc::format!(
            "kgpu: WebGL refused context {context}'s program {name} ({why}\n--- vertex ---\n{vertex}\n--- fragment ---\n{fragment}"
        ));
    }

    /// Compile and link `p` into `program` with `shaders`, or say what WebGL
    /// refused.
    fn link(program: u32, shaders: [u32; 2], p: &ProgramSource<'_>) -> Result<Table<u32>, String> {
        if program == 0 || shaders.contains(&0) {
            return Err("create): createProgram or createShader returned null".into());
        }
        for (shader, source, stage) in [(shaders[0], p.vertex, "vertex"), (shaders[1], p.fragment, "fragment")] {
            gl::shader_source(shader, Source::Guest(source)).map_err(|e| alloc::format!("{stage} source): {e}"))?;
            gl::compileShader(shader);
            if gl::getShaderParameter(shader, COMPILE_STATUS) == 0 {
                return Err(alloc::format!("{stage} compile): {}", gl::shader_log(shader)));
            }
            gl::attachShader(program, shader);
        }
        for &(location, attribute) in p.attributes {
            gl::bind_attrib_location(program, location, attribute);
        }
        // Transform feedback's varyings are program state the link reads
        // (OpenGL ES 3.0.6 §2.15.2), so they are set first.
        if !p.varyings.is_empty() {
            gl::transform_feedback_varyings(program, p.varyings, p.mode);
        }
        gl::linkProgram(program);
        if gl::getProgramParameter(program, LINK_STATUS) == 0 {
            return Err(alloc::format!("link): {}", gl::program_log(program)));
        }
        // Block i reads binding point i, where the executor binds the range the
        // guest driver chose for it before each draw: the platform's own block
        // indices need not follow the driver's.
        for (binding, block) in (0u32..).zip(p.blocks) {
            let index = gl::uniform_block_index(program, block);
            if index == INVALID_INDEX {
                return Err(alloc::format!("uniform blocks): no active uniform block {block}"));
            }
            gl::uniformBlockBinding(program, index, binding);
        }
        // The shaders stay attached: a machine checkpoint reads their sources
        // back from them (`source_read`). WebGL deletes them with the program.
        let mut uniforms = Table::new();
        for &(location, name) in p.uniforms {
            uniforms.insert(location, gl::uniform_location(program, name));
        }
        Ok(uniforms)
    }
}

/// Append the depth and the stencil that `Copies::depth_stencil_read` read
/// to the snapshot bytes, as tight rows of texels of `type_`, each of
/// `texel` bytes.
fn depth_rows([depth, stencil]: [Vec<u8>; 2], texel: usize, type_: u32) -> Result<u32, i32> {
    let mut rows = alloc::vec![0; depth.len() / 4 * texel];
    let pixels = depth.as_chunks().0.iter().zip(stencil.as_chunks::<4>().0);
    for ((depth, stencil), out) in pixels.zip(rows.chunks_exact_mut(texel)) {
        crate::depth_stencil::join_texel(f32::from_le_bytes(*depth), stencil[0], type_, out);
    }
    gl::snapshot_keep(&rows)
}

/// The format GL pairs with a glReadPixels type the executor checked (ES
/// 3.0.6 §4.3.2), and the bytes a pixel takes: RGBA bytes, RGBA floats from a
/// floating-point buffer (WebGL 2 with EXT_color_buffer_float), RGBA_INTEGER
/// words from an integer one, or one packed word from an RGB10_A2 one.
fn read_format(type_: u32) -> Option<(u32, u32)> {
    match type_ {
        UNSIGNED_BYTE | UNSIGNED_INT_2_10_10_10_REV => Some((RGBA, 4)),
        FLOAT => Some((RGBA, 16)),
        INT | UNSIGNED_INT => Some((RGBA_INTEGER, 16)),
        _ => None,
    }
}

impl Backend for WebglBackend {
    fn create_context(&mut self, context: u32) -> Result<(), i32> {
        if !self.opened {
            return Err(ENODEV);
        }
        if self.contexts.contains(context) {
            return Err(EEXIST);
        }
        self.alive()?;
        let vertex_array = gl::createVertexArray();
        if vertex_array == 0 {
            return Err(ENOMEM);
        }
        self.contexts.insert(context, Context::new(vertex_array));
        Ok(())
    }

    fn destroy_context(&mut self, context: u32) {
        let Some(state) = self.contexts.remove(context) else { return };
        let lost = self.is_lost();
        let held = &mut self.held;
        state.surfaces.into_values().for_each(|surface| surface.release(held));
        state.textures.into_values().for_each(|mut texture| texture.release(held));
        // Each element twin is detached from the upload vertex array object by
        // deleting it with that bound; the context's own goes with it.
        if held.upload_vertex_array != 0 {
            held.bind_vertex_array(held.upload_vertex_array);
        }
        state.buffers.into_values().flatten().filter(|&b| b != 0).for_each(|buffer| held.delete_buffer(buffer));
        held.delete_vertex_array(state.vertex_array);
        state.framebuffers.into_values().for_each(|framebuffer| held.delete_framebuffer(framebuffer));
        for mut renderbuffer in state.renderbuffers.into_values() {
            renderbuffer.end_sibling(held);
            renderbuffer.drop_own(held);
        }
        state.samplers.into_values().for_each(|sampler| held.delete_sampler(sampler));
        // The executor ended and deleted every segment first; any left is
        // released all the same.
        if !lost {
            state.queries.into_values().for_each(|object| gl::deleteQuery(object));
        }
        for program in state.programs.into_values() {
            program.uniforms.into_values().for_each(|object| gl::forgetUniformLocation(object));
            held.delete_program(program.object);
        }
    }

    fn create_surface(&mut self, context: u32, name: u32, width: u32, height: u32, depth_bits: u8, stencil_bits: u8,
        rgb: bool) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, held) = self.context(context)?;
        if state.surfaces.contains(name) {
            return Err(EEXIST);
        }
        let depth = depth_stencil_format(depth_bits, stencil_bits)?;
        if lost {
            return Err(EIO);
        }
        let (width, height) = (width as i32, height as i32);
        let surface = Surface {
            framebuffer: gl::createFramebuffer(),
            renderbuffer: gl::createRenderbuffer(),
            depth_stencil: if depth.is_some() { gl::createRenderbuffer() } else { 0 },
            window: None,
        };
        if surface.framebuffer == 0 || surface.renderbuffer == 0 || (depth.is_some() && surface.depth_stencil == 0) {
            surface.release(held);
            return Err(ENOMEM);
        }
        held.bind_renderbuffer(surface.renderbuffer);
        // An RGB8 config's pbuffer reads alpha 1.
        gl::renderbufferStorage(RENDERBUFFER, if rgb { RGB8 } else { RGBA8 }, width, height);
        held.bind_framebuffer(FRAMEBUFFER, surface.framebuffer);
        gl::framebufferRenderbuffer(FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, surface.renderbuffer);
        if let Some((format, attachment)) = depth {
            held.bind_renderbuffer(surface.depth_stencil);
            gl::renderbufferStorage(RENDERBUFFER, format, width, height);
            gl::framebufferRenderbuffer(FRAMEBUFFER, attachment, RENDERBUFFER, surface.depth_stencil);
        }
        // Incomplete is a status WebGL answers, not an error flag: the surface
        // is refused here. Errors stay for the run check.
        if gl::checkFramebufferStatus(FRAMEBUFFER) != FRAMEBUFFER_COMPLETE {
            surface.release(held);
            return Err(EIO);
        }
        state.surfaces.insert(name, surface);
        Ok(())
    }

    fn destroy_surface(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        if let Some(surface) = state.surfaces.remove(name) {
            if state.bound == name {
                state.bound = 0;
            }
            surface.release(held);
        }
    }

    fn bind_surface(&mut self, context: u32, name: u32) {
        if let Ok((state, _)) = self.context(context) {
            state.bound = if state.surfaces.contains(name) { name } else { 0 };
        }
    }

    fn viewport(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        if let Ok((state, _)) = self.context(context) {
            state.viewport = [x, y, w, h];
        }
    }
    fn clear_color(&mut self, context: u32, rgba: [f32; 4]) {
        if let Ok((state, _)) = self.context(context) {
            state.clear_color = rgba;
        }
    }
    fn scissor(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32) {
        if let Ok((state, _)) = self.context(context) {
            state.scissor = [x, y, w, h];
        }
    }
    fn set_enabled(&mut self, context: u32, cap: u32, on: bool) {
        let Ok((state, _)) = self.context(context) else { return };
        match cap {
            CAP_SCISSOR_TEST => state.scissor_test = on,
            CAP_DITHER => state.dither = on,
            _ => {}
        }
    }
    fn color_mask(&mut self, context: u32, rgba: [bool; 4]) {
        if let Ok((state, _)) = self.context(context) {
            state.color_mask = rgba;
        }
    }
    fn depth_mask(&mut self, context: u32, on: bool) {
        if let Ok((state, _)) = self.context(context) {
            state.depth_mask = on;
        }
    }
    fn stencil_mask(&mut self, context: u32, front: u32, back: u32) {
        if let Ok((state, _)) = self.context(context) {
            state.stencil_mask = [front, back];
        }
    }
    fn clear_depth(&mut self, context: u32, depth: f32) {
        if let Ok((state, _)) = self.context(context) {
            state.clear_depth = depth;
        }
    }
    fn clear_stencil(&mut self, context: u32, stencil: i32) {
        if let Ok((state, _)) = self.context(context) {
            state.clear_stencil = stencil;
        }
    }

    fn clear(&mut self, context: u32, mask: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        state.bind_clear_target(held)?;
        let [r, g, b, a] = state.clear_color;
        gl::clearColor(r, g, b, a);
        gl::clearDepth(state.clear_depth);
        gl::clearStencil(state.clear_stencil);
        // A surface was checked complete when it was made; a framebuffer object
        // is complete because the guest driver said so, and a WebGL 2 that
        // disagrees refuses the clear, which the run check reports.
        gl::clear(mask);
        Ok(())
    }

    fn clear_buffer(&mut self, context: u32, c: &ClearBuffer) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        state.bind_clear_target(held)?;
        // The executor checked the record: one call per buffer, the value words
        // taken as the type the guest named.
        match (c.buffer, c.kind) {
            (COLOR, 0) => gl::clearBufferfv(COLOR, c.drawbuffer, c.value.as_ptr()),
            (COLOR, 1) => gl::clearBufferiv(COLOR, c.drawbuffer, c.value.as_ptr()),
            (COLOR, _) => gl::clearBufferuiv(COLOR, c.drawbuffer, c.value.as_ptr()),
            (DEPTH, _) => gl::clearBufferfv(DEPTH, 0, [c.depth.to_bits(), 0, 0, 0].as_ptr()),
            (STENCIL, _) => gl::clearBufferiv(STENCIL, 0, [c.stencil as u32, 0, 0, 0].as_ptr()),
            _ => gl::clearBufferfi(DEPTH_STENCIL, 0, c.depth, c.stencil),
        }
        Ok(())
    }

    fn blit_framebuffer(&mut self, context: u32, b: &BlitFramebuffer) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, resolve_target, .. } = self;
        let state = contexts.get(context).ok_or(ENOENT)?;
        let (from, to) = (state.framebuffer(b.read)?, state.framebuffer(b.draw)?);
        // Of the fragment operations only the scissor test affects a blit (ES
        // 3.0.6 §4.3.3): the context's own, which its later draws and clears
        // apply again too.
        held.fixed = None;
        let blit = || {
            state.apply_scissor();
            let ([sx0, sy0, sx1, sy1], [dx0, dy0, dx1, dy1]) = (b.src, b.dst);
            gl::blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, b.mask, b.filter);
        };
        // A refused bind leaves the sentinel at that target, so the blit fails
        // with INVALID_FRAMEBUFFER_OPERATION, which the run's check reports,
        // and touches nothing.
        let r = &b.resolve;
        if r.width == 0 {
            held.bind_framebuffer(READ_FRAMEBUFFER, from);
            held.bind_framebuffer(DRAW_FRAMEBUFFER, to);
            blit();
            return Ok(());
        }
        // WebGL 2 resolves a multisampled read only rectangle for rectangle,
        // and these mirror each other (a window is stored top row first); nor
        // does it blit within one image. Copy the read framebuffer's first
        // `width` by `height` into single-sampled images of the read buffers'
        // formats, unscissored, then blit that copy onto `dst`.
        if lost {
            return Err(EIO);
        }
        let resolve = scratch_framebuffer(resolve_target)?;
        if !held.bind_framebuffer(DRAW_FRAMEBUFFER, resolve) {
            return Ok(());
        }
        // One depth-stencil image holds both when the executor names one format
        // for both points.
        let both = r.depth != 0 && r.depth == r.stencil;
        let points = [
            (COLOR_ATTACHMENT0, r.color),
            (if both { DEPTH_STENCIL_ATTACHMENT } else { DEPTH_ATTACHMENT }, r.depth),
            (STENCIL_ATTACHMENT, if both { 0 } else { r.stencil }),
        ];
        let points = || points.into_iter().filter(|p| p.1 != 0);
        let mut images = Vec::new();
        for (attachment, format) in points() {
            let image = gl::createRenderbuffer();
            if image == 0 {
                break;
            }
            images.push(image);
            held.bind_renderbuffer(image);
            gl::renderbufferStorage(RENDERBUFFER, format, r.width, r.height);
            gl::framebufferRenderbuffer(DRAW_FRAMEBUFFER, attachment, RENDERBUFFER, image);
        }
        let whole = images.len() == points().count();
        if whole {
            // The draw buffers of a new framebuffer are COLOR_ATTACHMENT0, and
            // the read buffer too: the scratch images are written, then read.
            held.bind_framebuffer(READ_FRAMEBUFFER, from);
            gl::disable(SCISSOR_TEST);
            gl::blitFramebuffer(0, 0, r.width, r.height, 0, 0, r.width, r.height, b.mask, NEAREST);
            held.bind_framebuffer(READ_FRAMEBUFFER, resolve);
            held.bind_framebuffer(DRAW_FRAMEBUFFER, to);
            blit();
        }
        // Detached before deletion: WebGL detaches a deleted renderbuffer only
        // from the bound framebuffer.
        if held.bind_framebuffer(DRAW_FRAMEBUFFER, resolve) {
            for (attachment, _) in points() {
                gl::framebufferRenderbuffer(DRAW_FRAMEBUFFER, attachment, RENDERBUFFER, 0);
            }
        }
        images.into_iter().for_each(|image| held.delete_renderbuffer(image));
        held.bind_sentinel();
        if whole { Ok(()) } else { Err(ENOMEM) }
    }

    fn framebuffer_color(&mut self, context: u32, framebuffer: u32, size: [i32; 2], src: &[Extent]) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, copies, .. } = self;
        let target = contexts.get(context).ok_or(ENOENT)?.framebuffer(framebuffer)?;
        if lost {
            return Err(EIO);
        }
        let [width, height] = size;
        copies.color_by_draw(held, target, width, height, Source::guest(Some(src)))
    }

    fn framebuffer_depth_stencil(&mut self, context: u32, framebuffer: u32, rect: [i32; 4], depth: Option<&[f32]>,
        stencil: Option<&[u8]>) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, copies, .. } = self;
        let target = contexts.get(context).ok_or(ENOENT)?.framebuffer(framebuffer)?;
        let texels = i64::from(rect[2]) * i64::from(rect[3]);
        let lengths = [depth.map(<[f32]>::len), stencil.map(<[u8]>::len)];
        if lengths.into_iter().flatten().any(|len| len as i64 != texels) {
            return Err(EINVAL);
        }
        if lost {
            return Err(EIO);
        }
        copies.framebuffer_depth_stencil_by_draw(held, target, rect, depth.map(bytes_of), stencil)
    }

    fn invalidate_framebuffer(&mut self, context: u32, i: &InvalidateFramebuffer) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        if !held.bind_framebuffer(FRAMEBUFFER, state.framebuffer(i.framebuffer)?) {
            return Ok(());
        }
        // A surface is a framebuffer object of WebGL's too, so its color, depth
        // and stencil are attachment points like any object's.
        let named = |&(bit, _): &(usize, u32)| i.attachments & (1 << bit) != 0;
        let points: Vec<u32> = INVALIDATE_POINTS.into_iter().enumerate().filter(named).map(|p| p.1).collect();
        gl::invalidate_sub_framebuffer(FRAMEBUFFER, &points, i.x, i.y, i.w, i.h);
        Ok(())
    }

    fn read_pixels(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, type_: u32, dst: ReadTarget)
        -> Result<(), i32> {
        // The executor hands exactly the bytes the read writes.
        let (format, pixel) = read_format(type_).ok_or(EINVAL)?;
        let bytes = i64::from(w) * i64::from(h) * i64::from(pixel);
        if w < 0 || h < 0 || i64::from(dst.len) != bytes {
            return Err(EINVAL);
        }
        if dst.len > MAX_READBACK_BYTES {
            return Err(ENOMEM);
        }
        let (state, held) = self.context(context)?;
        state.bind_read_target(held)?;
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        gl::readPixels(x, y, w, h, format, type_, context, dst.seqno, dst.buffer, dst.offset, dst.len);
        // The executor checks the run before the shell posts the read.
        Ok(())
    }

    fn create_texture(&mut self, context: u32, name: u32, target: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.textures.contains(name) {
            return Err(EEXIST);
        }
        if !TEXTURE_TARGETS.contains(&target) {
            return Err(EINVAL);
        }
        if lost {
            return Err(EIO);
        }
        let object = gl::createTexture();
        if object == 0 {
            return Err(ENOMEM);
        }
        state.textures.insert(name, Texture { object, target, params: Vec::new(), sampler: None, shared: None });
        Ok(())
    }

    fn destroy_texture(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        if let Some(mut texture) = state.textures.remove(name) {
            texture.release(held);
            // Its units sample float black, which the guest driver knows.
            for unit in state.units.values_mut().filter(|u| u.texture == name) {
                (unit.texture, unit.black) = (0, 0);
            }
        }
    }

    fn texture_image(&mut self, context: u32, t: &TextureImage, src: Option<&[Extent]>) -> Result<(), i32> {
        self.respecified_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        gl::tex_image_2d(t.face, t.level, t.internalformat, t.width, t.height, t.format, t.type_, Source::guest(src))
    }

    fn texture_sub_image(&mut self, context: u32, t: &TextureSubImage, src: &[Extent]) -> Result<(), i32> {
        self.bound_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        gl::tex_sub_image_2d(t.face, t.level, t.x, t.y, t.width, t.height, t.format, t.type_, Source::Guest(src))
    }

    fn texture_sub_image_bytes(&mut self, context: u32, t: &TextureSubImage, src: &[u8]) -> Result<(), i32> {
        self.bound_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        gl::tex_sub_image_2d(t.face, t.level, t.x, t.y, t.width, t.height, t.format, t.type_, Source::Bytes(src))
    }

    fn texture_copy(&mut self, context: u32, t: &TextureCopy) -> Result<(), i32> {
        self.respecified_texture(context, t.texture)?;
        self.copied_texture(context, t.texture)?;
        gl::copyTexImage2D(t.face, t.level, t.internalformat, t.x, t.y, t.width, t.height);
        Ok(())
    }

    fn texture_copy_sub(&mut self, context: u32, t: &TextureCopySub) -> Result<(), i32> {
        self.copied_texture(context, t.texture)?;
        gl::copyTexSubImage2D(t.face, t.level, t.xoffset, t.yoffset, t.x, t.y, t.width, t.height);
        Ok(())
    }

    fn texture_blit_sub(&mut self, context: u32, t: &TextureCopySub) -> Result<(), i32> {
        let Self { contexts, held, blit_target, .. } = self;
        let state = contexts.get(context).ok_or(ENOENT)?;
        let texture = state.textures.get(t.texture).ok_or(ENOENT)?;
        state.bind_read_target(held)?;
        let framebuffer = scratch_framebuffer(blit_target)?;
        if !held.bind_framebuffer(DRAW_FRAMEBUFFER, framebuffer) {
            return Ok(());
        }
        gl::framebufferTexture2D(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, t.face, texture.object, t.level);
        let complete = gl::checkFramebufferStatus(DRAW_FRAMEBUFFER) == FRAMEBUFFER_COMPLETE;
        if complete {
            // Of the fragment operations only the scissor test affects a blit
            // (ES 3.0.6 §4.3.3), and a copy obeys none; clears apply each
            // context's own scissor again.
            held.fixed = None;
            gl::disable(SCISSOR_TEST);
            // A flipped copy (a window surface's source, stored top row first)
            // lands with its rows reversed: destination y runs from the top of
            // the rectangle down.
            let (bottom, top) = (t.yoffset, t.yoffset + t.height);
            let (dy0, dy1) = if t.flip_y { (top, bottom) } else { (bottom, top) };
            gl::blitFramebuffer(t.x, t.y, t.x + t.width, t.y + t.height, t.xoffset, dy0, t.xoffset + t.width, dy1,
                COLOR_BUFFER_BIT, NEAREST);
        }
        gl::framebufferTexture2D(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        held.bind_sentinel();
        // An image WebGL 2 cannot attach here (a level past its texture's mipmap
        // range, say) is copied by the executor another way. The executor checks
        // the run before it decides.
        if complete { Ok(()) } else { Err(ENOTSUP) }
    }

    fn read_rgba8(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, out: &mut [u8]) -> Result<(), i32> {
        if w < 0 || h < 0 || out.len() as i64 != i64::from(w) * i64::from(h) * 4 {
            return Err(EINVAL);
        }
        let (state, held) = self.context(context)?;
        state.bind_read_target(held)?;
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        gl::read_pixels_here(x, y, w, h, RGBA, UNSIGNED_BYTE, out);
        Ok(())
    }

    fn tex_image_3d(&mut self, context: u32, t: &TexImage, src: Option<&[Extent]>) -> Result<(), i32> {
        self.bound_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let size = [t.width, t.height, t.depth];
        gl::tex_image_3d(t.target, t.level, t.internalformat, size, t.format, t.type_, Source::guest(src))
    }

    fn tex_sub_image_3d(&mut self, context: u32, t: &TexSubImage, src: &[Extent]) -> Result<(), i32> {
        self.bound_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let (at, size) = ([t.x, t.y, t.z], [t.width, t.height, t.depth]);
        gl::tex_sub_image_3d(t.target, t.level, at, size, t.format, t.type_, Source::Guest(src))
    }

    fn tex_sub_image_3d_bytes(&mut self, context: u32, t: &TexSubImage, src: &[u8]) -> Result<(), i32> {
        self.bound_texture(context, t.texture)?;
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let (at, size) = ([t.x, t.y, t.z], [t.width, t.height, t.depth]);
        gl::tex_sub_image_3d(t.target, t.level, at, size, t.format, t.type_, Source::Bytes(src))
    }

    fn depth_stencil_sub_image(&mut self, context: u32, r: &DepthStencilRegion, depth: &[f32], stencil: &[u8])
        -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, copies, .. } = self;
        let state = contexts.get(context).ok_or(ENOENT)?;
        let own = state.textures.get(r.texture).ok_or(ENOENT)?;
        let texels = i64::from(r.width) * i64::from(r.height);
        // A depth-stencil image is never an EGLImage sibling, whose level range
        // is not its own.
        if own.sampler.is_some() || depth.len() as i64 != texels || stencil.len() as i64 != texels {
            return Err(EINVAL);
        }
        if lost {
            return Err(EIO);
        }
        copies.depth_stencil_by_draw(held, own, r, bytes_of(depth), stencil)
    }

    fn tex_copy_sub_3d(&mut self, context: u32, t: &TexCopySub) -> Result<(), i32> {
        self.copied_texture(context, t.texture)?;
        gl::copyTexSubImage3D(t.target, t.level, t.xoffset, t.yoffset, t.zoffset, t.x, t.y, t.width, t.height);
        Ok(())
    }

    fn tex_sub_image_from_buffer(&mut self, context: u32, t: &TexSubImageFromBuffer) -> Result<(), i32> {
        let unpack = self.context(context)?.0.twin(t.buffer, Twin::Other)?;
        self.bound_texture(context, t.texture)?;
        self.held.bind_buffer(PIXEL_UNPACK_BUFFER, unpack);
        gl::pixelStorei(UNPACK_ALIGNMENT, t.alignment as i32);
        gl::pixelStorei(UNPACK_ROW_LENGTH, t.row_length);
        gl::pixelStorei(UNPACK_IMAGE_HEIGHT, t.image_height);
        let src = Source::Buffer(t.offset);
        let done = if matches!(t.target, TEXTURE_3D | TEXTURE_2D_ARRAY) {
            let (at, size) = ([t.x, t.y, t.z], [t.width, t.height, t.depth]);
            gl::tex_sub_image_3d(t.target, t.level, at, size, t.format, t.type_, src)
        } else {
            gl::tex_sub_image_2d(t.target, t.level, t.x, t.y, t.width, t.height, t.format, t.type_, src)
        };
        // With an unpack buffer bound WebGL refuses every upload from memory,
        // and every other upload here is tight rows: both are restored at once.
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        gl::pixelStorei(UNPACK_ROW_LENGTH, 0);
        gl::pixelStorei(UNPACK_IMAGE_HEIGHT, 0);
        self.held.bind_buffer(PIXEL_UNPACK_BUFFER, 0);
        done
    }

    fn tex_storage(&mut self, context: u32, t: &TexStorage) -> Result<(), i32> {
        self.respecified_texture(context, t.texture)?;
        if matches!(t.target, TEXTURE_3D | TEXTURE_2D_ARRAY) {
            gl::texStorage3D(t.target, t.levels, t.internalformat, t.width, t.height, t.depth);
        } else {
            gl::texStorage2D(t.target, t.levels, t.internalformat, t.width, t.height);
        }
        Ok(())
    }

    fn texture_param(&mut self, context: u32, texture: u32, pname: u32, value: u32) -> Result<(), i32> {
        self.set_texture_param(context, texture, pname, Param::Int(value as i32))
    }
    fn texture_param_f(&mut self, context: u32, texture: u32, pname: u32, value: f32) -> Result<(), i32> {
        self.set_texture_param(context, texture, pname, Param::Float(value))
    }

    fn generate_mipmap(&mut self, context: u32, texture: u32) -> Result<(), i32> {
        let texture = self.bound_texture(context, texture)?;
        gl::generateMipmap(texture.target);
        Ok(())
    }

    fn create_buffer(&mut self, context: u32, name: u32, twin: Twin) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.twin(name, twin).is_ok() {
            return Err(EEXIST);
        }
        if lost {
            return Err(EIO);
        }
        let buffer = gl::createBuffer();
        if buffer == 0 {
            return Err(ENOMEM);
        }
        if !state.buffers.contains(name) {
            state.buffers.insert(name, [0; 2]);
        }
        if let Some(twins) = state.buffers.get_mut(name) {
            twins[twin as usize] = buffer;
        }
        // The first bind fixes the WebGL buffer type.
        self.bind_twin(context, name, twin).map(|_| ())
    }

    fn destroy_buffer(&mut self, context: u32, name: u32, twin: Twin) {
        let Ok((state, held)) = self.context(context) else { return };
        let Ok(buffer) = state.twin(name, twin) else { return };
        // Deleting a buffer detaches it from the bound vertex array object only
        // (ES 3.0.6 §2.10.1, which WebGL 2 follows), so the one that may hold
        // this twin is bound first: the context's, whose arrays read the
        // other-data twin, or the upload one, which holds an element twin's
        // binding. One left holding a deleted twin would keep it alive.
        match twin {
            Twin::Other => held.bind_vertex_array(state.vertex_array),
            Twin::Element => {
                // An indexed draw binds the element twin into the context's own
                // vertex array object, so it is detached there first.
                if held.holds_elements(state.vertex_array, buffer) {
                    held.bind_vertex_array(state.vertex_array);
                    held.bind_buffer(ELEMENT_ARRAY_BUFFER, 0);
                }
                if held.upload_vertex_array != 0 {
                    held.bind_vertex_array(held.upload_vertex_array);
                }
            }
        }
        held.delete_buffer(buffer);
        if let Some(twins) = state.buffers.get_mut(name) {
            twins[twin as usize] = 0;
            if *twins == [0; 2] {
                state.buffers.remove(name);
            }
        }
    }

    fn buffer_data(&mut self, context: u32, buffer: u32, twin: Twin, size: u32, usage: u32, src: Option<&[Extent]>)
        -> Result<(), i32> {
        let target = self.bind_twin(context, buffer, twin)?;
        gl::buffer_data(target, size, usage, Source::guest(src))
    }

    fn buffer_sub_data(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, src: &[Extent]) -> Result<(), i32> {
        let target = self.bind_twin(context, buffer, twin)?;
        gl::buffer_sub_data(target, offset, Source::Guest(src))
    }

    fn seed_buffer(&mut self, context: u32, buffer: u32, from: Twin, size: u32, usage: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let source = state.twin(buffer, from)?;
        state.twin(buffer, from.opposite())?;
        // Both types may be bound for reading at COPY_READ_BUFFER. The read
        // waits for the GPU's earlier writes, in this worker only: the guest
        // does not wait.
        held.bind_buffer(COPY_READ_BUFFER, source);
        let target = self.bind_twin(context, buffer, from.opposite())?;
        gl::seedBufferData(COPY_READ_BUFFER, target, size, usage);
        Ok(())
    }

    fn copy_buffer(&mut self, context: u32, twin: Twin, read: u32, write: u32, read_offset: u32, write_offset: u32,
        size: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let source = state.twin(read, twin)?;
        state.twin(write, twin)?;
        // The executor names twins of one type: WebGL 2 refuses a copy between
        // element and other data. Either type is read at COPY_READ_BUFFER; the
        // destination is bound as its writes are.
        held.bind_buffer(COPY_READ_BUFFER, source);
        let target = self.bind_twin(context, write, twin)?;
        gl::copyBufferSubData(COPY_READ_BUFFER, target, read_offset, write_offset, size);
        Ok(())
    }

    fn read_pixels_to_buffer(&mut self, context: u32, x: i32, y: i32, w: i32, h: i32, type_: u32, buffer: u32,
        offset: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        state.bind_read_target(held)?;
        let pack = state.twin(buffer, Twin::Other)?;
        let (format, _) = read_format(type_).ok_or(EINVAL)?;
        // RGBA rows are whole words, so the default alignment packs them tight,
        // as the executor placed them.
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        held.bind_buffer(PIXEL_PACK_BUFFER, pack);
        gl::readPixelsToBuffer(x, y, w, h, format, type_, offset);
        // With a pack buffer bound WebGL refuses every read into memory, so it
        // is unbound at once.
        held.bind_buffer(PIXEL_PACK_BUFFER, 0);
        Ok(())
    }

    fn read_buffer(&mut self, context: u32, buffer: u32, twin: Twin, offset: u32, dst: ReadTarget) -> Result<(), i32> {
        if dst.len > MAX_READBACK_BYTES {
            return Err(ENOMEM);
        }
        let (state, held) = self.context(context)?;
        // Either type may be read at COPY_READ_BUFFER. The read waits for the
        // GPU's earlier writes to it, in this worker; the guest waits for the
        // submission.
        held.bind_buffer(COPY_READ_BUFFER, state.twin(buffer, twin)?);
        gl::getBufferSubData(COPY_READ_BUFFER, offset, context, dst.seqno, dst.buffer, dst.offset, dst.len);
        Ok(())
    }

    fn read_guest(&mut self, src: &[Extent], out: &mut [u8]) -> Result<(), i32> {
        gl::read_guest(src, out)
    }

    fn create_program(&mut self, context: u32, name: u32, p: &ProgramSource<'_>) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.programs.contains(name) {
            return Err(EEXIST);
        }
        if lost {
            return Err(EIO);
        }
        let object = gl::createProgram();
        let shaders = [gl::createShader(VERTEX_SHADER), gl::createShader(FRAGMENT_SHADER)];
        let linked = Self::link(object, shaders, p);
        shaders.into_iter().filter(|&s| s != 0).for_each(|object| gl::deleteShader(object));
        match linked {
            Ok(uniforms) => {
                state.programs.insert(name, Program { object, uniforms });
                Ok(())
            }
            Err(why) => {
                if object != 0 {
                    gl::deleteProgram(object);
                }
                // Once the renderer is lost every compile and link fails, with
                // an empty log: that is the loss, which the GPU worker reports,
                // not WebGL refusing what the driver emitted.
                self.alive()?;
                self.say_refused(context, name, p, &why);
                Err(EPROTO)
            }
        }
    }

    fn destroy_program(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        if let Some(program) = state.programs.remove(name) {
            program.uniforms.into_values().for_each(|object| gl::forgetUniformLocation(object));
            // The executor never destroys the program its context uses, but GL
            // may still hold it for a call of another context's.
            held.delete_program(program.object);
        }
    }

    fn use_program(&mut self, context: u32, name: u32) {
        // GL's program is installed per call; this is the context's, which its
        // draws install.
        if let Ok((state, _)) = self.context(context) {
            state.program = name;
        }
    }

    fn uniform(&mut self, context: u32, program: u32, location: u32, type_: u32, _count: u32, values: &[u32])
        -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let program = state.programs.get(program).ok_or(ENOENT)?;
        // 0: WebGL found the uniform inactive (unreached from main), so setting
        // it has no effect; the guest driver keeps its value.
        let at = program.uniforms.get(location).copied().unwrap_or(0);
        if at == 0 {
            return Ok(());
        }
        // WebGL sets the uniforms of the program in use, which is GL state all
        // contexts share: each call installs the program it needs.
        held.use_program(program.object);
        if gl::uniform(at, type_, values) { Ok(()) } else { Err(ENOENT) }
    }

    fn uniform_buffer(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let object = if buffer == 0 { 0 } else { state.twin(buffer, Twin::Other)? };
        held.bind_uniform_point(index, object, offset, size);
        Ok(())
    }

    fn attrib_pointer(&mut self, context: u32, p: &AttribPointer) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let buffer = state.twin(p.buffer, Twin::Other)?;
        held.bind_vertex_array(state.vertex_array);
        held.bind_buffer(ARRAY_BUFFER, buffer);
        gl::vertexAttribPointer(p.index, p.size, p.type_, u32::from(p.normalized), p.stride, p.offset);
        Ok(())
    }

    fn attrib_i_pointer(&mut self, context: u32, p: &AttribIPointer) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let buffer = state.twin(p.buffer, Twin::Other)?;
        held.bind_vertex_array(state.vertex_array);
        held.bind_buffer(ARRAY_BUFFER, buffer);
        gl::vertexAttribIPointer(p.index, p.size, p.type_, p.stride, p.offset);
        Ok(())
    }

    fn attrib_enable(&mut self, context: u32, index: u32, enabled: bool) {
        let Ok((state, held)) = self.context(context) else { return };
        held.bind_vertex_array(state.vertex_array);
        if enabled {
            state.enabled |= 1 << index;
            gl::enableVertexAttribArray(index);
        } else {
            state.enabled &= !(1 << index);
            gl::disableVertexAttribArray(index);
        }
    }

    fn attrib_current(&mut self, context: u32, index: u32, value: [f32; 4]) {
        self.set_current(context, index, ValueKind::Float, value.map(f32::to_bits));
    }
    fn attrib_current_i(&mut self, context: u32, index: u32, unsigned: bool, value: [u32; 4]) {
        self.set_current(context, index, if unsigned { ValueKind::Uint } else { ValueKind::Int }, value);
    }

    fn attrib_divisor(&mut self, context: u32, index: u32, divisor: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        held.bind_vertex_array(state.vertex_array);
        gl::vertexAttribDivisor(index, divisor);
    }

    fn attrib_detach(&mut self, context: u32, index: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        held.bind_vertex_array(state.vertex_array);
        // WebGL 2 takes a null array buffer for an offset of 0.
        held.bind_buffer(ARRAY_BUFFER, 0);
        gl::vertexAttribPointer(index, 4, FLOAT, 0, 0, 0);
        gl::disableVertexAttribArray(index);
        state.enabled &= !(1 << index);
    }

    fn draw_state(&mut self, context: u32, draw: &DrawState) {
        if let Ok((state, _)) = self.context(context) {
            state.draw = *draw;
        }
    }

    fn texture_bind(&mut self, context: u32, unit: u32, target: u32, texture: u32) {
        if let Ok((state, _)) = self.context(context) {
            state.units.insert(unit, Unit { target, texture, black: 0 });
        }
    }
    fn texture_bind_black(&mut self, context: u32, unit: u32, target: u32, kind: u32) {
        if let Ok((state, _)) = self.context(context) {
            state.units.insert(unit, Unit { target, texture: 0, black: kind });
        }
    }

    fn create_sampler(&mut self, context: u32, name: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.samplers.contains(name) {
            return Err(EEXIST);
        }
        if lost {
            return Err(EIO);
        }
        let sampler = gl::createSampler();
        if sampler == 0 {
            return Err(ENOMEM);
        }
        state.samplers.insert(name, sampler);
        Ok(())
    }

    fn destroy_sampler(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        if let Some(sampler) = state.samplers.remove(name) {
            state.unit_samplers.retain(|_, &s| s != name);
            held.delete_sampler(sampler);
        }
    }

    fn sampler_param(&mut self, context: u32, name: u32, pname: u32, value: u32) -> Result<(), i32> {
        let sampler = *self.context(context)?.0.samplers.get(name).ok_or(ENOENT)?;
        gl::samplerParameteri(sampler, pname, value as i32);
        Ok(())
    }
    fn sampler_param_f(&mut self, context: u32, name: u32, pname: u32, value: f32) -> Result<(), i32> {
        let sampler = *self.context(context)?.0.samplers.get(name).ok_or(ENOENT)?;
        gl::samplerParameterf(sampler, pname, value);
        Ok(())
    }

    fn sampler_bind(&mut self, context: u32, unit: u32, name: u32) {
        let Ok((state, _)) = self.context(context) else { return };
        if name == 0 {
            state.unit_samplers.remove(unit);
        } else {
            state.unit_samplers.insert(unit, name);
        }
    }

    fn draw(&mut self, context: u32, mode: u32, first: u32, count: u32) -> Result<(), i32> {
        self.draw_with(context, None, |_| gl::drawArrays(mode, first, count))
    }
    fn draw_indexed(&mut self, context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32)
        -> Result<(), i32> {
        self.draw_with(context, Some(buffer), |_| gl::drawElements(mode, count, type_, offset))
    }
    fn draw_instanced(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32) -> Result<(), i32> {
        self.draw_with(context, None, |_| gl::drawArraysInstanced(mode, first, count, instances))
    }
    fn draw_indexed_instanced(&mut self, context: u32, mode: u32, count: u32, type_: u32, buffer: u32, offset: u32,
        instances: u32) -> Result<(), i32> {
        self.draw_with(context, Some(buffer), |_| gl::drawElementsInstanced(mode, count, type_, offset, instances))
    }

    fn feedback_range(&mut self, context: u32, index: u32, buffer: u32, offset: u32, size: u32) -> Result<(), i32> {
        // Unbinding names no buffer and is never refused. A range bind also
        // binds the generic TRANSFORM_FEEDBACK_BUFFER point, which the unbind
        // clears again; `Held` never names it.
        if buffer == 0 {
            gl::bindBufferBase(TRANSFORM_FEEDBACK_BUFFER, index, 0);
        } else {
            let object = self.context(context)?.0.twin(buffer, Twin::Other)?;
            gl::bindBufferRange(TRANSFORM_FEEDBACK_BUFFER, index, object, offset, size);
        }
        Ok(())
    }

    fn feedback_draw(&mut self, context: u32, mode: u32, first: u32, count: u32, instances: u32, discard: bool)
        -> Result<(), i32> {
        // The program and arrays go in first: WebGL 2 refuses a program change
        // while a capture is active.
        self.draw_with(context, None, |held| {
            // WebGL 2 refuses a capture into a buffer bound at any other point;
            // these are scratch bindings of earlier calls, which each call makes
            // again as it needs them.
            held.unbind_buffers();
            if discard {
                gl::enable(RASTERIZER_DISCARD);
            }
            gl::beginTransformFeedback(mode);
            gl::drawArraysInstanced(mode, first, count, instances);
            gl::endTransformFeedback();
            if discard {
                gl::disable(RASTERIZER_DISCARD);
            }
        })
    }

    fn query_begin(&mut self, context: u32, segment: u32, target: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.queries.contains(segment) {
            gl::broken(&alloc::format!("kgpu query segment {segment} exists"));
        }
        if lost {
            return Err(EIO);
        }
        let query = gl::createQuery();
        if query == 0 {
            return Err(ENOMEM);
        }
        // A refusal (a target WebGL 2 lacks) surfaces at the run's check.
        gl::beginQuery(target, query);
        state.queries.insert(segment, query);
        Ok(())
    }

    fn query_end(&mut self, _context: u32, target: u32) {
        if !self.is_lost() {
            gl::endQuery(target);
        }
    }

    fn query_result(&mut self, context: u32, segment: u32) -> i32 {
        let Some(&query) = self.contexts.get(context).and_then(|state| state.queries.get(segment)) else {
            gl::broken(&alloc::format!("unknown kgpu query segment {segment}"));
        };
        if self.is_lost() {
            return EIO;
        }
        if gl::getQueryParameter(query, QUERY_RESULT_AVAILABLE) == 0 {
            return if self.is_lost() { EIO } else { QUERY_PENDING };
        }
        // ANY_SAMPLES_PASSED answers 1 or 0 (ES 3.0.6 §4.1.6).
        if gl::getQueryParameter(query, QUERY_RESULT) != 0 { QUERY_PASSED } else { QUERY_NONE }
    }

    fn query_delete(&mut self, context: u32, segment: u32) {
        let lost = self.is_lost();
        let Ok((state, _)) = self.context(context) else { return };
        if let Some(query) = state.queries.remove(segment) {
            if !lost {
                gl::deleteQuery(query);
            }
        }
    }

    fn post_readback(&mut self, context: u32, dst: ReadTarget, bytes: &[u8]) -> Result<(), i32> {
        match gl::postReadback(context, dst.seqno, dst.buffer, dst.offset, bytes.as_ptr(), bytes.len()) {
            0 => Ok(()),
            error => Err(error),
        }
    }

    fn create_renderbuffer(&mut self, context: u32, name: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.renderbuffers.contains(name) {
            return Err(EEXIST);
        }
        if lost {
            return Err(EIO);
        }
        let object = gl::createRenderbuffer();
        if object == 0 {
            return Err(ENOMEM);
        }
        state.renderbuffers.insert(name, Renderbuffer { object, ..Default::default() });
        Ok(())
    }

    fn destroy_renderbuffer(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        // The executor detached it from every framebuffer object first.
        if let Some(mut renderbuffer) = state.renderbuffers.remove(name) {
            renderbuffer.end_sibling(held);
            renderbuffer.drop_own(held);
        }
    }

    fn renderbuffer_storage(&mut self, context: u32, name: u32, internalformat: u32, width: i32, height: i32)
        -> Result<(), i32> {
        self.store_renderbuffer(context, name, 0, internalformat, width, height)
    }
    fn renderbuffer_storage_multisample(&mut self, context: u32, r: &RenderbufferStorageMultisample)
        -> Result<(), i32> {
        self.store_renderbuffer(context, r.renderbuffer, r.samples, r.internalformat, r.width, r.height)
    }

    fn create_framebuffer(&mut self, context: u32, name: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, _) = self.context(context)?;
        if state.framebuffers.contains(name) {
            return Err(EEXIST);
        }
        if lost {
            return Err(EIO);
        }
        let framebuffer = gl::createFramebuffer();
        if framebuffer == 0 {
            return Err(ENOMEM);
        }
        state.framebuffers.insert(name, framebuffer);
        Ok(())
    }

    fn destroy_framebuffer(&mut self, context: u32, name: u32) {
        let Ok((state, held)) = self.context(context) else { return };
        if let Some(framebuffer) = state.framebuffers.remove(name) {
            if state.bound_framebuffer == name {
                state.bound_framebuffer = 0;
            }
            held.delete_framebuffer(framebuffer);
        }
    }

    fn bind_framebuffer(&mut self, context: u32, name: u32) {
        if let Ok((state, _)) = self.context(context) {
            state.bound_framebuffer = if state.framebuffers.contains(name) { name } else { 0 };
        }
    }

    fn framebuffer_attach(&mut self, context: u32, a: &FramebufferAttach) -> Result<(), i32> {
        let Self { contexts, held, bos, .. } = self;
        let state = contexts.get(context).ok_or(ENOENT)?;
        let framebuffer = *state.framebuffers.get(a.framebuffer).ok_or(ENOENT)?;
        // A refused bind leaves the sentinel bound: attaching then would make it
        // complete. The bind's error faults the run.
        if !held.bind_framebuffer(FRAMEBUFFER, framebuffer) {
            return Ok(());
        }
        let texture = |textarget, texture, level| {
            gl::framebufferTexture2D(FRAMEBUFFER, a.attachment, textarget, texture, level)
        };
        let renderbuffer = |name| gl::framebufferRenderbuffer(FRAMEBUFFER, a.attachment, RENDERBUFFER, name);
        match a.kind {
            RENDERBUFFER => {
                let own = state.renderbuffers.get(a.name).ok_or(ENOENT)?;
                match &own.sibling {
                    // A sibling attaches its image's storage: a texture's level
                    // or cube face, or a renderbuffer; or the BO's texture.
                    Some(Sibling::Image(image)) => match image.shared.kind {
                        ShareKind::Texture => texture(image.face, image.shared.object, image.level),
                        ShareKind::Renderbuffer => renderbuffer(image.shared.object),
                    },
                    Some(Sibling::Bo(bo)) => texture(TEXTURE_2D, *bos.get(*bo).ok_or(ENOENT)?, 0),
                    None => renderbuffer(own.object),
                }
            }
            TEXTURE => texture(a.target, state.textures.get(a.name).ok_or(ENOENT)?.object, a.level),
            // Detaching with a null renderbuffer detaches whatever is attached.
            _ => renderbuffer(0),
        }
        Ok(())
    }

    fn framebuffer_attach_layer(&mut self, context: u32, a: &FramebufferAttachLayer) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let framebuffer = *state.framebuffers.get(a.framebuffer).ok_or(ENOENT)?;
        // As `framebuffer_attach`: a refused bind faults the run.
        if !held.bind_framebuffer(FRAMEBUFFER, framebuffer) {
            return Ok(());
        }
        // A null texture detaches whatever is attached.
        let object = if a.texture == 0 { 0 } else { state.textures.get(a.texture).ok_or(ENOENT)?.object };
        gl::framebufferTextureLayer(FRAMEBUFFER, a.attachment, object, a.level, a.layer);
        Ok(())
    }

    fn framebuffer_buffers(&mut self, context: u32, name: u32, draw: u32, read: u32) -> Result<(), i32> {
        let (state, held) = self.context(context)?;
        let framebuffer = *state.framebuffers.get(name).ok_or(ENOENT)?;
        if !held.bind_framebuffer(FRAMEBUFFER, framebuffer) {
            return Ok(());
        }
        // Draw buffer i is COLOR_ATTACHMENTi or NONE (ES 3.0.6 §4.2.1); the list
        // ends at the last one drawn, which WebGL takes as the rest NONE.
        let last = (32 - draw.leading_zeros()).max(1);
        let buffer = |i: u32| if draw & (1 << i) != 0 { COLOR_ATTACHMENT0 + i } else { 0 };
        gl::draw_buffers(&(0..last).map(buffer).collect::<Vec<u32>>());
        gl::readBuffer(read);
        Ok(())
    }

    fn is_lost(&self) -> bool {
        self.opened && gl::isContextLost() != 0
    }

    fn parameter(&mut self, pname: u32, index: u32) -> f64 {
        if self.opened { gl::getParameter(pname, index) } else { f64::NAN }
    }

    fn extension(&mut self, name: &str) -> bool {
        self.opened && gl::extension(name)
    }

    /// A fence is its WebGL sync's number. A lost context makes none and
    /// reports none signaled. With no renderer nothing is ever issued, so every
    /// fence has signaled.
    fn fence_insert(&mut self) -> Result<u32, i32> {
        if !self.opened {
            return Ok(1);
        }
        self.alive()?;
        let sync = gl::fenceSync(SYNC_GPU_COMMANDS_COMPLETE, 0);
        if sync == 0 {
            return Err(EIO);
        }
        // ES 3.0.6 §5.2.2: a fence the GL has not flushed need never signal, and
        // nothing else flushes a worker's OffscreenCanvas context (no frame is
        // ever presented from it). Firefox 155 never signals one.
        gl::flush();
        Ok(sync)
    }

    fn fence_status(&mut self, fence: u32) -> i32 {
        if !self.opened {
            return 1;
        }
        let status = gl::getSyncParameter(fence, SYNC_STATUS);
        if self.is_lost() { EIO } else { i32::from(status == SIGNALED) }
    }

    fn fence_delete(&mut self, fence: u32) {
        if self.opened {
            gl::deleteSync(fence);
        }
    }

    fn check(&mut self) -> i32 {
        if !self.opened {
            return 0;
        }
        crate::backend::drain_errors(|| gl::getError(), || self.is_lost())
    }

    fn release_bindings(&mut self) {
        if !self.opened {
            return;
        }
        self.held.unbind_all();
        // A run's orphaned source storage is copied from only within the run.
        if let Some(orphan) = self.orphan.take() {
            unref(&mut self.held, orphan.shared);
        }
    }

    fn run_checked(&mut self, ok: bool) {
        if !ok && self.opened {
            self.held.forget();
        }
        gl::runChecked(u32::from(ok));
    }

    fn diag(&mut self, line: &str) {
        gl::say(line);
    }

    fn bo_create(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool) -> Result<(), i32> {
        // A display machine has BOs without a renderer; there is no storage to
        // keep, and nothing ever draws into it.
        if !self.opened {
            return Ok(());
        }
        // The kernel never reuses a BO id and the executor refuses a second
        // create.
        if self.bos.contains(bo) {
            gl::broken(&alloc::format!("kgpu BO {bo} already has storage"));
        }
        self.alive()?;
        let texture = gl::createTexture();
        if texture == 0 {
            return Err(ENOMEM);
        }
        self.held.bind_texture(TEXTURE_2D, texture);
        // No source gives zeroed storage (WebGL 2.0 §5.14.8). An OUT_OF_MEMORY
        // refusal surfaces at the device run's check.
        let (internalformat, format) = if rgb_only { (RGB8, RGB) } else { (RGBA8, RGBA) };
        let (width, height) = (width as i32, height as i32);
        gl::tex_image_2d(TEXTURE_2D, 0, internalformat, width, height, format, UNSIGNED_BYTE, Source::None)?;
        gl::texParameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR as i32);
        // Device storage is never left bound for a context run to reach.
        self.held.bind_texture(TEXTURE_2D, 0);
        self.bos.insert(bo, texture);
        Ok(())
    }

    fn bo_destroy(&mut self, bo: u32) {
        let Some(texture) = self.bos.remove(bo) else { return };
        let lost = self.is_lost();
        let Self { windows, held, .. } = self;
        windows.retain(|(key, buffers)| {
            if key.0 == bo && !lost {
                [buffers.color, buffers.depth_stencil].into_iter().filter(|&b| b != 0)
                    .for_each(|b| held.delete_renderbuffer(b));
            }
            key.0 != bo
        });
        if !lost {
            held.delete_texture(texture);
        }
    }

    fn surface_bo(&mut self, context: u32, name: u32, anchor: u32, width: u32, height: u32, rgb_only: bool,
        depth_bits: u8, stencil_bits: u8, samples: u8) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, windows, .. } = self;
        let state = contexts.get_mut(context).ok_or(ENOENT)?;
        if state.surfaces.contains(name) {
            return Err(EEXIST);
        }
        let depth = depth_stencil_format(depth_bits, stencil_bits)?;
        if lost {
            return Err(EIO);
        }
        let (width, height) = (width as i32, height as i32);
        let mut image = |format: u32| {
            let renderbuffer = gl::createRenderbuffer();
            if renderbuffer == 0 {
                return Err(ENOMEM);
            }
            held.bind_renderbuffer(renderbuffer);
            renderbuffer_storage(i32::from(samples), format, width, height);
            Ok(renderbuffer)
        };
        let key = (anchor, depth_bits, stencil_bits, samples);
        let color_format = if rgb_only { RGB8 } else { RGBA8 };
        let buffers = match windows.iter().find(|w| w.0 == key) {
            Some(&(_, buffers)) => buffers,
            None => {
                // The samples' color format is the frame BO's, which WebGL 2
                // resolves into only from the same format.
                let color = if samples > 0 { image(color_format)? } else { 0 };
                let depth_stencil = match depth.map_or(Ok(0), |(format, _)| image(format)) {
                    Ok(renderbuffer) => renderbuffer,
                    Err(error) => {
                        if color != 0 {
                            held.delete_renderbuffer(color);
                        }
                        return Err(error);
                    }
                };
                let buffers = WindowBuffers { color, depth_stencil };
                if color != 0 || depth_stencil != 0 {
                    windows.push((key, buffers));
                }
                buffers
            }
        };
        let framebuffer = gl::createFramebuffer();
        if framebuffer == 0 {
            return Err(ENOMEM);
        }
        let resolved = if samples > 0 { gl::createFramebuffer() } else { 0 };
        if samples > 0 && resolved == 0 {
            held.delete_framebuffer(framebuffer);
            return Err(ENOMEM);
        }
        let any = buffers.color != 0 || buffers.depth_stencil != 0;
        if any && held.bind_framebuffer(FRAMEBUFFER, framebuffer) {
            if buffers.color != 0 {
                gl::framebufferRenderbuffer(FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, buffers.color);
            }
            if let Some((_, attachment)) = depth {
                gl::framebufferRenderbuffer(FRAMEBUFFER, attachment, RENDERBUFFER, buffers.depth_stencil);
            }
        }
        state.surfaces.insert(name, Surface {
            framebuffer,
            renderbuffer: 0,
            depth_stencil: buffers.depth_stencil,
            window: Some(Window { color: None, width, height, resolved, samples: (buffers.color, color_format) }),
        });
        Ok(())
    }

    fn surface_color(&mut self, context: u32, name: u32, bo: Option<u32>) -> Result<(), i32> {
        let Self { contexts, held, bos, .. } = self;
        let surface = contexts.get_mut(context).and_then(|s| s.surfaces.get_mut(name)).ok_or(ENOENT)?;
        let window = surface.window.as_mut().ok_or(ENOENT)?;
        // None detaches the frame a swap handed over, so the window's
        // framebuffer holds no BO the display shows.
        let texture = match bo {
            Some(bo) => *bos.get(bo).ok_or(ENOENT)?,
            None => 0,
        };
        // Never attach to the sentinel after a refused bind. Rendering goes
        // straight into the frame's BO, with no copy, unless the window is
        // multisampled: then it is what the samples resolve into.
        let framebuffer = if window.resolved != 0 { window.resolved } else { surface.framebuffer };
        if held.bind_framebuffer(FRAMEBUFFER, framebuffer) {
            gl::framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0);
            window.color = bo;
        }
        Ok(())
    }

    fn surface_resolve(&mut self, context: u32, name: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let (state, held) = self.context(context)?;
        let surface = state.surfaces.get(name).ok_or(ENOENT)?;
        // The executor refuses a resolve but of a multisampled window with a
        // frame.
        let Some(w) = surface.window.as_ref().filter(|w| w.resolved != 0 && w.color.is_some()) else {
            return Err(ENOENT);
        };
        if lost {
            return Err(EIO);
        }
        // A refused bind leaves the sentinel, so the blit fails with
        // INVALID_FRAMEBUFFER_OPERATION, which the run's check reports.
        held.bind_framebuffer(READ_FRAMEBUFFER, surface.framebuffer);
        held.bind_framebuffer(DRAW_FRAMEBUFFER, w.resolved);
        // A blit obeys only the scissor of the fragment operations (ES 3.0.6
        // §4.3.3), and the resolve is of the whole window; the context's draws
        // and clears apply its own scissor again.
        held.fixed = None;
        gl::disable(SCISSOR_TEST);
        gl::blitFramebuffer(0, 0, w.width, w.height, 0, 0, w.width, w.height, COLOR_BUFFER_BIT, NEAREST);
        held.bind_sentinel();
        Ok(())
    }

    fn zero_bo(&mut self, bo: u32) -> Result<(), i32> {
        if !self.opened {
            return Ok(());
        }
        let texture = *self.bos.get(bo).ok_or(ENOENT)?;
        self.alive()?;
        let framebuffer = scratch_framebuffer(&mut self.zero_target)?;
        if !self.held.bind_framebuffer(DRAW_FRAMEBUFFER, framebuffer) {
            return Ok(());
        }
        gl::framebufferTexture2D(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0);
        // Every channel, whatever any context's masks and scissor are; each
        // context's draws and clears apply their own again.
        self.held.fixed = None;
        gl::disable(SCISSOR_TEST);
        gl::colorMask(1, 1, 1, 1);
        gl::clearColor(0.0, 0.0, 0.0, 0.0);
        gl::clear(COLOR_BUFFER_BIT);
        gl::framebufferTexture2D(DRAW_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        self.held.bind_sentinel();
        Ok(())
    }

    fn bo_read(&mut self, bo: u32, width: u32, height: u32) -> Result<Option<u32>, i32> {
        if !self.opened {
            return Ok(None);
        }
        let texture = *self.bos.get(bo).ok_or(ENOENT)?;
        self.alive()?;
        let framebuffer = scratch_framebuffer(&mut self.zero_target)?;
        if !self.held.bind_framebuffer(READ_FRAMEBUFFER, framebuffer) {
            return Err(EIO);
        }
        gl::framebufferTexture2D(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, texture, 0);
        gl::readBuffer(COLOR_ATTACHMENT0);
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        let at = gl::readPixelsToSnapshot(0, 0, width as i32, height as i32);
        gl::framebufferTexture2D(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        self.held.bind_sentinel();
        u32::try_from(at).map(Some).map_err(|_| at)
    }

    fn bo_fill(&mut self, bo: u32, width: u32, height: u32, rgb_only: bool, at: u32) -> Result<(), i32> {
        if !self.opened {
            return Ok(());
        }
        let texture = *self.bos.get(bo).ok_or(ENOENT)?;
        self.alive()?;
        let (width, height) = (width as i32, height as i32);
        gl::pixelStorei(UNPACK_ALIGNMENT, 4);
        if !rgb_only {
            self.held.bind_texture(TEXTURE_2D, texture);
            let filled =
                gl::tex_sub_image_2d(TEXTURE_2D, 0, 0, 0, width, height, RGBA, UNSIGNED_BYTE, Source::Snapshot(at));
            self.held.bind_texture(TEXTURE_2D, 0);
            return filled;
        }
        // WebGL takes no RGBA bytes for RGB8 storage, so they go through an
        // RGBA8 texture and a blit, which drops the alpha.
        let scratch = gl::createTexture();
        if scratch == 0 {
            return Err(ENOMEM);
        }
        self.held.bind_texture(TEXTURE_2D, scratch);
        let made = gl::tex_image_2d(TEXTURE_2D, 0, RGBA8, width, height, RGBA, UNSIGNED_BYTE, Source::Snapshot(at));
        self.held.bind_texture(TEXTURE_2D, 0);
        let named = |object| ImageRef { object, kind: ShareKind::Texture, face: TEXTURE_2D, level: 0 };
        let Self { copies, held, .. } = self;
        let filled = made.and_then(|()| copies.blit_image(held, named(scratch), named(texture), width, height));
        held.delete_texture(scratch);
        filled
    }

    fn snapshot_release(&mut self) {
        gl::snapshotRelease();
    }

    fn surface_read(&mut self, context: u32, name: u32, width: u32, height: u32) -> Result<u32, i32> {
        let surface = self.contexts.get(context).and_then(|c| c.surfaces.get(name)).ok_or(ENOENT)?;
        let framebuffer = surface.framebuffer;
        self.alive()?;
        if !self.held.bind_framebuffer(READ_FRAMEBUFFER, framebuffer) {
            return Err(EIO);
        }
        gl::readBuffer(COLOR_ATTACHMENT0);
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        let at = gl::readPixelsToSnapshot(0, 0, width as i32, height as i32);
        self.held.bind_sentinel();
        u32::try_from(at).map_err(|_| at)
    }

    fn store_read(&mut self, context: u32, buffer: u32, twin: Twin, size: u32) -> Result<u32, i32> {
        self.alive()?;
        let (state, held) = self.context(context)?;
        held.bind_buffer(COPY_READ_BUFFER, state.twin(buffer, twin)?);
        let at = gl::getBufferSubDataToSnapshot(COPY_READ_BUFFER, size);
        u32::try_from(at).map_err(|_| at)
    }

    fn texture_read(&mut self, context: u32, name: u32, face: u32, level: i32, layer: i32, size: [u32; 2],
        texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size.map(|side| side as i32);
        let (format, type_) = texels;
        let texel = kgpu_stream::tex::bytes_per_pixel(format, type_)
            .or_else(|| kgpu_stream::tex::es3_pair_bytes(format, type_))
            .ok_or(EINVAL)? as usize;
        self.alive()?;
        // WebGL 2 reads every image of unsigned normalized values as RGBA
        // bytes, and every image of floats as RGBA floats
        // (`EXT_color_buffer_float`), from which each texel of the image is
        // exact.
        let packed = || {
            gl::pixelStorei(PACK_ALIGNMENT, 4);
            if matches!(type_, kgpu_stream::tex::HALF_FLOAT_OES | FLOAT) {
                let mut read = alloc::vec![0.0; (width * height * 4) as usize];
                gl::read_floats_here(0, 0, width, height, &mut read);
                let mut rows = alloc::vec![0; read.len() / 4 * texel];
                for (rgba, out) in read.as_chunks::<4>().0.iter().zip(rows.chunks_exact_mut(texel)) {
                    if type_ == FLOAT {
                        rgba.iter().zip(out.as_chunks_mut().0).for_each(|(float, out)| *out = float.to_le_bytes());
                        continue;
                    }
                    for (&float, half) in rgba.iter().zip(out.as_chunks_mut::<2>().0) {
                        *half = kgpu_stream::tex::f32_to_half(float).to_le_bytes();
                    }
                }
                return gl::snapshot_keep(&rows);
            }
            let mut read = alloc::vec![0; (width * height * 4) as usize];
            gl::read_pixels_here(0, 0, width, height, RGBA, UNSIGNED_BYTE, &mut read);
            let mut rows = alloc::vec![0; read.len() / 4 * texel];
            for (rgba, out) in read.as_chunks().0.iter().zip(rows.chunks_exact_mut(texel)) {
                kgpu_stream::tex::pack_rgba8(rgba, format, type_, out);
            }
            gl::snapshot_keep(&rows)
        };
        if matches!(format, LUMINANCE | ALPHA | LUMINANCE_ALPHA) {
            let Self { contexts, held, copies, .. } = self;
            let texture = contexts.get(context).and_then(|c| c.textures.get(name)).ok_or(ENOENT)?;
            let (object, target) = (texture.object, texture.target);
            return copies.level_by_draw(held, object, target, &texture.params, face, level, width, height, packed)?;
        }
        let framebuffer = scratch_framebuffer(&mut self.zero_target)?;
        let texture = self.bound_texture(context, name)?;
        let (object, target) = (texture.object, texture.target);
        let base = param_of(&texture.params, TEXTURE_BASE_LEVEL, 0);
        let max = param_of(&texture.params, TEXTURE_MAX_LEVEL, 1000);
        if !self.held.bind_framebuffer(READ_FRAMEBUFFER, framebuffer) {
            return Err(EIO);
        }
        // A framebuffer is complete with the base level of a texture, and
        // with another level only when the texture has every mipmap.
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, level);
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, level);
        if matches!(target, TEXTURE_3D | TEXTURE_2D_ARRAY) {
            gl::framebufferTextureLayer(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, object, level, layer);
        } else {
            gl::framebufferTexture2D(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, face, object, level);
        }
        gl::readBuffer(COLOR_ATTACHMENT0);
        let at = if texels == (RGBA, UNSIGNED_BYTE) {
            gl::pixelStorei(PACK_ALIGNMENT, 4);
            let at = gl::readPixelsToSnapshot(0, 0, width, height);
            u32::try_from(at).map_err(|_| at)
        } else {
            packed()
        };
        gl::framebufferTexture2D(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, 0, 0);
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, base);
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, max);
        self.held.bind_sentinel();
        at
    }

    fn texture_depth_read(&mut self, context: u32, name: u32, face: u32, level: i32, size: [u32; 2], internalformat: u32,
        texels: (u32, u32)) -> Result<u32, i32> {
        let [width, height] = size.map(|side| side as i32);
        let texel = kgpu_stream::tex::es3_pixel_bytes(internalformat, texels.0, texels.1).ok_or(EINVAL)? as usize;
        self.alive()?;
        let texture = self.bound_texture(context, name)?;
        let (object, target) = (texture.object, texture.target);
        let base = param_of(&texture.params, TEXTURE_BASE_LEVEL, 0);
        let max = param_of(&texture.params, TEXTURE_MAX_LEVEL, 1000);
        // A framebuffer is complete with the base level of a texture, and
        // with another level only when the texture has every mipmap.
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, level);
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, level);
        let Self { held, copies, .. } = self;
        let from = DepthSource::Image { texture: object, face, level };
        let read = copies.depth_stencil_read(held, from, internalformat, texels, width, height);
        held.bind_texture(target, object);
        gl::texParameteri(target, TEXTURE_BASE_LEVEL, base);
        gl::texParameteri(target, TEXTURE_MAX_LEVEL, max);
        depth_rows(read?, texel, texels.1)
    }

    fn renderbuffer_read(&mut self, context: u32, name: u32, size: [u32; 2], internalformat: u32, samples: i32)
        -> Result<u32, i32> {
        let renderbuffer = self.contexts.get(context).and_then(|c| c.renderbuffers.get(name)).ok_or(ENOENT)?;
        self.color_read(renderbuffer.object, size, internalformat, samples)
    }

    fn renderbuffer_depth_read(&mut self, context: u32, name: u32, size: [u32; 2], internalformat: u32, samples: i32,
        texels: (u32, u32)) -> Result<u32, i32> {
        let renderbuffer = self.contexts.get(context).and_then(|c| c.renderbuffers.get(name)).ok_or(ENOENT)?;
        self.depth_read(renderbuffer.object, size, internalformat, samples, texels)
    }

    fn renderbuffer_texel_read(&mut self, context: u32, name: u32, size: [u32; 2], texels: (u32, u32))
        -> Result<u32, i32> {
        let [width, height] = size.map(|side| side as i32);
        let (format, type_) = texels;
        let texel = kgpu_stream::tex::es3_pair_bytes(format, type_).ok_or(EINVAL)? as usize;
        let unit = kgpu_stream::tex::type_unit(type_).ok_or(EINVAL)? as usize;
        let object = self.contexts.get(context).and_then(|c| c.renderbuffers.get(name)).ok_or(ENOENT)?.object;
        self.alive()?;
        let framebuffer = scratch_framebuffer(&mut self.zero_target)?;
        if !self.held.bind_framebuffer(READ_FRAMEBUFFER, framebuffer) {
            return Err(EIO);
        }
        gl::framebufferRenderbuffer(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, object);
        gl::readBuffer(COLOR_ATTACHMENT0);
        gl::pixelStorei(PACK_ALIGNMENT, 4);
        let pixels = (width * height) as usize;
        let mut rows = alloc::vec![0; pixels * texel];
        match (format, type_) {
            (_, HALF_FLOAT | FLOAT) => {
                let mut read = alloc::vec![0.0; pixels * 4];
                gl::read_floats_here(0, 0, width, height, &mut read);
                for (rgba, out) in read.as_chunks::<4>().0.iter().zip(rows.chunks_exact_mut(texel)) {
                    if type_ == FLOAT {
                        rgba.iter().zip(out.as_chunks_mut().0).for_each(|(float, out)| *out = float.to_le_bytes());
                        continue;
                    }
                    for (&float, half) in rgba.iter().zip(out.as_chunks_mut().0) {
                        *half = kgpu_stream::tex::f32_to_half(float).to_le_bytes();
                    }
                }
            }
            // WebGL 2 reads these texels as the storage holds them.
            (RGBA, _) => {
                let mut read = alloc::vec![0; pixels];
                gl::read_words_here(0, 0, width, height, format, type_, &mut read);
                read.iter().zip(rows.as_chunks_mut().0).for_each(|(word, out)| *out = word.to_ne_bytes());
            }
            // WebGL 2 reads integers only as four words of the sign of the
            // storage.
            _ => {
                let words = if matches!(type_, BYTE | SHORT | INT) { INT } else { UNSIGNED_INT };
                let mut read = alloc::vec![0; pixels * 4];
                gl::read_words_here(0, 0, width, height, RGBA_INTEGER, words, &mut read);
                for (rgba, out) in read.as_chunks::<4>().0.iter().zip(rows.chunks_exact_mut(texel)) {
                    if type_ == UNSIGNED_INT_2_10_10_10_REV {
                        let [r, g, b, a] = *rgba;
                        out.copy_from_slice(&(r | g << 10 | b << 20 | a << 30).to_le_bytes());
                        continue;
                    }
                    for (word, out) in rgba.iter().zip(out.chunks_exact_mut(unit)) {
                        out.copy_from_slice(&word.to_le_bytes()[..unit]);
                    }
                }
            }
        }
        gl::framebufferRenderbuffer(READ_FRAMEBUFFER, COLOR_ATTACHMENT0, RENDERBUFFER, 0);
        self.held.bind_sentinel();
        gl::snapshot_keep(&rows)
    }

    fn surface_depth_read(&mut self, context: u32, name: u32, size: [u32; 2], internalformat: u32, samples: i32,
        texels: (u32, u32)) -> Result<u32, i32> {
        let surface = self.contexts.get(context).and_then(|c| c.surfaces.get(name)).ok_or(ENOENT)?;
        self.depth_read(surface.depth_stencil, size, internalformat, samples, texels)
    }

    fn surface_samples_read(&mut self, context: u32, name: u32, size: [u32; 2]) -> Result<u32, i32> {
        let surface = self.contexts.get(context).and_then(|c| c.surfaces.get(name)).ok_or(ENOENT)?;
        let (object, format) = surface.window.as_ref().map(|window| window.samples).filter(|s| s.0 != 0).ok_or(ENOENT)?;
        self.color_read(object, size, format, 1)
    }

    fn source_read(&mut self, context: u32, program: u32, fragment: bool) -> Result<(u32, u32), i32> {
        self.alive()?;
        let (state, _) = self.context(context)?;
        let object = state.programs.get(program).ok_or(ENOENT)?.object;
        gl::source_to_snapshot(object, if fragment { FRAGMENT_SHADER } else { VERTEX_SHADER })
    }

    fn uniform_read(&mut self, context: u32, program: u32, location: u32, type_: u32, out: &mut [u32]) -> Result<bool, i32> {
        self.alive()?;
        let (state, _) = self.context(context)?;
        let program = state.programs.get(program).ok_or(ENOENT)?;
        let at = program.uniforms.get(location).copied().unwrap_or(0);
        if at == 0 {
            return Ok(false);
        }
        if gl::uniform_words(program.object, at, type_, out) { Ok(true) } else { Err(ENOENT) }
    }

    fn snapshot_keep(&mut self, bytes: &[u8]) -> Result<u32, i32> {
        gl::snapshot_keep(bytes)
    }

    fn snapshot_source(&mut self, on: bool) {
        gl::snapshotSource(u32::from(on));
    }

    fn texture_from_bo(&mut self, context: u32, name: u32, bo: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, bos, .. } = self;
        let texture = contexts.get_mut(context).and_then(|s| s.textures.get_mut(name)).ok_or(ENOENT)?;
        let storage = *bos.get(bo).ok_or(ENOENT)?;
        if lost {
            return Err(EIO);
        }
        let sampler = texture.sampler_of_params()?;
        texture.become_sibling(held, storage, sampler, None);
        Ok(())
    }

    fn renderbuffer_from_bo(&mut self, context: u32, name: u32, bo: u32) -> Result<(), i32> {
        if !self.bos.contains(bo) {
            return Err(ENOENT);
        }
        let (state, held) = self.context(context)?;
        state.renderbuffers.get_mut(name).ok_or(ENOENT)?.become_sibling(held, Sibling::Bo(bo));
        Ok(())
    }

    fn image_create(&mut self, context: u32, key: u32, image: &ImageCreate) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, images, copies, .. } = self;
        let state = contexts.get_mut(context).ok_or(ENOENT)?;
        if images.contains(key) {
            return Err(ENOENT);
        }
        if lost {
            return Err(EIO);
        }
        if image.kind == img::TEXTURE {
            let texture = state.textures.get_mut(image.object).ok_or(ENOENT)?;
            let own = Shared { object: texture.object, kind: ShareKind::Texture };
            let shared = texture.shared.get_or_insert_with(|| Rc::new(own)).clone();
            images.insert(key, ImageStorage { shared, face: image.face, level: image.level });
            return Ok(());
        }
        // A sibling (no object of its own) is never a source: the executor
        // refuses it.
        let renderbuffer = state.renderbuffers.get_mut(image.object).filter(|r| r.object != 0).ok_or(ENOENT)?;
        let own = Shared { object: renderbuffer.object, kind: ShareKind::Renderbuffer };
        let Some((internalformat, format, type_)) = renderbuffer_texture(image.desc.format) else {
            // Depth or stencil: the renderbuffer's own object is the storage.
            let shared = renderbuffer.shared.get_or_insert_with(|| Rc::new(own)).clone();
            images.insert(key, ImageStorage { shared, face: 0, level: 0 });
            return Ok(());
        };
        // A color renderbuffer moves into a texture of the same format, so
        // texture siblings can share it (WebGL 2 cannot sample a renderbuffer);
        // its pixels are copied, as EGL_IMAGE_PRESERVED asks, and the
        // renderbuffer becomes the texture's sibling.
        let object = gl::createTexture();
        if object == 0 {
            return Err(ENOMEM);
        }
        let (width, height) = (image.desc.width, image.desc.height);
        held.bind_texture(TEXTURE_2D, object);
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        let made = gl::tex_image_2d(TEXTURE_2D, 0, internalformat, width, height, format, type_, Source::None);
        gl::texParameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as i32);
        let shared = Rc::new(Shared { object, kind: ShareKind::Texture });
        let storage = ImageStorage { shared, face: TEXTURE_2D, level: 0 };
        let source = ImageRef { object: own.object, kind: own.kind, face: 0, level: 0 };
        if let Err(error) = made.and_then(|()| copies.blit_image(held, source, storage.named(), width, height)) {
            held.delete_texture(object);
            return Err(error);
        }
        images.insert(key, storage.clone());
        // The pixels are in the texture now: the original object goes.
        renderbuffer.become_sibling(held, Sibling::Image(storage));
        Ok(())
    }

    fn image_destroy(&mut self, key: u32) {
        if let Some(image) = self.images.remove(key) {
            unref(&mut self.held, image.shared);
        }
    }

    fn texture_from_image(&mut self, context: u32, name: u32, key: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, images, .. } = self;
        let texture = contexts.get_mut(context).and_then(|s| s.textures.get_mut(name)).ok_or(ENOENT)?;
        let image = images.get(key).filter(|i| i.shared.kind == ShareKind::Texture).ok_or(ENOENT)?;
        if lost {
            return Err(EIO);
        }
        let sampler = texture.sampler_of_params()?;
        // The sibling's texture is the image's level 0 alone; the shared texture
        // may have other levels (the source's mipmaps). A level of detail
        // clamped to 0 keeps a mipmapping filter on level 0. ES would find such
        // a sibling mipmap incomplete and sample (0, 0, 0, 1) unless the image
        // is 1x1; WebGL 2 has no per-sampler base or maximum level to make it
        // so, so a sibling of a source with a complete mipmap chain samples
        // level 0 instead (docs/graphics, known gaps). Over a source with level
        // 0 alone, WebGL finds the texture incomplete just as ES does.
        gl::samplerParameterf(sampler, TEXTURE_MAX_LOD, 0.0);
        texture.become_sibling(held, image.shared.object, sampler, Some(image.shared.clone()));
        Ok(())
    }

    fn renderbuffer_from_image(&mut self, context: u32, name: u32, key: u32) -> Result<(), i32> {
        let Self { contexts, held, images, .. } = self;
        let state = contexts.get_mut(context).ok_or(ENOENT)?;
        let renderbuffer = state.renderbuffers.get_mut(name).ok_or(ENOENT)?;
        let image = images.get(key).ok_or(ENOENT)?.clone();
        renderbuffer.become_sibling(held, Sibling::Image(image));
        Ok(())
    }

    fn texture_orphan(&mut self, context: u32, name: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, orphan, .. } = self;
        let texture = contexts.get_mut(context).and_then(|s| s.textures.get_mut(name)).ok_or(ENOENT)?;
        if texture.shared.is_none() || texture.sampler.is_some() {
            return Err(ENOENT);
        }
        if lost {
            return Err(EIO);
        }
        let fresh = gl::createTexture();
        if fresh == 0 {
            return Err(ENOMEM);
        }
        // The texture's reference passes to the pending copy source, whose
        // object keeps the parameters it had.
        let shared = texture.shared.take().ok_or(ENOENT)?;
        let old = orphan.replace(Orphan { shared, target: texture.target, params: texture.params.clone() });
        if let Some(old) = old {
            unref(held, old.shared);
        }
        texture.object = fresh;
        held.bind_texture(texture.target, fresh);
        texture.apply_params();
        Ok(())
    }

    fn texture_keep(&mut self, context: u32, keep: &TextureKeep, internalformat: u32) -> Result<(), i32> {
        let lost = self.is_lost();
        let Self { contexts, held, orphan, copies, .. } = self;
        let texture = contexts.get(context).and_then(|s| s.textures.get(keep.texture)).ok_or(ENOENT)?;
        let from = orphan.as_ref().ok_or(ENOENT)?;
        if lost {
            return Err(EIO);
        }
        let (face, level, d) = (keep.face, keep.level, &keep.desc);
        held.bind_texture(texture.target, texture.object);
        gl::pixelStorei(UNPACK_ALIGNMENT, 1);
        gl::tex_image_2d(face, level, internalformat, d.width, d.height, d.format, d.type_, Source::None)?;
        // Luminance and alpha bytes are not color-renderable, so they go through
        // a draw. Every other image the executor keeps is: RGB and RGBA of every
        // byte or packed type, R8 and RG8, and the half-float RGBA16F, R16F and
        // RG16F (`EXT_color_buffer_float`, which the executor requires). One
        // blit copies each, float to float.
        let object = from.shared.object;
        if matches!(d.format, LUMINANCE | ALPHA | LUMINANCE_ALPHA) {
            return copies.keep_by_draw(held, object, from.target, &from.params, face, level, d.width, d.height, texture);
        }
        let named = |object| ImageRef { object, kind: ShareKind::Texture, face, level };
        copies.blit_image(held, named(object), named(texture.object), d.width, d.height)
    }

    // The presenter runs with no renderer too: it draws nothing, but a present
    // is a frame, with no bitmap.
    fn scanout_upload(&mut self, src: &[Extent], decode: ScanoutDecode, rect: [u32; 4], pitch: u32, offset: u32)
        -> Result<(), i32> {
        if !self.opened {
            return Ok(());
        }
        self.alive()?;
        self.display.scanout_upload(src, decode, rect, pitch, offset)
    }

    fn cursor_upload(&mut self, src: &[Extent], width: u32, height: u32) -> Result<(), i32> {
        if !self.opened {
            return Ok(());
        }
        self.alive()?;
        self.display.cursor_upload(src, width, height)
    }

    fn gamma_upload(&mut self, lut: Option<&[u16]>) -> Result<(), i32> {
        if !self.opened {
            return Ok(());
        }
        self.alive()?;
        self.display.gamma_upload(lut)
    }

    fn present(&mut self, frame: &Present) -> Result<bool, i32> {
        if !self.opened {
            present::hand_over(frame, false);
            return Ok(true);
        }
        self.alive()?;
        self.release_bindings();
        let Self { display, held, bos, .. } = self;
        display.present(held, frame, |bo| bos.get(bo).copied())
    }

    fn capture_write(&mut self, bytes: &[u8]) {
        gl::captureWrite(bytes.as_ptr(), bytes.len());
    }
    fn capture_copy(&mut self, e: &Extent) {
        gl::captureCopy(e.offset, e.len);
    }
    fn replay_backing(&mut self, bytes: u64) -> Result<(), i32> {
        match gl::replayBacking(bytes) {
            0 => Ok(()),
            error => Err(error),
        }
    }
    fn replay_poke(&mut self, at: u64, bytes: &[u8]) -> Result<(), i32> {
        match gl::replayPoke(at, bytes.as_ptr(), bytes.len()) {
            0 => Ok(()),
            error => Err(error),
        }
    }
}

impl WebglBackend {
    fn set_current(&mut self, context: u32, index: u32, kind: ValueKind, value: [u32; 4]) {
        let Ok((state, held)) = self.context(context) else { return };
        let i = index as usize;
        if i < ATTRIBS {
            state.current.values[i] = value;
            state.current.kinds[i] = kind;
            held.vertex_attrib(i, kind, value);
        }
    }
}
