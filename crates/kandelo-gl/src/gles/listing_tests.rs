//! The driver's `Listing` against the executor's BO planning (slice
//! review I1): one command sequence is fed to both, and they must agree
//! command by command.
//!
//! WHY: the listing mirrors the executor's BO model by hand
//! (`listing.rs`), and a stream version that teaches the executor a new
//! command can leave the mirror behind unnoticed (stream 19's
//! `TextureFromImage` did). So each command of each sequence below is
//! submitted alone, after its predecessors, with exactly the BO entries
//! `Listing::apply` answers for it, to a real `kandelo-gpu-executor` over
//! its recording backend:
//! - the executor must accept it (the listing names every BO the command
//!   needs, with the access it needs);
//! - and each entry must be needed: dropping it, or a WRITE entry
//!   lowered to READ, must make the executor refuse the command (the
//!   listing names nothing the executor does not check).
//!
//! The READ half of a READ|WRITE entry is not checked: the executor
//! accepts a WRITE entry wherever it needs READ, so only the kernel's
//! implicit fences tell them apart.

use super::listing::{Listing, READ, WRITE};
use kandelo_gpu_executor::Executor;
use kandelo_gpu_executor::backend::RecordingBackend;
use kgpu_stream::{
    BlitFramebuffer, CLEAR_COLOR_BIT, ClearBuffer, Command, Encoder, FramebufferAttach, FramebufferAttachLayer, ImageCreate, ImageDesc,
    InvalidateFramebuffer, RenderbufferStorageMultisample, TextureCopySub, TextureImage, TextureSubImage, fb, img, tex,
};
use std::vec;
use std::vec::Vec;
use wasm_posix_shared::kgpu::{
    BoCreatePayload, BufferSpec, CompletionKind, Extent, KGPU_ACCESS_BO, SubmissionHeader, SubmissionKind,
    encode_submission,
};

const CONTEXT: u32 = 1;
/// The DRM fd every listed BO is named on; its GEM handles are the
/// executor's BO ids.
const FD: i32 = 3;
const ARGB8888: u32 = 0x3432_5241;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_RGBA4: u32 = 0x8056;
/// Device BOs, all 4x4: a window's anchor and color, two siblings.
const ANCHOR: u32 = 3;
const COLOR: u32 = 4;
const BO_A: u32 = 5;
const BO_B: u32 = 6;
const WINDOW: u32 = 7;
const T: u32 = 1;
const S: u32 = 2;
const R: u32 = 3;
const F: u32 = 1;
const IMAGE: u32 = 1;
/// A plain (pbuffer) surface, bound before every sequence.
const PLAIN: u32 = 9;
/// The setup submission's sequence number; each sequence's commands
/// follow it.
const SETUP_SEQNO: u64 = 1;

/// Entry 0 of every table: guest memory the commands read and write
/// (`ReadPixels`, `TextureSubImage`); BO entries follow.
const MEMORY: u32 = 0;
/// The index a command with a BO entry of its own names: the first BO
/// entry, which the harness puts first as `CommandBuffer::record_bo` does.
const OWN: u32 = 1;

/// One command of a sequence, with the BO its own buffer index names.
#[derive(Clone, Copy)]
struct Step(Command, Option<u32>);

fn own(command: Command, bo: u32) -> Step {
    Step(command, Some(bo))
}

fn plain(command: Command) -> Step {
    Step(command, None)
}

fn rgba_image(texture: u32) -> Command {
    Command::TextureImage(TextureImage {
        texture,
        face: tex::TEXTURE_2D,
        level: 0,
        internalformat: GL_RGBA,
        width: 4,
        height: 4,
        format: GL_RGBA,
        type_: GL_UNSIGNED_BYTE,
        buffer: tex::NO_BUFFER,
        buffer_offset: 0,
    })
}

fn attach(kind: u32, name: u32) -> Command {
    let target = if kind == fb::TEXTURE { tex::TEXTURE_2D } else { fb::RENDERBUFFER };
    Command::FramebufferAttach(FramebufferAttach {
        framebuffer: F,
        attachment: fb::ATTACHMENTS[0],
        kind,
        name,
        target,
        level: 0,
    })
}

