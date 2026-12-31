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
//! Carried: surfaces (a pbuffer with its color, a window with the BOs it
//! names and, if it is multisampled, its color samples, both with their
//! depth and stencil), buffers with their stores,
//! programs with the value of each uniform, up to `TABLE_BYTES` for one
//! context, and which program is in use, textures with their parameters (one
//! that is a BO sibling, and one whose every image `Image::of` takes, with
//! the texels of each layer) and samplers with their parameters,
//! up to `TEXTURE_RECORDS` for one context, renderbuffers that are BO
//! siblings, have no storage, or have a storage that `Storage::of` takes,
//! with the pixels, framebuffer objects with their attachments,
//! their draw buffers and their read buffer, the vertex array state, the
//! texture and the sampler that each texture unit holds, the viewport, the
//! clear color, the clear-time and draw-time state, and which surface and
//! framebuffer object are bound. The stores, the texels, the pixels of the
//! renderbuffers and the depth and stencil of the surfaces of one context
//! are at most `CONTENT_BYTES` together.
//!
//! A multisampled storage is carried with one value for each pixel: the
//! resolve of its samples, which is all a renderer reads back. No blit
//! writes a multisampled image (ES 3.0.6 §4.3.3), so a `FramebufferTexels`
//! record gives that value to every sample of the pixel. The resolve of
//! the storage is the same in the new host; a later draw that covers part
//! of a pixel blends with equal samples. The same record writes a storage
//! of stencil alone: no texture has that format, so no blit brings its
//! pixels.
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

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use kgpu_stream::{
    AttribIPointer, AttribPointer, BlitFramebuffer, BlitResolve, CLEAR_COLOR_BIT, CLEAR_DEPTH_BIT, CLEAR_STENCIL_BIT,
    Command, DrawState, FramebufferAttach, FramebufferTexels,
    MAX_PAYLOAD_SIZE, ProgramCreate, RECORD_HEADER_SIZE, RenderbufferStorageMultisample, STREAM_HEADER_SIZE, StateBlock,
    TexImage, TexStorage,
    TexSubImage, TextureCopy, TextureImage, TextureKeep, UniformData, buf, draw, fb, tex, uni, vtx,
};
use wasm_posix_shared::kgpu::{KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU_MAX_BUFFERS};

use super::{
    BoSurface, CopySource, Live, MAX_FRAMEBUFFERS_PER_CONTEXT, MAX_SURFACES_PER_CONTEXT, MAX_TEXTURES_PER_CONTEXT, Point, Twin,
    is_volume,
};

/// The most records one stream of a checkpoint holds: far below
/// `kgpu_stream::MAX_RECORDS`, so its bytes stay small.
const STREAM_RECORDS: usize = 1024;

/// The bytes that hold the most records one stream of a checkpoint has.
pub(crate) const STREAM_BYTES: usize =
    STREAM_HEADER_SIZE + STREAM_RECORDS * (RECORD_HEADER_SIZE + MAX_PAYLOAD_SIZE as usize);

/// The most bytes the stores of the buffers, the texels of the textures and
/// the pixels of the renderbuffers and the depth and stencil of the surfaces
/// and the color samples of the windows of one carried context hold together. The shell keeps at most 2 GiB of
/// snapshot bytes for the device, and a context past this budget is not
/// carried.
const CONTENT_BYTES: u64 = 256 << 20;

/// The row that names the texels of a storage of stencil alone, as a row of
/// `tex::SIZED_PAIRS` names those of another storage. ES 3.0.6 Table 3.2
/// has none: no upload makes an image of `STENCIL_INDEX8`.
const STENCIL: (u32, u32, u32, u32) = (fb::STENCIL_INDEX8, tex::STENCIL_INDEX, tex::UNSIGNED_BYTE, 1);

/// The six faces of a cube map texture.
const CUBE_FACES: core::ops::RangeInclusive<u32> = tex::CUBE_MAP_POSITIVE_X..=tex::CUBE_MAP_NEGATIVE_Z;

/// The most images and parameters that `Carried` records for the textures
/// and the samplers of one context, in executor memory. A context past this
/// budget is not carried.
const TEXTURE_RECORDS: usize = 8192;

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
/// one, by its name, each program, by its name, the
/// tight rows of each layer of each image of `Carried::images` that is not
/// empty, by its texture, face, level and layer, and the pixels of each storage of
/// `Carried::storages` that is not empty, by its renderbuffer: the
/// `width * height * 4` RGBA8 bytes of an unsigned normalized color, or the
/// tight rows of the texels of `Storage::texels`, and those texels of the depth and stencil of
/// each surface of `Carried::depths`, by its surface, and the
/// `width * height * 4` RGBA8 bytes of the color of each window of
/// `Carried::colors`, by its surface.
#[derive(Debug, Default)]
pub(crate) struct Contents {
    pub pbuffers: Vec<u32>,
    pub colors: BTreeMap<u32, u32>,
    pub depths: BTreeMap<u32, u32>,
    pub stores: BTreeMap<u32, u32>,
    pub programs: BTreeMap<u32, Program>,
    pub images: BTreeMap<(u32, u32, i32, i32), u32>,
    pub renderbuffers: BTreeMap<u32, u32>,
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

/// An image of a texture that holds unsigned normalized red, green, blue,
/// alpha or luminance, half floats or floats of red, of red and green or
/// of all four, integers of red, of red and green or of all four,
/// `RGB10_A2`, `SRGB8_ALPHA8`, or depth with or without stencil: its width,
/// its height and its depth (1 but for an image of a 3D or 2D array
/// texture), its internal format, and the format and the type of its
/// texels in the snapshot bytes, a pair of `tex::PIXEL_FORMATS`, or for
/// depth and for a format that is `Storage::exact` the pair that
/// `tex::SIZED_PAIRS` gives the internal format first.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Image {
    pub size: [i32; 3],
    pub internalformat: u32,
    pub format: u32,
    pub type_: u32,
}

