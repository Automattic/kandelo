//! What a machine checkpoint carries of a context.
//!
//! A machine that is restored in a new host (`runtime_core::freeze`) keeps
//! its contexts in the kernel, and the guest driver keeps its model of each
//! in process memory. The executor of the new host has none of them. At a
//! checkpoint the executor writes, for each context, command streams that
//! make the context again: its objects, their contents and its state. The
//! executor of the new host runs them through `Executor::submit`, as it
//! runs a stream of the guest driver, so a checkpoint from another computer
//! passes every check that a guest stream passes.
//!
//! The executor keeps little of a context (module docs of the crate), so
//! the streams come from three places: the tables of `Live`, the contents
//! the renderer reads back at the checkpoint, and `Carried`, which records
//! the state that neither holds. `Carried::note` sees every command that a
//! stream of the context ran.
//!
//! Not everything is carried. A context that holds an object of a kind
//! this module does not write (`Carried::carries`), or state that
//! `Carried` does not record (`unknown`), is not in the checkpoint: the
//! executor of the new host reports it lost, and the guest sees a reset,
//! which is what happened to it.
//!
//! Carried: surfaces with no depth and no stencil (a pbuffer with its
//! color, a window with the BOs it names), buffers with their stores, up
//! to `STORE_BYTES` for one context, programs with the value of each
//! uniform, up to `TABLE_BYTES` for one context, and which program is in
//! use, renderbuffers that are BO siblings or have no storage, framebuffer
//! objects and their attachments, the vertex array state, the viewport,
//! the clear color, the clear-time and draw-time state, and which surface
//! and framebuffer object are bound.
//!
//! A program is made again from three things. The renderer keeps the two
//! sources, on the shaders that stay attached to the program, and the
//! value of each uniform; both are read back at the checkpoint. Its
//! interface table names the locations of the guest driver, which the
//! renderer does not know, so `Carried` keeps a copy of each table.
//!
//! A buffer of the new host has one twin (module docs of the crate): the
//! other-data twin if the buffer had it, else the element twin. Every twin
//! holds the same store, and the executor makes the other twin from this
//! one when a stream needs it.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, BlitResolve, CLEAR_COLOR_BIT, Command, DrawState, FramebufferAttach,
    MAX_PAYLOAD_SIZE, ProgramCreate, RECORD_HEADER_SIZE, STREAM_HEADER_SIZE, StateBlock, TextureImage, UniformData,
    buf, fb, tex, uni, vtx,
};
use wasm_posix_shared::kgpu::{KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU_MAX_BUFFERS};

use super::{Live, MAX_FRAMEBUFFERS_PER_CONTEXT, MAX_SURFACES_PER_CONTEXT, Twin};

/// The most records one stream of a checkpoint holds: far below
/// `kgpu_stream::MAX_RECORDS`, so its bytes stay small.
const STREAM_RECORDS: usize = 1024;

/// The bytes that hold the most records one stream of a checkpoint has.
pub(crate) const STREAM_BYTES: usize =
    STREAM_HEADER_SIZE + STREAM_RECORDS * (RECORD_HEADER_SIZE + MAX_PAYLOAD_SIZE as usize);

/// The most bytes the stores of the buffers of one carried context hold.
/// The shell keeps at most 2 GiB of snapshot bytes for the device, and a
/// context past this budget is not carried.
const STORE_BYTES: u64 = 256 << 20;

/// The most bytes the interface tables of the programs of one carried
/// context hold. `Carried` keeps a copy of each in executor memory, and a
/// context past this budget is not carried. A table names each uniform
/// location in more than one byte, so this also bounds the records that a
/// checkpoint writes for the values.
const TABLE_BYTES: usize = 256 << 10;

/// A program as the renderer read it back at the checkpoint: where each
/// source and the interface table begin in the snapshot bytes, the length
/// of each source, and the words of each uniform the link found active,
/// with its location and type.
#[derive(Debug)]
pub(crate) struct Program {
    pub vertex: (u32, u32),
    pub fragment: (u32, u32),
    pub table: u32,
    pub uniforms: Vec<(u32, u32, [u32; uni::MAX_INLINE as usize])>,
}