fn sub_image(texture: u32) -> Command {
    Command::TextureSubImage(TextureSubImage {
        texture,
        face: tex::TEXTURE_2D,
        level: 0,
        x: 0,
        y: 0,
        width: 2,
        height: 2,
        format: GL_RGBA,
        type_: GL_UNSIGNED_BYTE,
        buffer: MEMORY,
        buffer_offset: 0,
    })
}

fn copy_sub(texture: u32) -> Command {
    Command::TextureCopySub(TextureCopySub {
        texture,
        face: tex::TEXTURE_2D,
        level: 0,
        xoffset: 0,
        yoffset: 0,
        x: 0,
        y: 0,
        width: 2,
        height: 2,
        format: GL_RGBA,
        type_: GL_UNSIGNED_BYTE,
        source_format: GL_RGBA,
        source_type: GL_UNSIGNED_BYTE,
        flip_y: false,
    })
}

const DESC: ImageDesc = ImageDesc { width: 4, height: 4, format: GL_RGBA, type_: GL_UNSIGNED_BYTE };

/// Texture `S` with a 4x4 RGBA level 0, then its image `IMAGE`.
fn gl_image() -> Vec<Step> {
    vec![
        plain(Command::TextureCreate { texture: S, target: tex::TEXTURE_2D }),
        plain(rgba_image(S)),
        plain(Command::ImageCreate(ImageCreate {
            image: IMAGE,
            kind: img::TEXTURE,
            object: S,
            face: tex::TEXTURE_2D,
            level: 0,
            desc: DESC,
        })),
    ]
}

/// A capture of one triangle into the first 48 bytes of `buffer`, by the
/// setup's program, which captures one vec4.
fn capture(buffer: u32, discard: bool) -> kgpu_stream::FeedbackDraw {
    let mut ranges = [kgpu_stream::FeedbackRange::default(); kgpu_stream::draw::FEEDBACK_POINTS];
    ranges[0] = kgpu_stream::FeedbackRange { buffer, offset: 0, size: 48 };
    kgpu_stream::FeedbackDraw { mode: 4, first: 0, count: 3, instances: 1, discard, ranges }
}