impl Image {
    /// The image of `internalformat` that a record made at `face`, from
    /// texels of `type_` when `internalformat` is not sized. `None` for an
    /// image that `streams` does not write: the renderer reads depth,
    /// luminance and alpha with a draw, and no draw of it samples a layer
    /// of a 3D or 2D array texture, and no framebuffer object of it takes
    /// an image of integers of red, green and blue.
    fn of(face: u32, size: [i32; 3], internalformat: u32, type_: u32) -> Option<Image> {
        let drawn = fb::has_depth(internalformat)
            || matches!(internalformat, tex::ALPHA | tex::LUMINANCE | tex::LUMINANCE_ALPHA);
        let unread =
            fb::is_integer(internalformat) && tex::sized(internalformat).is_some_and(|sized| sized.base == tex::RGB);
        let (format, type_) = match internalformat {
            _ if drawn && is_volume(face) || unread => return None,
            tex::RGBA8 => (tex::RGBA, tex::UNSIGNED_BYTE),
            tex::RGB8 => (tex::RGB, tex::UNSIGNED_BYTE),
            tex::RGBA4 => (tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4),
            tex::RGB5_A1 => (tex::RGBA, tex::UNSIGNED_SHORT_5_5_5_1),
            tex::RGB565 => (tex::RGB, tex::UNSIGNED_SHORT_5_6_5),
            tex::R8 => (tex::RED, tex::UNSIGNED_BYTE),
            tex::RG8 => (tex::RG, tex::UNSIGNED_BYTE),
            tex::R16F => (tex::RED, tex::HALF_FLOAT_OES),
            tex::RG16F => (tex::RG, tex::HALF_FLOAT_OES),
            tex::RGBA16F => (tex::RGBA, tex::HALF_FLOAT_OES),
            tex::R32F => (tex::RED, tex::FLOAT),
            tex::RG32F => (tex::RG, tex::FLOAT),
            tex::RGBA32F => (tex::RGBA, tex::FLOAT),
            first if fb::has_depth(first) || Storage::exact(first) => {
                let &(_, format, type_, _) = tex::SIZED_PAIRS.iter().find(|pair| pair.0 == first)?;
                (format, type_)
            }
            _ if tex::FORMATS.contains(&internalformat) => (internalformat, type_),
            _ => return None,
        };
        Some(Image { size, internalformat, format, type_ })
    }

    /// The bytes of the tight rows of one layer.
    fn layer(&self) -> u64 {
        let [width, height, _] = self.size;
        let texel = tex::bytes_per_pixel(self.format, self.type_)
            .or_else(|| tex::es3_pixel_bytes(self.internalformat, self.format, self.type_));
        width as u64 * height as u64 * u64::from(texel.unwrap_or(0))
    }

    /// The bytes of the tight rows of its layers.
    fn bytes(&self) -> u64 {
        self.layer() * self.size[2] as u64
    }
}

/// The storage that a `RenderbufferStorage` gave a renderbuffer, or that a
/// surface has for its color or for its depth and stencil: its internal
/// format, its width and its height, and its samples for each pixel (0 for
/// a storage that is not multisampled).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Storage {
    pub internalformat: u32,
    pub size: [i32; 2],
    pub samples: i32,
}

impl Storage {
    /// The storage of `internalformat` that a record made: unsigned
    /// normalized color, floats, integers, `RGB10_A2` or `SRGB8_ALPHA8`
    /// with one sample, depth, stencil, or depth and stencil. `None` for a
    /// storage that `streams` does not write.
    fn of(internalformat: u32, size: [i32; 2], samples: i32) -> Option<Storage> {
        let color =
            matches!(internalformat, fb::RGBA4 | fb::RGB5_A1 | fb::RGB565 | fb::RGB8 | fb::RGBA8 | fb::R8 | fb::RG8);
        let floats = tex::sized(internalformat).is_some_and(|sized| sized.kind == tex::Kind::Float);
        let texels = samples == 0 && (floats || Storage::exact(internalformat));
        let held = color || texels || fb::has_depth(internalformat) || fb::has_stencil(internalformat);
        held.then_some(Storage { internalformat, size, samples })
    }

    /// Whether a color storage of `internalformat` holds what the RGBA8
    /// bytes of a read do not: integers, 10 bits for a component, or sRGB
    /// values, which a blit from a linear texture would encode again.
    fn exact(internalformat: u32) -> bool {
        fb::is_integer(internalformat) || matches!(internalformat, tex::RGB10_A2 | tex::SRGB8_ALPHA8)
    }