/// Where the contents that the renderer read back at the checkpoint begin
/// in the snapshot bytes: the `width * height * 4` RGBA8 bytes of each of
/// `Carried::pbuffers`, in that order, the store of each buffer that has
/// one, by its name, and each program, by its name.
#[derive(Debug, Default)]
pub(crate) struct Contents {
    pub pbuffers: Vec<u32>,
    pub stores: BTreeMap<u32, u32>,
    pub programs: BTreeMap<u32, Program>,
}

/// A surface that `SurfaceCreate` made, as the record gave it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pbuffer {
    pub surface: u32,
    pub width: u32,
    pub height: u32,
    format: u8,
    depth_bits: u8,
    stencil_bits: u8,
}

/// One entry of the buffer table of a stream: a BO with its access, or
/// `len` bytes at `at` of the snapshot bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Bo { bo: u32, access: u32 },
    Data { at: u32, len: u32 },
}

/// One stream of a checkpoint and its buffer table.
#[derive(Debug, Default)]
pub(crate) struct Stream {
    pub commands: Vec<Command>,
    pub entries: Vec<Entry>,
}

/// The streams being written. Commands that name entries of one table, or
/// that need one BO listed, are written after one `room` call.
#[derive(Default)]
struct Streams(Vec<Stream>);

impl Streams {
    fn room(&mut self, records: usize, entries: usize) {
        let fits = self.0.last().is_some_and(|stream| {
            stream.commands.len() + records <= STREAM_RECORDS
                && stream.entries.len() + entries <= KGPU_MAX_BUFFERS as usize
        });
        if !fits {
            self.0.push(Stream::default());
        }
    }

    fn entry(&mut self, entry: Entry) -> u32 {
        let stream = self.0.last_mut().expect("room made a stream");
        stream.entries.push(entry);
        stream.entries.len() as u32 - 1
    }

    fn command(&mut self, command: Command) {
        self.0.last_mut().expect("room made a stream").commands.push(command);
    }
}

/// The array of a generic attribute, as the record that set it gave it.
#[derive(Clone, Copy, Debug)]
enum Array {
    Float(AttribPointer),
    Integer(AttribIPointer),
}

/// The current value of a generic attribute, as the record that set it
/// gave it.
#[derive(Clone, Copy, Debug)]
enum Current {
    Float([f32; 4]),
    Integer { unsigned: bool, value: [u32; 4] },
}

/// One generic attribute of the vertex array state: its array (`None` for
/// an array that reads no buffer), whether the array is enabled, its
/// divisor, and its current value (`None` until a record sets one).
#[derive(Clone, Copy, Debug)]
struct Attrib {
    array: Option<Array>,
    enabled: bool,
    divisor: u32,
    current: Option<Current>,
}

/// The state of a context that no table of `Live` holds.
#[derive(Clone, Debug)]
pub(crate) struct Carried {
    /// The context holds state that this record does not name.
    unknown: bool,
    es3: bool,
    viewport: Option<[i32; 4]>,
    clear_color: Option<[f32; 4]>,
    /// Each field that a `SetState` record of the context has set.
    state: StateBlock,
    draw: Option<DrawState>,
    pbuffers: [Pbuffer; MAX_SURFACES_PER_CONTEXT],
    pbuffer_count: usize,
    /// The record that made each live program, and its interface table.
    tables: BTreeMap<u32, (ProgramCreate, Vec<u8>)>,
    table_bytes: usize,
    attribs: [Attrib; vtx::MAX_ATTRIBS as usize],
}