/// The sequences, each covering the BO rule of every command it holds.
fn sequences() -> Vec<(&'static str, Vec<Step>)> {
    let window = vec![
        own(Command::SurfaceBo { surface: WINDOW, anchor: OWN, depth_bits: 0, stencil_bits: 0, samples: 0 }, ANCHOR),
        own(Command::SurfaceColor { surface: WINDOW, buffer: OWN }, COLOR),
        plain(Command::SurfaceBind { surface: WINDOW }),
        plain(Command::Viewport { x: 0, y: 0, w: 4, h: 4 }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: 0x1401, buffer: MEMORY }),
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        plain(rgba_image(T)),
        plain(copy_sub(T)),
        plain(Command::FramebufferBind { framebuffer: 0 }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        plain(Command::SurfaceColor { surface: WINDOW, buffer: kgpu_stream::SURFACE_COLOR_NONE }),
        plain(Command::SurfaceBind { surface: WINDOW }),
        plain(Command::SurfaceDestroy { surface: WINDOW }),
    ];
    let sampled = vec![
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_A),
        plain(Command::TextureParam { texture: T, pname: tex::TEXTURE_MIN_FILTER, value: tex::NEAREST }),
        plain(Command::TextureBind { unit: 3, target: tex::TEXTURE_2D, texture: T }),
        plain(sub_image(T)),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        // A capture is a draw too; the buffers it writes are never a BO's.
        plain(Command::BufferCreate { buffer: 9 }),
        plain(Command::BufferData {
            buffer: 9,
            size: 64,
            usage: kgpu_stream::buf::STATIC_DRAW,
            src: kgpu_stream::buf::NO_SOURCE,
            target: kgpu_stream::buf::ARRAY_BUFFER,
            src_offset: 0,
        }),
        plain(Command::FeedbackDraw(capture(9, false))),
        plain(Command::FeedbackDraw(capture(9, true))),
        // A black texture of another kind on the unit samples no BO.
        plain(Command::TextureBindBlack {
            unit: 3,
            target: tex::TEXTURE_2D,
            kind: kgpu_stream::uni::SampleKind::Int as u32,
        }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        plain(Command::TextureBind { unit: 3, target: tex::TEXTURE_2D, texture: T }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::TextureDestroy { texture: T }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
    ];
    let framebuffer = vec![
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_A),
        plain(Command::FramebufferCreate { framebuffer: F }),
        plain(attach(fb::TEXTURE, T)),
        plain(Command::FramebufferBind { framebuffer: F }),
        plain(Command::Viewport { x: 0, y: 0, w: 4, h: 4 }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: 0x1401, buffer: MEMORY }),
        // Attached, it is attached again with the new BO: a write.
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_B),
        plain(rgba_image(T)),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::RenderbufferCreate { renderbuffer: R }),
        own(Command::RenderbufferFromBo { renderbuffer: R, buffer: OWN }, BO_A),
        plain(attach(fb::RENDERBUFFER, R)),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::RenderbufferStorage { renderbuffer: R, internalformat: GL_RGBA4, width: 4, height: 4 }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        own(Command::RenderbufferFromBo { renderbuffer: R, buffer: OWN }, BO_B),
        plain(Command::RenderbufferDestroy { renderbuffer: R }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::FramebufferDestroy { framebuffer: F }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
    ];
    // Slice review I1: a BO sibling made a GL-object image's sibling.
    let mut texture_image = gl_image();
    texture_image.extend([
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_A),
        plain(Command::TextureBind { unit: 0, target: tex::TEXTURE_2D, texture: T }),
        plain(Command::TextureFromImage { texture: T, image: IMAGE }),
        plain(Command::ImageRelease { image: IMAGE }),
        plain(Command::TextureBind { unit: 0, target: tex::TEXTURE_2D, texture: T }),
        plain(Command::TextureParam { texture: T, pname: tex::TEXTURE_MIN_FILTER, value: tex::NEAREST }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        plain(sub_image(T)),
        plain(Command::FramebufferCreate { framebuffer: F }),
        plain(attach(fb::TEXTURE, T)),
        plain(Command::FramebufferBind { framebuffer: F }),
    ]);
    let mut renderbuffer_image = gl_image();
    renderbuffer_image.extend([
        plain(Command::RenderbufferCreate { renderbuffer: R }),
        own(Command::RenderbufferFromBo { renderbuffer: R, buffer: OWN }, BO_A),
        plain(Command::FramebufferCreate { framebuffer: F }),
        plain(attach(fb::RENDERBUFFER, R)),
        plain(Command::RenderbufferFromImage { renderbuffer: R, image: IMAGE }),
        plain(Command::FramebufferBind { framebuffer: F }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(attach(fb::RENDERBUFFER, R)),
    ]);
    // OpenGL ES 3.0's further color points: a bind, a clear or a read
    // holds every one, and so do the draw and read buffers' record and a
    // layer attach.
    let at = |point: usize, renderbuffer| {
        Command::FramebufferAttach(FramebufferAttach {
            framebuffer: F,
            attachment: fb::ATTACHMENTS[point],
            kind: fb::RENDERBUFFER,
            name: renderbuffer,
            target: fb::RENDERBUFFER,
            level: 0,
        })
    };
    let clear_one = ClearBuffer {
        buffer: fb::CLEAR_COLOR,
        drawbuffer: 1,
        kind: fb::CLEAR_FLOAT,
        value: [0; 4],
        depth: 0.0,
        stencil: 0,
    };
    let detach_layer =
        FramebufferAttachLayer { framebuffer: F, attachment: fb::ATTACHMENTS[0], texture: 0, level: 0, layer: 0 };
    let colors = vec![
        plain(Command::RenderbufferCreate { renderbuffer: R }),
        own(Command::RenderbufferFromBo { renderbuffer: R, buffer: OWN }, BO_A),
        plain(Command::RenderbufferCreate { renderbuffer: R + 1 }),
        own(Command::RenderbufferFromBo { renderbuffer: R + 1, buffer: OWN }, BO_B),
        plain(Command::FramebufferCreate { framebuffer: F }),
        plain(at(0, R)),
        plain(at(fb::color_point(2), R + 1)),
        plain(Command::FramebufferBind { framebuffer: F }),
        plain(Command::Viewport { x: 0, y: 0, w: 4, h: 4 }),
        plain(Command::FramebufferBuffers { framebuffer: F, draw: 0b101, read: fb::COLOR_ATTACHMENT0 + 2 }),
        plain(Command::ClearBuffer(clear_one)),
        plain(Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: 0x1401, buffer: MEMORY }),
        plain(Command::FramebufferAttachLayer(detach_layer)),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
    ];
    // A blit and an invalidation name their framebuffers, 0 being the
    // bound window, whichever framebuffer is bound.
    let blit = |read, draw| {
        Command::BlitFramebuffer(BlitFramebuffer {
            read,
            draw,
            src: [0, 0, 2, 2],
            dst: [2, 2, 4, 4],
            mask: CLEAR_COLOR_BIT,
            filter: tex::NEAREST,
            resolve: Default::default(),
        })
    };
    let invalidate = |framebuffer| {
        Command::InvalidateFramebuffer(InvalidateFramebuffer { framebuffer, attachments: 1, x: 0, y: 0, w: 4, h: 4 })
    };
    let blits = vec![
        own(Command::SurfaceBo { surface: WINDOW, anchor: OWN, depth_bits: 0, stencil_bits: 0, samples: 0 }, ANCHOR),
        own(Command::SurfaceColor { surface: WINDOW, buffer: OWN }, COLOR),
        plain(Command::SurfaceBind { surface: WINDOW }),
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_A),
        plain(Command::FramebufferCreate { framebuffer: F }),
        plain(attach(fb::TEXTURE, T)),
        plain(blit(F, 0)),
        plain(blit(0, F)),
        plain(blit(F, F)),
        plain(invalidate(0)),
        plain(invalidate(F)),
        plain(Command::RenderbufferCreate { renderbuffer: R }),
        own(Command::RenderbufferFromBo { renderbuffer: R, buffer: OWN }, BO_B),
        plain(attach(fb::RENDERBUFFER, R)),
        plain(blit(F, 0)),
        plain(Command::RenderbufferStorageMultisample(RenderbufferStorageMultisample {
            renderbuffer: R,
            samples: 4,
            internalformat: GL_RGBA4,
            width: 4,
            height: 4,
        })),
        plain(blit(F, 0)),
        plain(invalidate(F)),
    ];
    // A uniform block's buffer is a kgpu buffer, never a BO: its binding
    // lists nothing, and the draw it serves lists the sampled sibling only.
    let uniform_buffers = vec![
        plain(Command::BufferCreate { buffer: 9 }),
        plain(Command::BufferData {
            buffer: 9,
            size: 512,
            usage: kgpu_stream::buf::STATIC_DRAW,
            src: kgpu_stream::buf::NO_SOURCE,
            target: kgpu_stream::buf::ARRAY_BUFFER,
            src_offset: 0,
        }),
        plain(Command::UniformBufferBind { index: 0, buffer: 9, offset: 0, size: 16 }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
        plain(Command::TextureCreate { texture: T, target: tex::TEXTURE_2D }),
        own(Command::TextureFromBo { texture: T, buffer: OWN }, BO_A),
        plain(Command::TextureBind { unit: 3, target: tex::TEXTURE_2D, texture: T }),
        plain(Command::UniformBufferBind { index: 23, buffer: 9, offset: 256, size: 256 }),
        plain(Command::Draw { mode: 4, first: 0, count: 3 }),
    ];
    // A multisampled window's resolve writes its color BO, before a read
    // and before the detach a swap ends with.
    let multisampled = vec![
        own(Command::SurfaceBo { surface: WINDOW, anchor: OWN, depth_bits: 24, stencil_bits: 8, samples: 4 }, ANCHOR),
        own(Command::SurfaceColor { surface: WINDOW, buffer: OWN }, COLOR),
        plain(Command::SurfaceBind { surface: WINDOW }),
        plain(Command::Viewport { x: 0, y: 0, w: 4, h: 4 }),
        plain(Command::Clear { mask: CLEAR_COLOR_BIT }),
        plain(Command::SurfaceResolve { surface: WINDOW }),
        plain(Command::ReadPixels { x: 0, y: 0, w: 2, h: 2, type_: 0x1401, buffer: MEMORY }),
        plain(Command::SurfaceResolve { surface: WINDOW }),
        plain(Command::SurfaceColor { surface: WINDOW, buffer: kgpu_stream::SURFACE_COLOR_NONE }),
    ];
    vec![
        ("window", window),
        ("multisampled window", multisampled),
        ("uniform buffers", uniform_buffers),
        ("blits and invalidations", blits),
        ("color attachments 1 to 3", colors),
        ("sampled sibling", sampled),
        ("framebuffer siblings", framebuffer),
        ("texture made a GL image sibling", texture_image),
        ("renderbuffer made a GL image sibling", renderbuffer_image),
    ]
}