    /// The row of ES 3.0.6 Table 3.2 that names the texels of a storage of
    /// depth, of integers, of `RGB10_A2` or of `SRGB8_ALPHA8`, its first,
    /// or of floats, its first of half floats or of floats, which hold each
    /// value of the storage, or `STENCIL` for a storage of stencil alone.
    /// `None` for any other unsigned normalized color.
    fn pair(&self) -> Option<&'static (u32, u32, u32, u32)> {
        if self.internalformat == fb::STENCIL_INDEX8 {
            return Some(&STENCIL);
        }
        let named = |pair: &&(u32, u32, u32, u32)| {
            fb::has_depth(pair.0) || Storage::exact(pair.0) || matches!(pair.2, tex::HALF_FLOAT | tex::FLOAT)
        };
        tex::SIZED_PAIRS.iter().filter(|pair| pair.0 == self.internalformat).find(named)
    }

    /// The format and the type of its texels in the snapshot bytes, for a
    /// storage that `pair` names. `None` for any other unsigned normalized
    /// color, which is RGBA8 bytes there.
    pub fn texels(&self) -> Option<(u32, u32)> {
        self.pair().map(|&(_, format, type_, _)| (format, type_))
    }

    /// The bytes of its pixels in the snapshot bytes.
    fn bytes(&self) -> u64 {
        let [width, height] = self.size;
        width as u64 * height as u64 * self.pair().map_or(4, |pair| u64::from(pair.3))
    }

    /// The storage of the depth and stencil of a surface of `size` with
    /// `depth_bits` and `stencil_bits` and `samples`, in the format that a
    /// renderer gives it. `None` for a surface with neither.
    fn of_surface((depth_bits, stencil_bits): (u8, u8), size: [u32; 2], samples: i32) -> Option<Storage> {
        let internalformat = match (depth_bits, stencil_bits) {
            (0, _) => return None,
            (_, 0) => tex::DEPTH_COMPONENT24,
            _ => tex::DEPTH24_STENCIL8,
        };
        Some(Storage { internalformat, size: size.map(|side| side as i32), samples })
    }

    /// Whether the pixels come through a texture and a blit: a storage with
    /// one sample that is not of stencil alone.
    fn blitted(&self) -> bool {
        self.samples == 0 && self.internalformat != fb::STENCIL_INDEX8
    }

    /// The commands that give the pixels at entry `buffer` to the image of
    /// this storage that framebuffer `draw` holds. The pixels of a storage
    /// that is `blitted` come from `texture` through a blit from
    /// `framebuffer`, two names that no object of the context has. A blit
    /// converts a color to the format of the image, and takes depth and
    /// stencil only from a texture of the same format, so the pixels are
    /// exact. No blit writes a multisampled image (ES 3.0.6 §4.3.3), and no
    /// texture has stencil alone: each sample of a pixel of such a storage
    /// gets the texel of the pixel.
    fn written(self, buffer: u32, texture: u32, framebuffer: u32, draw: u32) -> Vec<Command> {
        let Storage { internalformat, size: [width, height], .. } = self;
        let (level, buffer_offset) = (0, 0);
        if !self.blitted() {
            let (format, type_) = self.texels().unwrap_or((tex::RGBA, tex::UNSIGNED_BYTE));
            let texels = FramebufferTexels { framebuffer: draw, format, type_, width, height, buffer, buffer_offset };
            return alloc::vec![Command::FramebufferTexels(texels)];
        }
        let upload = match self.texels() {
            Some((format, type_)) => {
                let (target, depth) = (tex::TEXTURE_2D, 1);
                Command::TexImage(TexImage {
                    texture, target, level, internalformat, width, height, depth, format, type_, buffer, buffer_offset,
                })
            }
            None => {
                let (face, internalformat) = (tex::TEXTURE_2D, tex::RGBA);
                let (format, type_) = (tex::RGBA, tex::UNSIGNED_BYTE);
                Command::TextureImage(TextureImage {
                    texture, face, level, internalformat, width, height, format, type_, buffer, buffer_offset,
                })
            }
        };
        let blit = BlitFramebuffer {
            read: framebuffer,
            draw,
            src: [0, 0, width, height],
            dst: [0, 0, width, height],
            mask: self.points().fold(0, |mask, (_, bit)| mask | bit),
            filter: tex::NEAREST,
            resolve: BlitResolve::default(),
        };
        let made = [Command::TextureCreate { texture, target: tex::TEXTURE_2D }, upload];
        made.into_iter()
            .chain([Command::FramebufferCreate { framebuffer }])
            .chain(self.attached(framebuffer, fb::TEXTURE, texture, tex::TEXTURE_2D))
            .chain([
                Command::BlitFramebuffer(blit),
                Command::FramebufferDestroy { framebuffer },
                Command::TextureDestroy { texture },
            ])
            .collect()
    }

    /// The attachment points that an image of this storage takes, each with
    /// its bit of a blit mask.
    fn points(self) -> impl Iterator<Item = (u32, u32)> {
        [
            (
                fb::COLOR_ATTACHMENT0,
                CLEAR_COLOR_BIT,
                !fb::has_depth(self.internalformat) && !fb::has_stencil(self.internalformat),
            ),
            (fb::DEPTH_ATTACHMENT, CLEAR_DEPTH_BIT, fb::has_depth(self.internalformat)),
            (fb::STENCIL_ATTACHMENT, CLEAR_STENCIL_BIT, fb::has_stencil(self.internalformat)),
        ]
        .into_iter()
        .filter_map(|(attachment, bit, held)| held.then_some((attachment, bit)))
    }

    /// The commands that attach object `name` of `kind` and `target` to
    /// each point of `points` of `framebuffer`.
    fn attached(self, framebuffer: u32, kind: u32, name: u32, target: u32) -> impl Iterator<Item = Command> {
        self.points().map(move |(attachment, _)| {
            Command::FramebufferAttach(FramebufferAttach { framebuffer, attachment, kind, name, target, level: 0 })
        })
    }
}