impl Carried {
    pub const fn new() -> Self {
        Carried {
            unknown: false,
            es3: false,
            viewport: None,
            clear_color: None,
            state: StateBlock {
                scissor_box: None,
                scissor_test: None,
                dither: None,
                color_mask: None,
                depth_mask: None,
                stencil_mask: None,
                clear_depth: None,
                clear_stencil: None,
            },
            draw: None,
            pbuffers: [Pbuffer { surface: 0, width: 0, height: 0, format: 0, depth_bits: 0, stencil_bits: 0 };
                MAX_SURFACES_PER_CONTEXT],
            pbuffer_count: 0,
            tables: BTreeMap::new(),
            table_bytes: 0,
            attribs: [Attrib { array: None, enabled: false, divisor: 0, current: None }; vtx::MAX_ATTRIBS as usize],
        }
    }

    pub fn tables(&self) -> &BTreeMap<u32, (ProgramCreate, Vec<u8>)> {
        &self.tables
    }

    /// A stream of the context made a program from `create` and `table`.
    pub fn program(&mut self, create: ProgramCreate, table: &[u8]) {
        if self.unknown {
            return;
        }
        if self.table_bytes + table.len() > TABLE_BYTES {
            self.unknown = true;
            self.tables.clear();
            return;
        }
        self.table_bytes += table.len();
        self.tables.insert(create.program, (create, table.to_vec()));
    }

    pub fn pbuffers(&self) -> &[Pbuffer] {
        &self.pbuffers[..self.pbuffer_count]
    }