/// The BO entries the driver lists for `step`, in table order: its own
/// BO first (`CommandBuffer::record_bo`), each BO once with the union of
/// the accesses `Listing::apply` gives it.
fn entries(listing: &mut Listing, step: Step) -> Vec<(u32, u32)> {
    let Step(command, own) = step;
    let touched = listing.apply(&command, own.map(|bo| (FD, bo)));
    let mut out: Vec<(u32, u32)> = own.map(|bo| (bo, 0)).into_iter().collect();
    for ((fd, handle), access) in touched {
        assert_eq!(fd, FD);
        match out.iter_mut().find(|(bo, _)| *bo == handle) {
            Some(entry) => entry.1 |= access,
            None => out.push((handle, access)),
        }
    }
    out
}

fn stream(command: &Command) -> Vec<u8> {
    let mut bytes = vec![0u8; 4096];
    let mut e = Encoder::new(&mut bytes, CONTEXT);
    e.command(command).unwrap();
    let n = e.finish().unwrap();
    bytes.truncate(n);
    bytes
}

fn record(kind: SubmissionKind, seqno: u64, stream: &[Extent], buffers: &[BufferSpec<'_>], payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 4096];
    let n = encode_submission(&mut out, &SubmissionHeader { kind, context: CONTEXT, seqno }, stream, buffers, payload)
        .unwrap();
    out.truncate(n);
    out
}

/// The executor's answer to `record`: `Err` with the errno it lost the
/// context with, else `Ok`.
fn answer(exec: &mut Executor<RecordingBackend>, record: &[u8], stream: &[u8]) -> Result<(), i32> {
    let done = match exec.handle_record(record, stream) {
        Some(done) => done,
        None => {
            exec.flush();
            let mut out = exec.poll(usize::MAX);
            assert_eq!(out.len(), 1, "{out:?}");
            out.pop().unwrap()
        }
    };
    match done.kind {
        CompletionKind::ContextLost => Err(done.status),
        _ => Ok(()),
    }
}

/// An executor with context `CONTEXT` and the four 4x4 BOs.
pub(super) fn executor() -> Executor<RecordingBackend> {
    let mut exec = Executor::new(RecordingBackend::new());
    answer(&mut exec, &record(SubmissionKind::ContextCreate, 0, &[], &[], &[]), &[]).unwrap();
    for bo in [ANCHOR, COLOR, BO_A, BO_B] {
        let payload = BoCreatePayload { bo, width: 4, height: 4, fourcc: ARGB8888 }.encode();
        let mut out = vec![0u8; 64];
        let n = encode_submission(
            &mut out,
            &SubmissionHeader { kind: SubmissionKind::BoCreate, context: 0, seqno: 0 },
            &[],
            &[],
            &payload,
        )
        .unwrap();
        out.truncate(n);
        answer(&mut exec, &out, &[]).unwrap();
    }
    // A program in use and a bound plain surface, so draws and clears
    // have what the executor needs beyond the BO rules (the plain surface
    // has no BO, so neither side lists one for it).
    // It captures `_kv`, so a capture may draw with it as well.
    let len = kgpu_stream::prog::interface_len(&[(0, "_kpos")], &[], &["_kv"], &[]).unwrap();
    let guest = &mut exec.backend_mut().guest;
    guest.resize(0x400 + len, 0);
    guest[0x100..0x108].copy_from_slice(b"vertex!!");
    guest[0x200..0x206].copy_from_slice(b"frag!!");
    kgpu_stream::prog::write_interface(&mut guest[0x400..0x400 + len], &[(0, "_kpos")], &[], &["_kv"], &[]);
    let mut bytes = vec![0u8; 4096];
    let mut e = Encoder::new(&mut bytes, CONTEXT);
    for command in [
        Command::SurfaceCreate { surface: PLAIN, width: 4, height: 4, depth_bits: 0, stencil_bits: 0, format: kgpu_stream::SURFACE_RGBA8 },
        Command::SurfaceBind { surface: PLAIN },
        Command::ProgramCreate(kgpu_stream::ProgramCreate {
            program: 1,
            vertex: 0,
            fragment: 1,
            interface: 2,
            attributes: 1,
            uniforms: 0,
            varyings: 1,
            mode: kgpu_stream::prog::INTERLEAVED_ATTRIBS,
            blocks: 0,
        }),
        Command::ProgramUse { program: 1 },
    ] {
        e.command(&command).unwrap();
    }
    let n = e.finish().unwrap();
    bytes.truncate(n);
    let sources = [
        [Extent { offset: 0x100, len: 8, pad: 0 }],
        [Extent { offset: 0x200, len: 6, pad: 0 }],
        [Extent { offset: 0x400, len: len as u32, pad: 0 }],
    ];
    let specs: Vec<BufferSpec<'_>> = sources.iter().map(|e| BufferSpec { access: READ, bo: 0, extents: e }).collect();
    let stream_extent = [Extent { offset: 0x1000, len: bytes.len() as u32, pad: 0 }];
    answer(&mut exec, &record(SubmissionKind::Submit, SETUP_SEQNO, &stream_extent, &specs, &[]), &bytes).unwrap();
    exec
}

/// Submits `command` alone with the memory entry and BO entries `bos`.
pub(super) fn submit(exec: &mut Executor<RecordingBackend>, seqno: u64, command: &Command, bos: &[(u32, u32)]) -> Result<(), i32> {
    let s = stream(command);
    let memory = [Extent { offset: 0x10_0000, len: 4096, pad: 0 }];
    let mut specs = vec![BufferSpec { access: READ | WRITE, bo: 0, extents: &memory }];
    specs.extend(bos.iter().map(|&(bo, access)| BufferSpec { access: access | KGPU_ACCESS_BO, bo, extents: &[] }));
    let stream_extent = [Extent { offset: 0x1000, len: s.len() as u32, pad: 0 }];
    answer(exec, &record(SubmissionKind::Submit, seqno, &stream_extent, &specs, &[]), &s)
}

/// The tables a `mutation` of `bos` gives: each entry dropped, and each
/// WRITE entry lowered to READ.
fn mutations(bos: &[(u32, u32)]) -> Vec<(String, Vec<(u32, u32)>)> {
    let mut out = Vec::new();
    for (i, &(bo, access)) in bos.iter().enumerate() {
        let mut dropped = bos.to_vec();
        dropped.remove(i);
        out.push((std::format!("BO {bo} dropped"), dropped));
        if access & WRITE != 0 {
            let mut lowered = bos.to_vec();
            lowered[i].1 = READ;
            out.push((std::format!("BO {bo} lowered to READ"), lowered));
        }
    }
    out
}

#[test]
fn the_listing_agrees_with_the_executor_command_by_command() {
    for (name, steps) in sequences() {
        let mut exec = executor();
        let mut listing = Listing::new();
        for (at, &step) in steps.iter().enumerate() {
            let bos = entries(&mut listing, step);
            let command = step.0;
            // Each entry is needed: a fresh executor brought to the same
            // state refuses the command without it.
            for (why, table) in mutations(&bos) {
                let mut probe = executor();
                let mut replay = Listing::new();
                for (seqno, &earlier) in steps[..at].iter().enumerate() {
                    let earlier_bos = entries(&mut replay, earlier);
                    submit(&mut probe, SETUP_SEQNO + seqno as u64 + 1, &earlier.0, &earlier_bos).unwrap();
                }
                assert!(
                    submit(&mut probe, SETUP_SEQNO + at as u64 + 1, &command, &table).is_err(),
                    "{name}, step {at} {command:?}: the listing names {bos:?}, but the executor takes it with {why}"
                );
            }
            // And together they are enough.
            assert_eq!(
                submit(&mut exec, SETUP_SEQNO + at as u64 + 1, &command, &bos),
                Ok(()),
                "{name}, step {at} {command:?}: the executor refuses the listing {bos:?}"
            );
        }
    }
}