/// What the records of a context gave a texture.
#[derive(Clone, Debug, Default)]
struct Texture {
    /// Each image that a `TextureImage`, a `TexImage`, a `TexStorage` or a
    /// `TextureCopy` made, by its face (`tex::TEXTURE_2D`, a cube face, or
    /// the target of a 3D or 2D array texture) and level.
    images: BTreeMap<(u32, i32), Image>,
    /// The levels of the storage that a `TexStorage` made, or 0.
    levels: i32,
    /// The value of each parameter that a `TextureParam` set.
    params: BTreeMap<u32, u32>,
}

/// What a texture unit holds, as the last `TextureBind` or
/// `TextureBindBlack` of the unit left it: `black` is 0 for a texture.
#[derive(Clone, Copy, Debug)]
struct Unit {
    target: u32,
    texture: u32,
    black: u32,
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
    textures: BTreeMap<u32, Texture>,
    texture_records: usize,
    /// The textures that hold what `streams` does not write.
    unwritten: BTreeSet<u32>,
    units: [Option<Unit>; draw::UNITS as usize],
    /// The value of each parameter that a `SamplerParam` set, by its
    /// sampler.
    samplers: BTreeMap<u32, BTreeMap<u32, u32>>,
    /// The sampler that each texture unit holds, or 0.
    unit_samplers: [u32; draw::UNITS as usize],
    /// The draw buffers and the read buffer that a `FramebufferBuffers` set,
    /// by its framebuffer object.
    buffers: BTreeMap<u32, (u32, u32)>,
    /// The storage of each renderbuffer that has one of its own: `None` for
    /// a storage that `streams` does not write.
    storages: BTreeMap<u32, Option<Storage>>,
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
            textures: BTreeMap::new(),
            texture_records: 0,
            unwritten: BTreeSet::new(),
            units: [None; draw::UNITS as usize],
            samplers: BTreeMap::new(),
            unit_samplers: [0; draw::UNITS as usize],
            buffers: BTreeMap::new(),
            storages: BTreeMap::new(),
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

    /// The storage of the depth and stencil of each surface that has them,
    /// with its surface. A window has no color buffer only after a swap,
    /// which leaves its depth and stencil undefined (EGL 1.5 §3.10.1), so
    /// such a window has none here.
    pub fn depths(&self, live: &Live) -> Vec<(u32, Storage)> {
        let pbuffers = self.pbuffers().iter().map(|p| (p.surface, (p.depth_bits, p.stencil_bits), [p.width, p.height], 0));
        let drawn = live.bo_surfaces.iter().filter(|(_, window)| window.color.is_some());
        let windows = drawn.map(|(&surface, window)| (surface, window.depth, window.size, i32::from(window.samples)));
        let storage = |(surface, bits, size, samples)| Some((surface, Storage::of_surface(bits, size, samples)?));
        pbuffers.chain(windows).filter_map(storage).collect()
    }

    /// The storage of the color samples of each multisampled window that
    /// has a color buffer, with its surface. A swap leaves them undefined
    /// too.
    pub fn colors(&self, live: &Live) -> Vec<(u32, Storage)> {
        let multisampled = live.bo_surfaces.iter().filter(|(_, window)| window.color.is_some() && window.samples != 0);
        let storage = |(&surface, window): (&u32, &BoSurface)| {
            let (size, samples) = (window.size.map(|side| side as i32), i32::from(window.samples));
            (surface, Storage { internalformat: fb::RGBA8, size, samples })
        };
        multisampled.map(storage).collect()
    }

    /// Each image that `streams` writes, with its texture, face and level.
    pub fn images(&self) -> impl Iterator<Item = (u32, u32, i32, Image)> {
        self.textures.iter().flat_map(|(&texture, recorded)| {
            recorded.images.iter().map(move |(&(face, level), &image)| (texture, face, level, image))
        })
    }

    /// Each storage that `streams` writes, with its renderbuffer.
    pub fn storages(&self) -> impl Iterator<Item = (u32, Storage)> {
        self.storages.iter().filter_map(|(&renderbuffer, storage)| Some((renderbuffer, (*storage)?)))
    }

    fn forget(&mut self, texture: u32) {
        if let Some(recorded) = self.textures.remove(&texture) {
            self.texture_records -= recorded.images.len() + recorded.params.len();
        }
    }

    /// A record gave `texture` what `streams` does not write.
    fn unwritten(&mut self, texture: u32) {
        self.forget(texture);
        self.unwritten.insert(texture);
    }

    /// Whether this record has room for one more image or parameter.
    fn room(&mut self) -> bool {
        if self.unknown {
            return false;
        }
        if self.texture_records == TEXTURE_RECORDS {
            self.unknown = true;
            self.textures.clear();
            self.samplers.clear();
            self.texture_records = 0;
            return false;
        }
        true
    }

    /// The record of `texture`, with room for one more image or parameter.
    fn recorded(&mut self, texture: u32) -> Option<&mut Texture> {
        if self.unwritten.contains(&texture) || !self.room() {
            return None;
        }
        Some(self.textures.entry(texture).or_default())
    }