    /// A stream of the context ran `command`.
    ///
    /// Each command is one of four kinds. It sets state that this record
    /// keeps. It makes, changes or deletes an object, or writes contents:
    /// the tables of `Live` and the readback at the checkpoint hold the
    /// result, and `carries` refuses the kinds of object that `streams`
    /// does not write. It leaves nothing behind. Or it sets state that
    /// this record does not keep: the context is then not carried.
    pub fn note(&mut self, command: &Command) {
        match *command {
            Command::RequireEs3Limits => self.es3 = true,
            Command::Viewport { x, y, w, h } => self.viewport = Some([x, y, w, h]),
            Command::ClearColor { r, g, b, a } => self.clear_color = Some([r, g, b, a]),
            Command::SetState(set) => {
                self.state = StateBlock {
                    scissor_box: set.scissor_box.or(self.state.scissor_box),
                    scissor_test: set.scissor_test.or(self.state.scissor_test),
                    dither: set.dither.or(self.state.dither),
                    color_mask: set.color_mask.or(self.state.color_mask),
                    depth_mask: set.depth_mask.or(self.state.depth_mask),
                    stencil_mask: set.stencil_mask.or(self.state.stencil_mask),
                    clear_depth: set.clear_depth.or(self.state.clear_depth),
                    clear_stencil: set.clear_stencil.or(self.state.clear_stencil),
                }
            }
            Command::DrawState(draw) => self.draw = Some(draw),
            Command::SurfaceCreate { surface, width, height, depth_bits, stencil_bits, format } => {
                self.pbuffers[self.pbuffer_count] = Pbuffer { surface, width, height, format, depth_bits, stencil_bits };
                self.pbuffer_count += 1;
            }
            Command::SurfaceDestroy { surface } => {
                if let Some(at) = self.pbuffers().iter().position(|p| p.surface == surface) {
                    self.pbuffer_count -= 1;
                    self.pbuffers[at] = self.pbuffers[self.pbuffer_count];
                }
            }
            Command::SurfaceBo { depth_bits, stencil_bits, .. } => self.unknown |= (depth_bits | stencil_bits) != 0,
            Command::ProgramDestroy { program } => {
                if let Some((_, table)) = self.tables.remove(&program) {
                    self.table_bytes -= table.len();
                }
            }
            Command::AttribPointer(p) => self.attribs[p.index as usize].array = Some(Array::Float(p)),
            Command::AttribIPointer(p) => self.attribs[p.index as usize].array = Some(Array::Integer(p)),
            Command::AttribEnable { index, enabled } => self.attribs[index as usize].enabled = enabled,
            Command::AttribCurrent { index, value } => self.attribs[index as usize].current = Some(Current::Float(value)),
            Command::AttribCurrentI { index, unsigned, value } => {
                self.attribs[index as usize].current = Some(Current::Integer { unsigned, value })
            }
            Command::AttribDivisor { index, divisor } => self.attribs[index as usize].divisor = divisor,
            Command::AttribDetach { index } => {
                let attrib = &mut self.attribs[index as usize];
                (attrib.array, attrib.enabled) = (None, false);
            }
            // The renderer detaches a buffer that is deleted from each array
            // that reads it.
            Command::BufferDestroy { buffer } => {
                for attrib in &mut self.attribs {
                    let read = attrib.array.map(|array| match array {
                        Array::Float(p) => p.buffer,
                        Array::Integer(p) => p.buffer,
                    });
                    if read == Some(buffer) {
                        attrib.array = None;
                    }
                }
            }

            Command::SurfaceColor { .. }
            | Command::SurfaceBind { .. }
            | Command::SurfaceResolve { .. }
            | Command::TextureCreate { .. }
            | Command::TextureDestroy { .. }
            | Command::TextureImage(_)
            | Command::TextureSubImage(_)
            | Command::TextureCopy(_)
            | Command::TextureCopySub(_)
            | Command::TextureParam { .. }
            | Command::GenerateMipmap { .. }
            | Command::TextureFromBo { .. }
            | Command::TextureFromImage { .. }
            | Command::TextureOrphan { .. }
            | Command::TextureKeep(_)
            | Command::TexImage(_)
            | Command::TexSubImage(_)
            | Command::TexCopySub(_)
            | Command::TexSubImageFromBuffer(_)
            | Command::TexStorage(_)
            | Command::BufferCreate { .. }
            | Command::BufferData { .. }
            | Command::BufferSubData { .. }
            | Command::BufferCopy { .. }
            | Command::ReadPixelsToBuffer(_)
            | Command::ProgramCreate(_)
            | Command::ProgramUse { .. }
            | Command::UniformData(_)
            | Command::SamplerCreate { .. }
            | Command::SamplerDestroy { .. }
            | Command::SamplerParam { .. }
            | Command::RenderbufferCreate { .. }
            | Command::RenderbufferDestroy { .. }
            | Command::RenderbufferFromBo { .. }
            | Command::FramebufferCreate { .. }
            | Command::FramebufferDestroy { .. }
            | Command::FramebufferAttach(_)
            | Command::FramebufferAttachLayer(_)
            | Command::FramebufferBind { .. }
            | Command::ImageCreate(_)
            | Command::ImageRelease { .. }
            | Command::ImageExport { .. }
            | Command::ImageImport { .. } => {}

            Command::Clear { .. }
            | Command::ClearBuffer(_)
            | Command::ReadPixels { .. }
            | Command::BufferRead { .. }
            | Command::BlitFramebuffer(_)
            | Command::InvalidateFramebuffer(_)
            | Command::Draw { .. }
            | Command::DrawIndexed { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
            | Command::FeedbackDraw(_)
            | Command::UniformBufferBind { .. }
            | Command::QueryBegin { .. }
            | Command::QueryEnd { .. } => {}

            Command::RenderbufferStorage { .. }
            | Command::RenderbufferStorageMultisample(_)
            | Command::RenderbufferFromImage { .. }
            | Command::FramebufferBuffers { .. }
            | Command::TextureBind { .. }
            | Command::TextureBindBlack { .. }
            | Command::SamplerBind { .. } => self.unknown = true,
        }
    }

    /// Whether `streams` writes everything the context holds.
    pub fn carries(&self, live: &Live) -> bool {
        !self.unknown
            && live.textures.is_empty()
            && live.stores.values().map(|store| u64::from(store.size)).sum::<u64>() <= STORE_BYTES
            && live.samplers.is_empty()
            && live.images.len() == 0
            && live.queries.iter().all(Option::is_none)
            && live.bo_surfaces.values().all(|window| window.samples == 0)
            && self.pbuffers().iter().all(|p| (p.depth_bits | p.stencil_bits) == 0)
            && (self.pbuffer_count == 0 || live.framebuffers.objects.len() < MAX_FRAMEBUFFERS_PER_CONTEXT)
    }

    /// The streams that make the context again, with `contents` read back
    /// from it. The caller found that `carries` holds.
    pub fn streams(&self, live: &Live, contents: &Contents) -> Vec<Stream> {
        let mut out = Streams::default();
        out.room(1, 0);
        if self.es3 {
            out.command(Command::RequireEs3Limits);
        }
        // No object of the context has these names, so the texture and the
        // framebuffer object that carry the color of a pbuffer take them.
        let texture = (1..).find(|name| !live.textures.contains_key(name)).unwrap_or(0);
        let framebuffer = (1..).find(|name| !live.framebuffers.objects.contains_key(name)).unwrap_or(0);
        for (p, &at) in self.pbuffers().iter().zip(&contents.pbuffers) {
            let (width, height) = (p.width as i32, p.height as i32);
            out.room(9, 1);
            let buffer = out.entry(Entry::Data { at, len: p.width * p.height * 4 });
            for command in [
                Command::SurfaceCreate {
                    surface: p.surface,
                    width: p.width,
                    height: p.height,
                    depth_bits: 0,
                    stencil_bits: 0,
                    format: p.format,
                },
                Command::TextureCreate { texture, target: tex::TEXTURE_2D },
                Command::TextureImage(TextureImage {
                    texture,
                    face: tex::TEXTURE_2D,
                    level: 0,
                    internalformat: tex::RGBA,
                    width,
                    height,
                    format: tex::RGBA,
                    type_: tex::UNSIGNED_BYTE,
                    buffer,
                    buffer_offset: 0,
                }),
                Command::FramebufferCreate { framebuffer },
                Command::FramebufferAttach(FramebufferAttach {
                    framebuffer,
                    attachment: fb::COLOR_ATTACHMENT0,
                    kind: fb::TEXTURE,
                    name: texture,
                    target: tex::TEXTURE_2D,
                    level: 0,
                }),
                Command::SurfaceBind { surface: p.surface },
                Command::BlitFramebuffer(BlitFramebuffer {
                    read: framebuffer,
                    draw: 0,
                    src: [0, 0, width, height],
                    dst: [0, 0, width, height],
                    mask: CLEAR_COLOR_BIT,
                    filter: tex::NEAREST,
                    resolve: BlitResolve::default(),
                }),
                Command::FramebufferDestroy { framebuffer },
                Command::TextureDestroy { texture },
            ] {
                out.command(command);
            }
        }
        for (&surface, window) in &live.bo_surfaces {
            out.room(2, 2);
            let anchor = out.entry(Entry::Bo { bo: window.anchor, access: KGPU_ACCESS_READ });
            out.command(Command::SurfaceBo { surface, anchor, depth_bits: 0, stencil_bits: 0, samples: 0 });
            if let Some(color) = window.color {
                let buffer = out.entry(Entry::Bo { bo: color, access: KGPU_ACCESS_WRITE });
                out.command(Command::SurfaceColor { surface, buffer });
            }
        }
        for (&buffer, store) in &live.stores {
            out.room(2, 1);
            out.command(Command::BufferCreate { buffer });
            if store.twins == [false; 2] {
                continue;
            }
            let src = match contents.stores.get(&buffer) {
                Some(&at) => out.entry(Entry::Data { at, len: store.size }),
                None => buf::NO_SOURCE,
            };
            let target = if store.twins[Twin::Other as usize] { buf::ARRAY_BUFFER } else { buf::ELEMENT_ARRAY_BUFFER };
            out.command(Command::BufferData { buffer, size: store.size, usage: store.usage, src, target, src_offset: 0 });
        }
        for (&program, (create, table)) in &self.tables {
            let Some(read) = contents.programs.get(&program) else { continue };
            out.room(1, 3);
            let [vertex, fragment] = [read.vertex, read.fragment].map(|(at, len)| out.entry(Entry::Data { at, len }));
            let interface = out.entry(Entry::Data { at: read.table, len: table.len() as u32 });
            out.command(Command::ProgramCreate(ProgramCreate { vertex, fragment, interface, ..*create }));
            for &(location, type_, data) in &read.uniforms {
                out.room(1, 0);
                out.command(Command::UniformData(UniformData {
                    program,
                    location,
                    count: 1,
                    type_,
                    src: uni::INLINE,
                    data,
                    src_offset: 0,
                }));
            }
        }
        for &renderbuffer in &live.renderbuffers {
            out.room(2, 1);
            out.command(Command::RenderbufferCreate { renderbuffer });
            if let Some(&bo) = live.siblings.renderbuffers.get(&renderbuffer) {
                let buffer = out.entry(Entry::Bo { bo, access: KGPU_ACCESS_READ });
                out.command(Command::RenderbufferFromBo { renderbuffer, buffer });
            }
        }
        for (&framebuffer, points) in &live.framebuffers.objects {
            out.room(1 + points.len(), 0);
            out.command(Command::FramebufferCreate { framebuffer });
            for (point, &attachment) in points.iter().zip(&fb::ATTACHMENTS) {
                if let Some(point) = point {
                    out.command(point.attach(framebuffer, attachment));
                }
            }
        }
        for (index, attrib) in (0..).zip(&self.attribs) {
            out.room(4, 0);
            let array = attrib.array.map(|array| match array {
                Array::Float(p) => Command::AttribPointer(p),
                Array::Integer(p) => Command::AttribIPointer(p),
            });
            let enable = attrib.enabled.then_some(Command::AttribEnable { index, enabled: true });
            let divisor = (attrib.divisor != 0).then_some(Command::AttribDivisor { index, divisor: attrib.divisor });
            let current = attrib.current.map(|current| match current {
                Current::Float(value) => Command::AttribCurrent { index, value },
                Current::Integer { unsigned, value } => Command::AttribCurrentI { index, unsigned, value },
            });
            for command in [array, enable, divisor, current].into_iter().flatten() {
                out.command(command);
            }
        }
        // The binds make GL render into the BOs of the bound target, so
        // their stream lists them, with write access for a color.
        let window = live.bo_surfaces.get(&live.surfaces.bound);
        let attached = live.framebuffers.objects.get(&live.framebuffers.bound);
        let siblings = attached.into_iter().flatten().flatten().filter_map(|point| match point.kind {
            fb::RENDERBUFFER => live.siblings.renderbuffers.get(&point.name),
            _ => live.siblings.textures.get(&point.name),
        });
        let colors: Vec<u32> = window.and_then(|w| w.color).into_iter().chain(siblings.copied()).collect();
        out.room(7, 1 + colors.len());
        if let Some(window) = window {
            out.entry(Entry::Bo { bo: window.anchor, access: KGPU_ACCESS_READ });
        }
        for bo in colors {
            out.entry(Entry::Bo { bo, access: KGPU_ACCESS_WRITE });
        }
        if !self.state.is_empty() {
            out.command(Command::SetState(self.state));
        }
        if let Some(draw) = self.draw {
            out.command(Command::DrawState(draw));
        }
        if let Some([x, y, w, h]) = self.viewport {
            out.command(Command::Viewport { x, y, w, h });
        }
        if let Some([r, g, b, a]) = self.clear_color {
            out.command(Command::ClearColor { r, g, b, a });
        }
        out.command(Command::ProgramUse { program: live.programs.current });
        out.command(Command::SurfaceBind { surface: live.surfaces.bound });
        out.command(Command::FramebufferBind { framebuffer: live.framebuffers.bound });
        out.0
    }
}
