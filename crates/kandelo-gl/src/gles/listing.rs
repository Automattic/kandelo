//! Which kgpu BOs each queued command touches, and how (ruling F19).
//!
//! Ownership: one `Listing` per command buffer mirrors the executor's BO
//! model of its context (`crates/gpu-executor` `apply_bo`): the window
//! surfaces' anchor and color BOs, the EGLImage siblings among its textures
//! and renderbuffers, what each framebuffer object has attached, which
//! framebuffer and surface are bound, and each unit's 2D texture. It is
//! updated from the commands themselves, in stream order, so it names
//! executor objects, never GL ones. `listing_tests` feeds the same
//! command sequences to this model and to the executor's planning and
//! checks they agree command by command, so a stream version that
//! teaches the executor a command cannot leave this mirror behind.
//!
//! WHY list per command: a submission names the BOs it uses in its buffer
//! table, and the kernel turns each entry into an implicit fence: a WRITE
//! entry waits for every reader and writer of the BO, a READ entry only
//! for its writer. Listing every live sibling READ and WRITE in every
//! submission made a compositor that samples a client's buffer wait for
//! every other reader of it, and the client wait for the compositor. So
//! each command lists only what the executor checks for it, with the
//! access it needs: READ to sample or copy from a BO, WRITE for any
//! render, clear or upload target. Two rules follow the executor exactly
//! (Task 8a review M2):
//! - any bind of a framebuffer object whose color is a sibling, and any
//!   attach of a sibling, is a WRITE, even when the framebuffer is bound
//!   only to be read or copied from, since a refused bind leaves GL
//!   rendering into it (Task 7 review I3);
//! - a window's color BO is a WRITE of every bind of the window, so the
//!   swap detaches the frame it hands over (`SURFACE_COLOR_NONE`) before
//!   any later bind could name it.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use kgpu_stream::{Command, SURFACE_COLOR_NONE, fb, tex};

/// A kgpu BO as the driver names it: (DRM fd, GEM handle).
pub type Bo = (i32, u32);

/// The access a command needs of a BO (`KGPU_ACCESS_READ`/`_WRITE`).
pub const READ: u32 = crate::kgpu::KGPU_ACCESS_READ;
pub const WRITE: u32 = crate::kgpu::KGPU_ACCESS_WRITE;

/// The texture units the executor samples.
const UNITS: usize = 32;

#[derive(Default)]
pub struct Listing {
    /// Window surfaces: name -> (anchor, color).
    windows: BTreeMap<u32, (Bo, Option<Bo>)>,
    bound_surface: u32,
    /// Siblings: executor texture and renderbuffer names -> BO.
    textures: BTreeMap<u32, Bo>,
    renderbuffers: BTreeMap<u32, Bo>,
    /// Framebuffer objects: name -> (kind, name) at each attachment point
    /// (`fb::ATTACHMENTS` order).
    framebuffers: BTreeMap<u32, [Option<(u32, u32)>; fb::ATTACHMENTS.len()]>,
    bound_framebuffer: u32,
    /// Each unit's 2D texture.
    units: [u32; UNITS],
}

impl Listing {
    pub fn new() -> Self {
        Self::default()
    }

    fn sibling(&self, kind: u32, name: u32) -> Option<Bo> {
        match kind {
            fb::TEXTURE => self.textures.get(&name).copied(),
            fb::RENDERBUFFER => self.renderbuffers.get(&name).copied(),
            _ => None,
        }
    }

    /// The siblings at framebuffer object `framebuffer`'s color points,
    /// in color attachment order: the executor holds every one through
    /// a bind, whichever the draw buffers select.
    fn framebuffer_colors(&self, framebuffer: u32) -> Vec<Bo> {
        let Some(points) = self.framebuffers.get(&framebuffer) else { return Vec::new() };
        (0..fb::COLOR_ATTACHMENTS)
            .filter_map(|i| points[fb::color_point(i)].and_then(|(kind, name)| self.sibling(kind, name)))
            .collect()
    }

    /// The draw target's color BOs and, for a window, its anchor.
    fn target(&self) -> (Vec<Bo>, Option<Bo>) {
        self.named_target(self.bound_framebuffer)
    }

    /// `target` of framebuffer object `framebuffer`, or of the bound
    /// surface for 0, whatever is bound.
    fn named_target(&self, framebuffer: u32) -> (Vec<Bo>, Option<Bo>) {
        if framebuffer != 0 {
            return (self.framebuffer_colors(framebuffer), None);
        }
        match self.windows.get(&self.bound_surface) {
            Some(&(anchor, color)) => (color.into_iter().collect(), Some(anchor)),
            None => (Vec::new(), None),
        }
    }

    /// Whether (`kind`, `name`) is attached to any framebuffer object.
    fn attached(&self, kind: u32, name: u32) -> bool {
        self.framebuffers.values().any(|points| points.contains(&Some((kind, name))))
    }