    /// A record gave `texture` an image, as `Image::of` takes it.
    fn image(&mut self, texture: u32, face: u32, level: i32, size: [i32; 3], internalformat: u32, type_: u32) {
        let Some(image) = Image::of(face, size, internalformat, type_) else { return self.unwritten(texture) };
        let Some(recorded) = self.recorded(texture) else { return };
        if recorded.images.insert((face, level), image).is_none() {
            self.texture_records += 1;
        }
    }

    /// A stream of the context ran `copy`, which read `source`.
    pub fn copy(&mut self, copy: &TextureCopy, source: &CopySource) {
        let Some(type_) = self.copied(copy, source) else { return self.unwritten(copy.texture) };
        let size = [copy.width, copy.height, 1];
        self.image(copy.texture, copy.face, copy.level, size, copy.internalformat, type_);
    }

    /// The type of the texels of the image that `copy` made from `source`.
    /// A sized format has its own. A copy from a surface, or into an image
    /// that is not RGB or RGBA, gives unsigned bytes. A copy into an image
    /// of RGB or RGBA from a framebuffer object gives the components of
    /// the image that the read buffer names (ES 3.0.6 Table 3.15): bytes
    /// from bytes, and from packed shorts 5-6-5 for RGB and the type of the
    /// source for RGBA. `None` for a source that no row of the table takes,
    /// that is `Storage::exact`, or whose components this record does not
    /// know.
    fn copied(&self, copy: &TextureCopy, source: &CopySource) -> Option<u32> {
        let surface = copy.flip_y || source.framebuffer == 0;
        if surface || !matches!(copy.internalformat, tex::RGB | tex::RGBA) {
            return Some(tex::UNSIGNED_BYTE);
        }
        let read = self.buffers.get(&source.framebuffer).map_or(fb::COLOR_ATTACHMENT0, |&(_, read)| read);
        let point = (*source.colors.get(read.wrapping_sub(fb::COLOR_ATTACHMENT0) as usize)?)?;
        // An object with no image of its own at the point has the storage
        // of a BO, which is bytes.
        let read = match point.kind {
            fb::RENDERBUFFER => match self.storages.get(&point.name) {
                Some(storage) => {
                    let Storage { internalformat, size: [width, height], .. } = (*storage)?;
                    Some(Image::of(tex::TEXTURE_2D, [width, height, 1], internalformat, tex::UNSIGNED_BYTE)?)
                }
                None => None,
            },
            _ if self.unwritten.contains(&point.name) => return None,
            _ => self.textures.get(&point.name).and_then(|held| held.images.get(&(point.target, point.level))).copied(),
        };
        if read.is_some_and(|image| Storage::exact(image.internalformat)) {
            return None;
        }
        let read = read.map_or(tex::UNSIGNED_BYTE, |image| image.type_);
        match (copy.internalformat, read) {
            (_, tex::UNSIGNED_BYTE) => Some(tex::UNSIGNED_BYTE),
            (tex::RGBA, tex::UNSIGNED_SHORT_4_4_4_4 | tex::UNSIGNED_SHORT_5_5_5_1) => Some(read),
            (tex::RGB, tex::UNSIGNED_SHORT_4_4_4_4 | tex::UNSIGNED_SHORT_5_5_5_1 | tex::UNSIGNED_SHORT_5_6_5) => {
                Some(tex::UNSIGNED_SHORT_5_6_5)
            }
            _ => None,
        }
    }

