//! The executor's presenter (Rust GPU slice 5 Task 8b, rulings G2 and
//! G13): what a vblank shows of the device CRTC, and when it draws.
//!
//! Ownership: the display records (`Executor::display_record`, Task 8a)
//! decide the CRTC state; this module decides when a frame is composed and
//! what it is made of, and the backend only performs the uploads and the
//! draw. Rust decides the policy (the "Rust decides" constraint): when to
//! redraw, the scanout conversion (`crate::scanout`), the gamma and the
//! cursor composition.
//!
//! WHY redraw only on change: a frame costs a draw, a
//! `transferToImageBitmap` and two `postMessage` hops (Open decision 3), so
//! a still kgpu scanout presents once, as a page flip to the same image
//! changes nothing on screen. A change is a new scanout, cursor or gamma
//! record, a different display size, or a run that wrote the BO the plane
//! or the cursor shows (`run_write_bos`). A CPU plane or cursor counts as
//! changed every vblank: its bytes are guest memory that changes without
//! any record, which is why the kernel worker's presenter also reads the
//! whole plane at every vblank.
//!
//! WHY one device run (G4, review I1): every context run before it has
//! ended with its check, so nothing a refused call taints reaches the
//! frame, and a refusal inside the presenter's own calls faults the
//! device, never a context.
//!
//! Backpressure (G2, review focus 4): the shell says whether the sink has
//! acknowledged the last frame. If not, nothing is drawn and the change is
//! kept for a later vblank, so frames are skipped rather than queued and
//! vblanks go on.

use crate::backend::{Backend, CursorImage, Present, PresentCursor, PresentSource, letterbox};
use crate::scanout::ScanoutDecode;
use crate::{Executor, Scanout};
use alloc::vec::Vec;
use wasm_posix_shared::kgpu::Extent;

/// What the presenter remembers between vblanks.
#[derive(Debug, Default)]
pub(crate) struct Presenter {
    /// Something on screen changed since the last frame was drawn.
    pub(crate) dirty: bool,
    /// The gamma LUT changed since it was last uploaded.
    pub(crate) gamma_dirty: bool,
    /// The display size the last frame was drawn at.
    pub(crate) display: [u32; 2],
    /// Frames drawn, for tests.
    pub(crate) frames: u64,
}

impl<B: Backend> Executor<B> {
    /// A context run that wrote BOs ended: if one is what the plane or the
    /// cursor shows, the screen changed.
    pub(crate) fn note_display_writes(&mut self, written: &[u32]) {
        let shows = |image: &Option<Scanout>| matches!(image, Some(Scanout::Kgpu(bo)) if written.contains(bo));
        let cursor = self.display.cursor.as_ref().map(|c| c.image.clone());
        if shows(&self.display.scanout) || shows(&cursor) {
            self.presenter.dirty = true;
        }
    }

    /// Compose a frame at this vblank if anything changed and the sink is
    /// ready for one: one device run of the uploads and the present. A
    /// present the backend refuses faults the device (I1).
    pub(crate) fn present_frame(&mut self, display: [u32; 2], sink_ready: bool) {
        let cpu = |image: Option<&Scanout>| matches!(image, Some(Scanout::Cpu { extents, .. }) if !extents.is_empty());
        if cpu(self.display.scanout.as_ref()) || cpu(self.display.cursor.as_ref().map(|c| &c.image)) {
            self.presenter.dirty = true;
        }
        let mode = self.display.mode;
        let display = if display[0] != 0 && display[1] != 0 {
            display
        } else if mode[0] != 0 && mode[1] != 0 {
            mode
        } else {
            [1, 1]
        };
        if display != self.presenter.display {
            self.presenter.dirty = true;
        }
        if !self.presenter.dirty || !sink_ready || self.device_fault {
            return;
        }
        let src = self.display.src;
        let (source, frame_src) = match &self.display.scanout {
            None => (PresentSource::Black, [0; 4]),
            Some(Scanout::Kgpu(bo)) => (PresentSource::Kgpu(*bo), src),
            Some(Scanout::Cpu { fourcc, extents, .. }) => match ScanoutDecode::from_fourcc(*fourcc) {
                Some(decode) if !extents.is_empty() && src[2] != 0 && src[3] != 0 => {
                    (PresentSource::Cpu(decode), [0, 0, src[2], src[3]])
                }
                // No storage the worker can read, or a format the kernel
                // never sends: black, as the kernel documents.
                _ => (PresentSource::Black, [0; 4]),
            },
        };
        let cursor = self.display.cursor.as_ref().and_then(|c| {
            let image = match &c.image {
                Scanout::Kgpu(bo) => CursorImage::Kgpu(*bo),
                Scanout::Cpu { extents, .. } if !extents.is_empty() => CursorImage::Cpu,
                Scanout::Cpu { .. } => return None,
            };
            (c.width != 0 && c.height != 0).then_some(PresentCursor { image, x: c.x, y: c.y, w: c.width, h: c.height })
        });
        let viewport = letterbox(if mode[0] != 0 && mode[1] != 0 { mode } else { display }, display);
        let present = Present { source, src: frame_src, mode, cursor, gamma: self.display.gamma.is_some(), display, viewport };
        self.issued();
        let drawn = self.device_run(|exec| -> Result<bool, i32> {
            if exec.capturing {
                // The planes this vblank uploads, as a replay must find
                // them (slice 7 J8): read now, at the upload.
                let mut reads: Vec<Extent> = Vec::new();
                if let (Some(PresentCursor { image: CursorImage::Cpu, .. }), Some(c)) = (present.cursor, exec.display.cursor.as_ref())
                    && let Scanout::Cpu { extents, .. } = &c.image
                {
                    reads.extend_from_slice(extents);
                }
                if let (PresentSource::Cpu(_), Some(Scanout::Cpu { extents, .. })) = (present.source, exec.display.scanout.as_ref()) {
                    reads.extend_from_slice(extents);
                }
                reads.iter().for_each(|e| exec.capture_data(e));
            }
            if exec.presenter.gamma_dirty {
                exec.backend.gamma_upload(exec.display.gamma.as_deref())?;
            }
            if let Some(Cursor { image: Scanout::Cpu { extents, .. }, width, height, .. }) = exec.display.cursor.as_ref()
                .map(|c| Cursor { image: &c.image, width: c.width, height: c.height })
            {
                if matches!(present.cursor, Some(PresentCursor { image: CursorImage::Cpu, .. })) {
                    exec.backend.cursor_upload(extents, width, height)?;
                }
            }
            if let (PresentSource::Cpu(decode), Some(Scanout::Cpu { pitch, offset, extents, .. })) =
                (present.source, exec.display.scanout.as_ref())
            {
                exec.backend.scanout_upload(extents, decode, src, *pitch, *offset)?;
            }
            exec.backend.present(&present)
        });
        match drawn {
            Ok(drew) => {
                self.presenter.dirty = false;
                self.presenter.gamma_dirty = false;
                self.presenter.display = display;
                if drew {
                    self.presenter.frames += 1;
                }
            }
            Err(status) => {
                self.backend.diag(&alloc::format!("kgpu: the presenter's device work failed: {status}"));
                self.device_fault = true;
            }
        }
    }
}

/// A borrowed view of the cursor for the upload match.
struct Cursor<'a> {
    image: &'a Scanout,
    width: u32,
    height: u32,
}