    fn detach_everywhere(&mut self, kind: u32, name: u32) {
        for points in self.framebuffers.values_mut() {
            for point in points.iter_mut().filter(|p| **p == Some((kind, name))) {
                *point = None;
            }
        }
    }

    /// Applies `command`'s effect on the model and answers the BOs it
    /// touches with the access each needs, in the order the executor
    /// checks them. `bo` is the BO the command's own buffer index names
    /// (`SurfaceBo`, `SurfaceColor`, `TextureFromBo`, `RenderbufferFromBo`).
    pub fn apply(&mut self, command: &Command, bo: Option<Bo>) -> Vec<(Bo, u32)> {
        let mut out = Vec::new();
        let target = |l: &Self, out: &mut Vec<(Bo, u32)>, color_access: u32| {
            let (colors, anchor) = l.target();
            if let Some(anchor) = anchor {
                out.push((anchor, READ));
            }
            for color in colors {
                out.push((color, color_access));
            }
        };
        match *command {
            Command::SurfaceBo { surface, .. } => {
                let anchor = bo.expect("a SurfaceBo names its anchor");
                self.windows.insert(surface, (anchor, None));
                out.push((anchor, READ));
            }
            Command::SurfaceColor { surface, buffer } => {
                let color = if buffer == SURFACE_COLOR_NONE { None } else { bo };
                if let Some(window) = self.windows.get_mut(&surface) {
                    window.1 = color;
                }
                if let Some(color) = color {
                    out.push((color, WRITE));
                }
            }
            // A multisampled window's resolve writes its color BO.
            Command::SurfaceResolve { surface } => {
                if let Some(&(_, Some(color))) = self.windows.get(&surface) {
                    out.push((color, WRITE));
                }
            }
            Command::SurfaceDestroy { surface } => {
                self.windows.remove(&surface);
                if self.bound_surface == surface {
                    self.bound_surface = 0;
                }
            }
            Command::SurfaceBind { surface } => {
                self.bound_surface = surface;
                if let Some(&(anchor, color)) = self.windows.get(&surface) {
                    out.push((anchor, READ));
                    if let Some(color) = color {
                        out.push((color, WRITE));
                    }
                }
            }
            Command::FramebufferCreate { framebuffer } => {
                self.framebuffers.insert(framebuffer, [None; fb::ATTACHMENTS.len()]);
            }
            Command::FramebufferDestroy { framebuffer } => {
                self.framebuffers.remove(&framebuffer);
                if self.bound_framebuffer == framebuffer {
                    self.bound_framebuffer = 0;
                }
            }
            Command::FramebufferBind { framebuffer } => {
                self.bound_framebuffer = framebuffer;
                // Any bind of a sibling-backed target is a write (module
                // docs), even to be read from.
                target(self, &mut out, WRITE);
            }
            Command::FramebufferAttach(a) => {
                let attached = (a.kind != 0).then_some((a.kind, a.name));
                if let (Some(points), Some(i)) =
                    (self.framebuffers.get_mut(&a.framebuffer), fb::ATTACHMENTS.iter().position(|&p| p == a.attachment))
                {
                    points[i] = attached;
                }
                if let Some(sibling) = self.sibling(a.kind, a.name) {
                    out.push((sibling, WRITE));
                }
                for color in self.framebuffer_colors(a.framebuffer) {
                    out.push((color, WRITE));
                }
            }
            // A 3D or 2D array texture is never a sibling, but the bind the
            // attach makes holds the framebuffer's other color points, as
            // setting its draw and read buffers does.
            Command::FramebufferAttachLayer(a) => {
                let attached = (a.texture != 0).then_some((fb::TEXTURE, a.texture));
                let i = fb::attachment_index(a.attachment);
                if let (Some(points), Some(i)) = (self.framebuffers.get_mut(&a.framebuffer), i) {
                    points[i] = attached;
                }
                for color in self.framebuffer_colors(a.framebuffer) {
                    out.push((color, WRITE));
                }
            }
            Command::FramebufferBuffers { framebuffer, .. } => {
                for color in self.framebuffer_colors(framebuffer) {
                    out.push((color, WRITE));
                }
            }
            Command::TextureFromBo { texture, .. } => {
                let bo = bo.expect("a TextureFromBo names its BO");
                self.textures.insert(texture, bo);
                // Attached somewhere, it is attached again with the BO's
                // storage: a write (the executor's reattach).
                out.push((bo, if self.attached(fb::TEXTURE, texture) { READ | WRITE } else { READ }));
            }
            Command::RenderbufferFromBo { renderbuffer, .. } => {
                let bo = bo.expect("a RenderbufferFromBo names its BO");
                self.renderbuffers.insert(renderbuffer, bo);
                out.push((bo, if self.attached(fb::RENDERBUFFER, renderbuffer) { READ | WRITE } else { READ }));
            }
            // Re-specifying a sibling ends the relation, as making it a
            // GL-object image's sibling does (stream version 19): the
            // executor drops the BO for both (`apply_bo`), and the driver
            // may close the handle once the queue is empty, so no later
            // command may list it.
            Command::TextureImage(kgpu_stream::TextureImage { texture, .. })
            | Command::TexImage(kgpu_stream::TexImage { texture, .. })
            | Command::TexStorage(kgpu_stream::TexStorage { texture, .. })
            | Command::TextureFromImage { texture, .. } => {
                self.textures.remove(&texture);
            }
            Command::RenderbufferFromImage { renderbuffer, .. } => {
                self.renderbuffers.remove(&renderbuffer);
            }
            Command::TextureCopy(kgpu_stream::TextureCopy { texture, .. }) => {
                target(self, &mut out, READ);
                self.textures.remove(&texture);
            }
            Command::TextureDestroy { texture } => {
                self.textures.remove(&texture);
                self.detach_everywhere(fb::TEXTURE, texture);
                for unit in self.units.iter_mut().filter(|t| **t == texture) {
                    *unit = 0;
                }
            }
            Command::RenderbufferStorage { renderbuffer, .. }
            | Command::RenderbufferStorageMultisample(kgpu_stream::RenderbufferStorageMultisample {
                renderbuffer, ..
            }) => {
                self.renderbuffers.remove(&renderbuffer);
            }
            Command::RenderbufferDestroy { renderbuffer } => {
                self.renderbuffers.remove(&renderbuffer);
                self.detach_everywhere(fb::RENDERBUFFER, renderbuffer);
            }
            Command::TextureSubImage(kgpu_stream::TextureSubImage { texture, .. })
            | Command::TexSubImage(kgpu_stream::TexSubImage { texture, .. })
            | Command::TexSubImageFromBuffer(kgpu_stream::TexSubImageFromBuffer { texture, .. }) => {
                if let Some(bo) = self.textures.get(&texture) {
                    out.push((*bo, WRITE));
                }
            }
            Command::TextureCopySub(t) => {
                target(self, &mut out, READ);
                if let Some(bo) = self.textures.get(&t.texture) {
                    out.push((*bo, WRITE));
                }
            }
            // A 3D or 2D array texture is never a BO's sibling, so a copy
            // into one of its layers only reads the target.
            Command::TexCopySub(_) => target(self, &mut out, READ),
            Command::TextureParam { texture, .. } => {
                if let Some(bo) = self.textures.get(&texture) {
                    out.push((*bo, READ));
                }
            }
            Command::TextureBind { unit, target: bound, texture } => {
                if bound == tex::TEXTURE_2D && (unit as usize) < UNITS {
                    self.units[unit as usize] = texture;
                    if let Some(bo) = self.textures.get(&texture) {
                        out.push((*bo, READ));
                    }
                }
            }
            // A black texture is no BO's: the unit then samples none.
            Command::TextureBindBlack { unit, target: bound, .. } => {
                if bound == tex::TEXTURE_2D && (unit as usize) < UNITS {
                    self.units[unit as usize] = 0;
                }
            }
            Command::Clear { .. } | Command::ClearBuffer(_) => target(self, &mut out, WRITE),
            Command::Draw { .. }
            | Command::DrawIndexed { .. }
            | Command::DrawInstanced { .. }
            | Command::DrawIndexedInstanced { .. }
            // A capture also writes buffers, which are never a BO's: its
            // BOs are a draw's, as the executor lists them.
            | Command::FeedbackDraw(_) => {
                target(self, &mut out, WRITE);
                for &texture in &self.units {
                    if let Some(bo) = self.textures.get(&texture) {
                        out.push((*bo, READ));
                    }
                }
            }
            Command::ReadPixels { .. } | Command::ReadPixelsToBuffer(_) => target(self, &mut out, READ),
            // Every color BO of the read side is read and every one of the
            // draw side written, whatever the buffers select; a BO on both
            // sides is listed once, for writing.
            Command::BlitFramebuffer(b) => {
                let (reads, read_anchor) = self.named_target(b.read);
                let (writes, draw_anchor) = self.named_target(b.draw);
                for bo in reads.into_iter().chain(read_anchor).chain(draw_anchor) {
                    if !writes.contains(&bo) {
                        out.push((bo, READ));
                    }
                }
                out.extend(writes.into_iter().map(|bo| (bo, WRITE)));
            }
            // Invalidating makes the contents undefined: a write.
            Command::InvalidateFramebuffer(i) => {
                let (colors, anchor) = self.named_target(i.framebuffer);
                out.extend(anchor.map(|bo| (bo, READ)));
                out.extend(colors.into_iter().map(|bo| (bo, WRITE)));
            }
            _ => {}
        }
        out
    }
}