    /// `texture` has no image and no storage.
    fn empty(&mut self, texture: u32) {
        if let Some(recorded) = self.textures.get_mut(&texture) {
            self.texture_records -= recorded.images.len();
            recorded.images.clear();
            recorded.levels = 0;
        }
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

            Command::TextureDestroy { texture } => {
                self.forget(texture);
                self.unwritten.remove(&texture);
                // The renderer leaves each unit that held the texture with
                // no texture of the same target.
                for unit in self.units.iter_mut().flatten().filter(|unit| unit.texture == texture) {
                    unit.texture = 0;
                }
            }
            Command::TextureImage(t) => {
                self.image(t.texture, t.face, t.level, [t.width, t.height, 1], t.format, t.type_)
            }
            Command::TexImage(t) => {
                self.image(t.texture, t.target, t.level, [t.width, t.height, t.depth], t.internalformat, t.type_)
            }
            // Each level of a 2D array texture has every layer.
            Command::TexStorage(t) => {
                let faces = if t.target == tex::TEXTURE_CUBE_MAP { CUBE_FACES } else { t.target..=t.target };
                self.empty(t.texture);
                for (face, level) in faces.flat_map(|face| (0..t.levels).map(move |level| (face, level))) {
                    let depth = if t.target == tex::TEXTURE_3D { (t.depth >> level).max(1) } else { t.depth };
                    let size = [(t.width >> level).max(1), (t.height >> level).max(1), depth];
                    self.image(t.texture, face, level, size, t.internalformat, tex::UNSIGNED_BYTE);
                }
                if let Some(recorded) = self.textures.get_mut(&t.texture) {
                    recorded.levels = t.levels;
                }
            }
            Command::TextureParam { texture, pname, value } => {
                if let Some(recorded) = self.recorded(texture)
                    && recorded.params.insert(pname, value).is_none()
                {
                    self.texture_records += 1;
                }
            }
            // The renderer makes each smaller image, down to 1x1 or to the
            // maximum level, from the image of the base level of each face.
            // The depth of a 3D image halves too, and a 2D array keeps its
            // layers. A storage has every image that it can get.
            Command::GenerateMipmap { texture } => {
                let Some(recorded) = self.textures.get(&texture) else { return self.unwritten(texture) };
                if recorded.levels != 0 {
                    return;
                }
                let param = |pname, unset| recorded.params.get(&pname).map_or(unset, |&value| value as i32);
                let (base, max) = (param(tex::TEXTURE_BASE_LEVEL, 0), param(tex::TEXTURE_MAX_LEVEL, 1000));
                let bases: Vec<(u32, Image)> = [tex::TEXTURE_2D, tex::TEXTURE_3D, tex::TEXTURE_2D_ARRAY]
                    .into_iter()
                    .chain(CUBE_FACES)
                    .filter_map(|face| Some((face, *recorded.images.get(&(face, base))?)))
                    .collect();
                if bases.is_empty() {
                    return self.unwritten(texture);
                }
                for (face, Image { size: [mut width, mut height, mut depth], internalformat, type_, .. }) in bases {
                    let halved = face == tex::TEXTURE_3D;
                    for level in base + 1..=max {
                        if width * height * if halved { depth } else { 1 } <= 1 {
                            break;
                        }
                        (width, height) = ((width / 2).max(1), (height / 2).max(1));
                        if halved {
                            depth = (depth / 2).max(1);
                        }
                        self.image(texture, face, level, [width, height, depth], internalformat, type_);
                    }
                }
            }
            // The storage of a BO takes the place of every image.
            Command::TextureFromBo { texture, .. } => self.empty(texture),
            Command::TextureFromImage { texture, .. }
            | Command::TextureOrphan { texture }
            | Command::TextureKeep(TextureKeep { texture, .. }) => self.unwritten(texture),
            Command::TextureBind { unit, target, texture } => {
                self.units[unit as usize] = Some(Unit { target, texture, black: 0 })
            }
            Command::TextureBindBlack { unit, target, kind } => {
                self.units[unit as usize] = Some(Unit { target, texture: 0, black: kind })
            }
            Command::SamplerParam { sampler, pname, value } => {
                if self.room() && self.samplers.entry(sampler).or_default().insert(pname, value).is_none() {
                    self.texture_records += 1;
                }
            }
            Command::SamplerDestroy { sampler } => {
                if let Some(params) = self.samplers.remove(&sampler) {
                    self.texture_records -= params.len();
                }
                // The renderer leaves each unit that held the sampler with
                // none.
                for held in self.unit_samplers.iter_mut().filter(|held| **held == sampler) {
                    *held = 0;
                }
            }
            Command::SamplerBind { unit, sampler } => self.unit_samplers[unit as usize] = sampler,
            Command::FramebufferBuffers { framebuffer, draw, read } => {
                self.buffers.insert(framebuffer, (draw, read));
            }
            Command::FramebufferDestroy { framebuffer } => {
                self.buffers.remove(&framebuffer);
            }
            Command::RenderbufferStorage { renderbuffer, internalformat, width, height } => {
                self.storages.insert(renderbuffer, Storage::of(internalformat, [width, height], 0));
            }
            Command::RenderbufferStorageMultisample(r) => {
                self.storages.insert(r.renderbuffer, Storage::of(r.internalformat, [r.width, r.height], r.samples));
            }
            Command::RenderbufferFromImage { renderbuffer, .. } => {
                self.storages.insert(renderbuffer, None);
            }
            // The storage of a BO takes the place of its own.
            Command::RenderbufferFromBo { renderbuffer, .. } | Command::RenderbufferDestroy { renderbuffer } => {
                self.storages.remove(&renderbuffer);
            }

            Command::SurfaceBo { .. }
            | Command::SurfaceColor { .. }
            | Command::SurfaceBind { .. }
            | Command::SurfaceResolve { .. }
            | Command::TextureCreate { .. }
            | Command::TextureSubImage(_)
            | Command::TextureCopy(_)
            | Command::TextureCopySub(_)
            | Command::TexSubImage(_)
            | Command::TexCopySub(_)
            | Command::TexSubImageFromBuffer(_)
            | Command::BufferCreate { .. }
            | Command::BufferData { .. }
            | Command::BufferSubData { .. }
            | Command::BufferCopy { .. }
            | Command::ReadPixelsToBuffer(_)
            | Command::ProgramCreate(_)
            | Command::ProgramUse { .. }
            | Command::UniformData(_)
            | Command::SamplerCreate { .. }
            | Command::RenderbufferCreate { .. }
            | Command::FramebufferCreate { .. }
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
            | Command::FramebufferTexels(_)
            | Command::Draw { .. }
            | Command::DrawIndexed { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
            | Command::FeedbackDraw(_)
            | Command::UniformBufferBind { .. }
            | Command::QueryBegin { .. }
            | Command::QueryEnd { .. } => {}
        }
    }

    /// Whether `streams` writes everything the context holds.
    pub fn carries(&self, live: &Live) -> bool {
        let stores = live.stores.values().map(|store| u64::from(store.size));
        let texels = self.images().map(|(_, _, _, image)| image.bytes());
        let depths = self.depths(live);
        let own = || self.storages().chain(depths.iter().copied());
        let pixels = own().chain(self.colors(live)).map(|(_, storage)| storage.bytes());
        // The pixels of a storage that is `blitted` come back through a
        // texture and a framebuffer object, and a renderbuffer is attached
        // to one more to get its pixels.
        let blitted = self.pbuffer_count != 0 || own().any(|(_, storage)| storage.blitted());
        let scratch = usize::from(blitted) + usize::from(self.storages().next().is_some());
        !self.unknown
            && self.unwritten.is_empty()
            && self.storages.values().all(Option::is_some)
            && stores.chain(texels).chain(pixels).sum::<u64>() <= CONTENT_BYTES
            && live.images.len() == 0
            && live.queries.iter().all(Option::is_none)
            && live.framebuffers.objects.len() + scratch <= MAX_FRAMEBUFFERS_PER_CONTEXT
            && (!blitted || live.textures.len() < MAX_TEXTURES_PER_CONTEXT)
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
        // framebuffer objects that carry the pixels of a surface or of a
        // renderbuffer take them.
        let texture = (1..).find(|name| !live.textures.contains_key(name)).unwrap_or(0);
        let mut free = (1..).filter(|name| !live.framebuffers.objects.contains_key(name));
        let [framebuffer, target] = [free.next().unwrap_or(0), free.next().unwrap_or(0)];
        let depths: BTreeMap<u32, Storage> = self.depths(live).into_iter().collect();
        let depth = |surface: u32| Some((*depths.get(&surface)?, *contents.depths.get(&surface)?));
        let colors: BTreeMap<u32, Storage> = self.colors(live).into_iter().collect();
        let color = |surface: u32| Some((*colors.get(&surface)?, *contents.colors.get(&surface)?));
        for (p, &at) in self.pbuffers().iter().zip(&contents.pbuffers) {
            let Pbuffer { surface, width, height, format, depth_bits, stencil_bits } = *p;
            out.room(18, 2);
            out.command(Command::SurfaceCreate { surface, width, height, depth_bits, stencil_bits, format });
            out.command(Command::SurfaceBind { surface });
            let color = Storage { internalformat: fb::RGBA8, size: [width as i32, height as i32], samples: 0 };
            for (storage, at) in [(color, at)].into_iter().chain(depth(surface)) {
                let buffer = out.entry(Entry::Data { at, len: storage.bytes() as u32 });
                for command in storage.written(buffer, texture, framebuffer, 0) {
                    out.command(command);
                }
            }
        }
        for (&surface, window) in &live.bo_surfaces {
            out.room(11, 4);
            let anchor = out.entry(Entry::Bo { bo: window.anchor, access: KGPU_ACCESS_READ });
            let (depth_bits, stencil_bits) = window.depth;
            out.command(Command::SurfaceBo { surface, anchor, depth_bits, stencil_bits, samples: window.samples });
            if let Some(color) = window.color {
                let buffer = out.entry(Entry::Bo { bo: color, access: KGPU_ACCESS_WRITE });
                out.command(Command::SurfaceColor { surface, buffer });
            }
            let held: Vec<(Storage, u32)> = color(surface).into_iter().chain(depth(surface)).collect();
            if held.is_empty() {
                continue;
            }
            out.command(Command::SurfaceBind { surface });
            for (storage, at) in held {
                let buffer = out.entry(Entry::Data { at, len: storage.bytes() as u32 });
                for command in storage.written(buffer, texture, framebuffer, 0) {
                    out.command(command);
                }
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
        for (&texture, &target) in &live.textures {
            out.room(2, 1);
            out.command(Command::TextureCreate { texture, target });
            if let Some(&bo) = live.siblings.textures.get(&texture) {
                let buffer = out.entry(Entry::Bo { bo, access: KGPU_ACCESS_READ });
                out.command(Command::TextureFromBo { texture, buffer });
            }
            let Some(recorded) = self.textures.get(&texture) else { continue };
            let levels = recorded.levels;
            let storage = recorded.images.values().next().filter(|_| levels != 0);
            if let Some(&Image { size: [width, height, depth], internalformat, .. }) = storage {
                let storage = TexStorage { texture, target, levels, internalformat, width, height, depth };
                out.room(1, 0);
                out.command(Command::TexStorage(storage));
            }
            for (&(face, level), image) in &recorded.images {
                let Image { size: [width, height, layers], internalformat, format, type_ } = *image;
                let (buffer_offset, depth, target) = (0, 1, face);
                // An upload into a sized image names half floats as OpenGL
                // ES 3.0 does.
                let sized = tex::webgl_type(type_);
                // A run of the snapshot bytes holds one layer, so an image
                // of a 3D or 2D array texture is made with no texels, and
                // each layer is uploaded into it.
                if is_volume(face) {
                    if levels == 0 {
                        let (buffer, depth) = (tex::NO_BUFFER, layers);
                        out.room(1, 0);
                        out.command(Command::TexImage(TexImage {
                            texture, target, level, internalformat, width, height, depth, format, type_: sized, buffer,
                            buffer_offset,
                        }));
                    }
                    for z in 0..layers {
                        let Some(&at) = contents.images.get(&(texture, face, level, z)) else { continue };
                        out.room(1, 1);
                        let buffer = out.entry(Entry::Data { at, len: image.layer() as u32 });
                        let (x, y) = (0, 0);
                        out.command(Command::TexSubImage(TexSubImage {
                            texture, target, level, x, y, z, width, height, depth, format, type_: sized, buffer,
                            buffer_offset,
                        }));
                    }
                    continue;
                }
                out.room(1, 1);
                let buffer = match contents.images.get(&(texture, face, level, 0)) {
                    Some(&at) => out.entry(Entry::Data { at, len: image.layer() as u32 }),
                    None => tex::NO_BUFFER,
                };
                out.command(if levels != 0 {
                    let (x, y, z) = (0, 0, 0);
                    Command::TexSubImage(TexSubImage {
                        texture, target, level, x, y, z, width, height, depth, format, type_: sized, buffer,
                        buffer_offset,
                    })
                } else if internalformat != format {
                    Command::TexImage(TexImage {
                        texture, target, level, internalformat, width, height, depth, format, type_: sized, buffer,
                        buffer_offset,
                    })
                } else {
                    Command::TextureImage(TextureImage {
                        texture, face, level, internalformat, width, height, format, type_, buffer, buffer_offset,
                    })
                });
            }
            for (&pname, &value) in &recorded.params {
                out.room(1, 0);
                out.command(Command::TextureParam { texture, pname, value });
            }
        }
        for &sampler in &live.samplers {
            out.room(1, 0);
            out.command(Command::SamplerCreate { sampler });
            for (&pname, &value) in self.samplers.get(&sampler).into_iter().flatten() {
                out.room(1, 0);
                out.command(Command::SamplerParam { sampler, pname, value });
            }
        }
        for &renderbuffer in &live.renderbuffers {
            out.room(2, 1);
            out.command(Command::RenderbufferCreate { renderbuffer });
            if let Some(&bo) = live.siblings.renderbuffers.get(&renderbuffer) {
                let buffer = out.entry(Entry::Bo { bo, access: KGPU_ACCESS_READ });
                out.command(Command::RenderbufferFromBo { renderbuffer, buffer });
            }
            let Some(&Some(storage)) = self.storages.get(&renderbuffer) else { continue };
            let Storage { internalformat, size: [width, height], samples } = storage;
            out.command(match samples {
                0 => Command::RenderbufferStorage { renderbuffer, internalformat, width, height },
                _ => Command::RenderbufferStorageMultisample(RenderbufferStorageMultisample {
                    renderbuffer, samples, internalformat, width, height,
                }),
            });
            let Some(&at) = contents.renderbuffers.get(&renderbuffer) else { continue };
            out.room(12, 1);
            let buffer = out.entry(Entry::Data { at, len: storage.bytes() as u32 });
            let commands = [Command::FramebufferCreate { framebuffer: target }]
                .into_iter()
                .chain(storage.attached(target, fb::RENDERBUFFER, renderbuffer, fb::RENDERBUFFER))
                .chain(storage.written(buffer, texture, framebuffer, target))
                .chain([Command::FramebufferDestroy { framebuffer: target }]);
            for command in commands {
                out.command(command);
            }
        }
        let sibling = |point: &Point| match point.kind {
            fb::RENDERBUFFER => live.siblings.renderbuffers.get(&point.name).copied(),
            _ => live.siblings.textures.get(&point.name).copied(),
        };
        // An attach makes GL bind the framebuffer object, so its stream
        // lists the BO of each sibling of the object, with write access.
        for (&framebuffer, points) in &live.framebuffers.objects {
            out.room(2 + points.len(), points.len());
            for bo in points.iter().flatten().filter_map(sibling) {
                out.entry(Entry::Bo { bo, access: KGPU_ACCESS_WRITE });
            }
            out.command(Command::FramebufferCreate { framebuffer });
            for (point, &attachment) in points.iter().zip(&fb::ATTACHMENTS) {
                if let Some(point) = point {
                    out.command(point.attach(framebuffer, attachment));
                }
            }
            if let Some(&(draw, read)) = self.buffers.get(&framebuffer) {
                out.command(Command::FramebufferBuffers { framebuffer, draw, read });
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
        let siblings = attached.into_iter().flatten().flatten().filter_map(sibling);
        let colors: Vec<u32> = window.and_then(|w| w.color).into_iter().chain(siblings).collect();
        // A bind of a sibling makes a draw sample its BO, so the stream
        // lists that one too.
        let units = (0..).zip(&self.units).filter_map(|(unit, held)| held.map(|held| (unit, held)));
        let sampled = self.units.iter().flatten().filter_map(|unit| live.siblings.textures.get(&unit.texture));
        let sampled: BTreeSet<u32> =
            sampled.copied().filter(|bo| !colors.contains(bo) && window.is_none_or(|w| w.anchor != *bo)).collect();
        out.room(7 + 2 * self.units.len(), 1 + colors.len() + sampled.len());
        if let Some(window) = window {
            out.entry(Entry::Bo { bo: window.anchor, access: KGPU_ACCESS_READ });
        }
        for bo in sampled {
            out.entry(Entry::Bo { bo, access: KGPU_ACCESS_READ });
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
        for (unit, Unit { target, texture, black }) in units {
            out.command(match black {
                0 => Command::TextureBind { unit, target, texture },
                kind => Command::TextureBindBlack { unit, target, kind },
            });
        }
        for (unit, &sampler) in (0..).zip(&self.unit_samplers) {
            if sampler != 0 {
                out.command(Command::SamplerBind { unit, sampler });
            }
        }
        out.command(Command::ProgramUse { program: live.programs.current });
        out.command(Command::SurfaceBind { surface: live.surfaces.bound });
        out.command(Command::FramebufferBind { framebuffer: live.framebuffers.bound });
        out.0
    }
}
