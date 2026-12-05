// KMS display records in the kgpu ring (Rust GPU slice 5 Task 8a, rulings
// G1, G6 and G8): on a kgpu display machine the commit engine queues
// `DisplayOp`s where it otherwise calls the `host_kms_*` imports, flips
// latch at the vblank that reports their record applied, scanouts hold
// their BOs until a replacement has been applied (review focus 5), and
// while the device is down timer vblanks complete every commit (review
// focus 3, M6).
//
// Included inside `bo_tests` (`mod display_tests`), for its fixture and
// helpers; the KMS side runs through the `syscalls` tests' mock host,
// which records every `host_kms_*` call.

use super::*;
use crate::dri::kms;
use crate::syscalls::tests::{MockHostIO, kms_ioctl, kms_master_card0, kms_modeset};
use wasm_posix_shared::kgpu::{DisplayOp, ScanoutSource};

/// The display machine, its kgpu fixture, and a KMS master on card0 of the
/// fixture's process through a host that records the KMS imports.
struct Display<H: HostIO> {
    f: Fixture<H>,
    m: MockHostIO,
    card: i32,
}

fn machine() -> (Locked, Display<impl HostIO>) {
    let locked = display();
    let mut f = grouped();
    // The fixture admits its process to a group; a grouped image's memory
    // also has the group's linear layout, which is what the DRM ioctls and
    // `mmap` read to tell a grouped process (`refuse_ordinary_dumb`).
    const P: usize = crate::memory::linear::PAGE;
    f.table.get_mut(f.pid).unwrap().memory.install_group_linear_layout(crate::memory::linear::InitialLayout {
        initial_pages: 4, maximum_pages: 16, brk_base: 3 * P, mmap_base: 4 * P, brk_limit: 16 * P,
        control_start: 0, control_end: 3 * P,
    }).unwrap();
    let mut m = MockHostIO::new();
    m.cursor_supported = true;
    let card = kms_master_card0(f.table.get_mut(f.pid).unwrap(), &mut m);
    (locked, Display { f, m, card })
}

impl<H: HostIO> Display<H> {
    fn proc(&mut self) -> &mut Process {
        self.f.table.get_mut(self.f.pid).unwrap()
    }

    fn kms<T: Copy>(&mut self, request: u32, value: T) -> Result<T, Errno> {
        let card = self.card;
        let pid = self.f.pid;
        let proc = self.f.table.get_mut(pid).unwrap();
        kms_ioctl(proc, &mut self.m, card, request, value)
    }

    /// A `width` x `height` kgpu BO on card0 and a framebuffer of it:
    /// (fb, GEM handle, BO).
    fn gpu_fb(&mut self, width: u32, height: u32) -> (u32, u32, BoId) {
        let created = self.kms(DRM_IOCTL_WPK_CREATE_GPU_BO,
            WpkDrmGpuBoCreate { width, height, format: DRM_FORMAT_XRGB8888, usage: 5 }).unwrap();
        let mut request = WpkDrmModeFbCmd2 { width, height, pixel_format: DRM_FORMAT_XRGB8888, ..Default::default() };
        request.handles[0] = created.format;
        request.pitches[0] = created.usage;
        let fb = self.kms(DRM_IOCTL_MODE_ADDFB2, request).unwrap().fb_id;
        let card = self.card;
        let proc = self.proc();
        let index = proc.fd_table.get(card).unwrap().ofd_ref.0;
        let bo = *proc.ofd_table.get(index).unwrap().dri().unwrap().gem.borrow().handles.get(&created.format).unwrap();
        (fb, created.format, bo)
    }

    fn modeset(&mut self, fb: u32) {
        let request = kms_modeset(&mut self.m, fb);
        self.kms(DRM_IOCTL_MODE_SETCRTC, request).unwrap();
    }

    fn flip(&mut self, fb: u32) -> Result<(), Errno> {
        self.kms(DRM_IOCTL_MODE_PAGE_FLIP, WpkDrmModeCrtcPageFlip {
            crtc_id: kms::CRTC_ID, fb_id: fb, flags: DRM_MODE_PAGE_FLIP_EVENT, reserved: 0, user_data: 0x77,
        }).map(drop)
    }

    /// The device's next entry, then every record it queued: (seqno,
    /// payload, buffers as (access, bo)) of each display record, in ring
    /// order, with other kinds as seqno 0 and no payload.
    fn ring(&mut self) -> Vec<(SubmissionKind, u64, Option<DisplayOp>, Vec<(u32, u32)>)> {
        self.f.table.kgpu_settle(&self.f.host);
        let bytes = self.f.drain();
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let view = decode_submission(&bytes[at..]).unwrap();
            let buffers = (0..view.buffer_count()).map(|i| view.buffer(i).map(|b| (b.access, b.bo)).unwrap()).collect();
            let op = (view.header.kind == SubmissionKind::Display).then(|| DisplayOp::decode(view.payload()).unwrap());
            out.push((view.header.kind, view.header.seqno, op, buffers));
            at += view.encoded_len;
        }
        out
    }

    /// The display records `ring` takes, without the vblank clock's
    /// (`DisplayOp::Clock`, which `vblank_clock_follows_crtc_and_pending_commits`
    /// pins).
    fn displays(&mut self) -> Vec<(u64, DisplayOp, Vec<(u32, u32)>)> {
        self.ring().into_iter()
            .filter_map(|(_, seqno, op, buffers)| op.map(|op| (seqno, op, buffers)))
            .filter(|(_, op, _)| !matches!(op, DisplayOp::Clock { .. }))
            .collect()
    }

    /// The executor's `Vblank` completion, reporting `applied`.
    fn vblank(&mut self, applied: u64) -> Result<(), Errno> {
        let mut bytes = [0u8; abi::COMPLETION_SIZE];
        encode_completion(&mut bytes, &Completion {
            kind: CompletionKind::Vblank, context: kms::CRTC_ID, seqno: applied, status: 0, aux: 0, time_us: 0,
        }).unwrap();
        let result = self.f.table.kgpu_complete(&mut self.f.host, &bytes);
        self.f.table.kgpu_settle(&self.f.host);
        result
    }

    /// Flip-complete events queued on card0.
    fn flip_events(&mut self) -> usize {
        let card = self.card;
        let proc = self.proc();
        let index = proc.fd_table.get(card).unwrap().ofd_ref.0;
        let kms = proc.ofd_table.get(index).unwrap().kms().unwrap();
        let ring: Vec<u8> = kms.event_ring.iter().copied().collect();
        ring.chunks_exact(32).filter(|e| u32::from_le_bytes(e[0..4].try_into().unwrap()) == DRM_EVENT_FLIP_COMPLETE).count()
    }

    /// No `host_kms_*` presenter call was made (ruling G1, and the Task 8a
    /// brief: no host presenter ever sees a kgpu BO).
    fn assert_no_host_presenter(&self) {
        assert!(self.m.kms_set_fb_calls.is_empty(), "{:?}", self.m.kms_set_fb_calls);
        assert!(self.m.kms_addfb_offsets.is_empty(), "{:?}", self.m.kms_addfb_offsets);
        assert!(self.m.kms_gamma_calls.is_empty());
        assert!(self.m.cursor_calls.is_empty(), "{:?}", self.m.cursor_calls);
    }

    fn refcount(&self, bo: BoId) -> Option<u32> {
        crate::dri::with_registry(|r| r.get(bo).map(|b| b.refcount))
    }
}

fn scanout(buffer: u32) -> DisplayOp {
    DisplayOp::Scanout { crtc: kms::CRTC_ID, source: ScanoutSource::Kgpu { buffer }, src: [0, 0, 640, 480], mode: [640, 480] }
}

const BO_READ: u32 = abi::KGPU_ACCESS_BO | abi::KGPU_ACCESS_READ;

#[test]
fn display_machine_queues_scanout_not_host_import() {
    let (_g, mut d) = machine();
    let (fb, _, bo) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let displays = d.displays();
    assert_eq!(displays, vec![(1, scanout(0), vec![(BO_READ, bo)])], "one scanout record, listing its BO");
    d.flip(fb).unwrap();
    // (Display sequence 2 told the executor to run its clock.)
    assert_eq!(d.displays(), vec![(3, scanout(0), vec![(BO_READ, bo)])]);
    d.assert_no_host_presenter();
}

#[test]
fn flip_record_follows_render_submit_in_ring() {
    // A display record goes into the one outbox after every submission
    // committed before its commit applied (G8): a flip never overtakes
    // the rendering it shows.
    let (_g, mut d) = machine();
    let (fb, handle, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let context = d.f.create();
    d.ring();
    let card = d.card;
    let (result, _) = submit_v2(&mut d.f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, card, handle)]);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    d.flip(fb).unwrap();
    let kinds: Vec<_> = d.ring().into_iter().map(|(kind, ..)| kind).collect();
    assert_eq!(kinds, vec![SubmissionKind::Submit, SubmissionKind::Display]);
}

#[test]
fn flip_completes_at_vblank_applying_its_seq() {
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    d.flip(fb).unwrap();
    let seq = d.displays()[0].0;
    assert!(kms::flip_pending());
    // A vblank that has applied only the modeset's record leaves the flip
    // pending; the one that applies its record completes it.
    let before = crate::dri::vblank_count();
    d.vblank(seq - 1).unwrap();
    assert!(kms::flip_pending());
    assert_eq!(d.flip_events(), 0);
    d.vblank(seq).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
    // Every vblank ticks the counter, as retire_vblank does.
    assert_eq!(crate::dri::vblank_count(), before + 2);
    // A vblank reporting a record never queued is malformed.
    assert_eq!(d.vblank(seq + 1), Err(Errno::EINVAL));
}

#[test]
fn vblank_for_an_undrained_record_is_refused() {
    // A vblank claiming a record the host has not even drained cannot be
    // the executor's: it is malformed.
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.displays();
    d.flip(fb).unwrap();
    d.f.table.kgpu_settle(&d.f.host);
    // Queued, not drained: the host cannot have applied it.
    assert_eq!(d.vblank(display_seq()), Err(Errno::EINVAL));
}

#[test]
fn vblank_behind_backlog_delays_flip() {
    // The GPU worker's vblank reports the highest record it has applied;
    // a flip whose record is still behind its backlog stays pending.
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let modeset = d.displays()[0].0;
    d.flip(fb).unwrap();
    let flip = d.displays()[0].0;
    for _ in 0..3 {
        d.vblank(modeset).unwrap();
        assert!(kms::flip_pending(), "the executor has not applied the flip yet");
    }
    d.vblank(flip).unwrap();
    assert!(!kms::flip_pending());
}

#[test]
fn kgpu_writer_fence_does_not_delay_latch() {
    // A flip of a BO a pending kgpu submission writes: its implicit
    // writer is ring-ordered for display records (G8), so the commit
    // queues its record at once, behind the submission, and the next
    // vblank that applies it completes it, whether or not the GPU has
    // retired the rendering.
    let (_g, mut d) = machine();
    let (fb, handle, bo) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let context = d.f.create();
    d.ring();
    let card = d.card;
    assert_eq!(submit_v2(&mut d.f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, card, handle)]).0, Ok(ParkOutcome::Done(0)));
    assert!(fences_of(bo, false).iter().any(|f| !f.is_signaled()), "the rendering is pending");
    d.flip(fb).unwrap();
    let ring = d.ring();
    let kinds: Vec<_> = ring.iter().map(|r| r.0).collect();
    assert_eq!(kinds[kinds.len() - 2..], [SubmissionKind::Submit, SubmissionKind::Display], "{kinds:?}");
    d.vblank(ring[1].1).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
}

/// `struct drm_mode_atomic` (include/uapi/drm/drm_mode.h).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DrmModeAtomic {
    flags: u32,
    count_objs: u32,
    objs_ptr: u64,
    count_props_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    reserved: u64,
    user_data: u64,
}

impl<H: HostIO> Display<H> {
    /// A nonblocking atomic page flip of the primary plane with `props`,
    /// laid out in the caller's memory as libdrm's `drmModeAtomicCommit`
    /// lays it out (`kms_atomic_tests.rs` does the same through IGT's eyes).
    fn atomic_flip(&mut self, props: &[(u32, u64)]) -> Result<(), Errno> {
        const IOCTL_MODE_ATOMIC: u32 = 0xc038_64bc;
        const ATOMIC_NONBLOCK: u32 = 0x0200;
        const OBJS: usize = 0x8000;
        const COUNTS: usize = 0x8100;
        const PROPS: usize = 0x8200;
        const VALUES: usize = 0x8a00;
        let memory = &mut self.m.proc_memory;
        memory[OBJS..OBJS + 4].copy_from_slice(&kms::PRIMARY_PLANE_ID.to_le_bytes());
        memory[COUNTS..COUNTS + 4].copy_from_slice(&(props.len() as u32).to_le_bytes());
        for (i, &(prop, value)) in props.iter().enumerate() {
            memory[PROPS + i * 4..][..4].copy_from_slice(&prop.to_le_bytes());
            memory[VALUES + i * 8..][..8].copy_from_slice(&value.to_le_bytes());
        }
        self.kms(IOCTL_MODE_ATOMIC, DrmModeAtomic {
            flags: ATOMIC_NONBLOCK | DRM_MODE_PAGE_FLIP_EVENT, count_objs: 1, objs_ptr: OBJS as u64,
            count_props_ptr: COUNTS as u64, props_ptr: PROPS as u64, prop_values_ptr: VALUES as u64,
            reserved: 0, user_data: 0x78,
        }).map(drop)
    }
}

#[test]
fn explicit_sync_commit_waits_for_render_fence() {
    // Rust GPU slice 7 Task 2 (ruling J4; Task 0 correction 2). On every
    // output frame wlroots' render pass makes a native fence after its
    // submission (eglDupNativeFenceFDANDROID, which kandelo-gl serves with
    // KGPU2_OP_FENCE_EXPORT), and the commit names it as the primary
    // plane's IN_FENCE_FD. On a display machine that fence is satisfied
    // by ring order (ruling G8, `atomic::blocks_latch`): the commit queues
    // its scanout record at once, behind the render submission, and the
    // executor applies the record only after it has run that submission.
    // So the flip latches after the rendering it shows, at the vblank that
    // reports the record applied, and never earlier; the commit does not
    // wait for the kernel to see the retirement as well, which would add a
    // completion round trip to every frame. The implicit-fence twin is
    // `kgpu_writer_fence_does_not_delay_latch`.
    let (_g, mut d) = machine();
    let (front, _, _) = d.gpu_fb(640, 480);
    let (back, handle, bo) = d.gpu_fb(640, 480);
    d.modeset(front);
    d.kms(DRM_IOCTL_SET_CLIENT_CAP, WpkDrmSetClientCap { capability: 3, value: 1 }).unwrap();
    let context = d.f.create();
    let applied = d.ring().iter().map(|r| r.1).max().unwrap_or(0);
    let card = d.card;
    let (result, seqno) = submit_v2(&mut d.f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, card, handle)]);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    let fence = d.f.export(context, seqno).unwrap();
    assert!(!d.f.readable(fence), "the rendering is pending");
    d.atomic_flip(&[(kms::PROP_FB_ID, u64::from(back)), (kms::PROP_IN_FENCE_FD, fence as u64)]).unwrap();
    assert!(kms::flip_pending());
    // The scanout of the rendered BO follows the render submission in the
    // one ring the executor runs in order.
    let ring = d.ring();
    let kinds: Vec<_> = ring.iter().map(|r| r.0).collect();
    assert_eq!(kinds, vec![SubmissionKind::Submit, SubmissionKind::Display], "{ring:?}");
    assert_eq!(ring[1].2, Some(scanout(0)));
    assert_eq!(ring[1].3, vec![(BO_READ, bo)]);
    // A vblank that has not applied the record leaves the flip pending.
    d.vblank(applied).unwrap();
    assert!(kms::flip_pending());
    assert_eq!(d.flip_events(), 0);
    // The executor runs the submission, retires it, then applies the
    // record; that vblank completes the flip.
    d.f.complete(CompletionKind::Retired, context, seqno).unwrap();
    assert!(d.f.readable(fence), "the fence signals at retirement");
    d.vblank(ring[1].1).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
    d.assert_no_host_presenter();
}

#[test]
fn dark_crtc_queues_dark() {
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    // SETCRTC with no framebuffer turns the CRTC off.
    let mut off = kms_modeset(&mut d.m, 0);
    off.mode_valid = 0;
    off.count_connectors = 0;
    d.kms(DRM_IOCTL_MODE_SETCRTC, off).unwrap();
    assert_eq!(d.displays().into_iter().map(|(_, op, b)| (op, b)).collect::<Vec<_>>(),
        vec![(DisplayOp::Dark { crtc: kms::CRTC_ID }, vec![])]);
    // So does removing the framebuffer it scans out.
    d.modeset(fb);
    d.ring();
    d.kms(DRM_IOCTL_MODE_RMFB, fb).unwrap();
    assert_eq!(d.displays().into_iter().map(|(_, op, _)| op).collect::<Vec<_>>(), vec![DisplayOp::Dark { crtc: kms::CRTC_ID }]);
    d.assert_no_host_presenter();
}

#[test]
fn gamma_record_carries_lut() {
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    // DRM_IOCTL_MODE_SETGAMMA: three 256-entry channels in the caller's
    // memory.
    let base = 0x4000usize;
    let mut lut = [0u16; 768];
    for (i, v) in lut.iter_mut().enumerate() {
        *v = (i as u16).wrapping_mul(97);
    }
    for (i, v) in lut.iter().enumerate() {
        d.m.proc_memory[base + i * 2..base + i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    let channel = |c: usize| (base + c * 512) as u32;
    d.kms(DRM_IOCTL_MODE_SETGAMMA, [kms::CRTC_ID, 256, channel(0), 0, channel(1), 0, channel(2), 0]).unwrap();
    let ops: Vec<_> = d.displays().into_iter().map(|(_, op, _)| op).collect();
    assert_eq!(ops, vec![DisplayOp::Gamma { crtc: kms::CRTC_ID, lut: Some(lut) }]);
    d.assert_no_host_presenter();
}

#[test]
fn scanout_holds_bo_until_replacement_applied() {
    // Review focus 5: the BO a display record scans out stays alive until
    // a later record that stops scanning it out has been applied, across
    // RMFB, GEM_CLOSE and closing the card; its BoDestroy follows that
    // record. (Process exit releases the card through the same OFD close;
    // removing a grouped process needs the memory-group protocol, which
    // this fixture does not drive, so exit itself is not run here.)
    for how in ["rmfb", "gem_close", "close"] {
        let (_g, mut d) = machine();
        let (a, a_handle, a_bo) = d.gpu_fb(640, 480);
        let (b, _, _) = d.gpu_fb(640, 480);
        d.modeset(a);
        d.ring();
        let applied_a = 1;
        d.vblank(applied_a).unwrap();
        // Flip to B; A's record is replaced but not yet applied.
        d.flip(b).unwrap();
        let flip = d.displays()[0].0;
        match how {
            "rmfb" => {
                d.kms(DRM_IOCTL_MODE_RMFB, a).unwrap();
                gem_close_kms(&mut d, a_handle);
            }
            "gem_close" => {
                gem_close_kms(&mut d, a_handle);
                d.kms(DRM_IOCTL_MODE_RMFB, a).unwrap();
            }
            _ => {
                // The card closes with every framebuffer and handle (B
                // goes dark, too).
                let card = d.card;
                let pid = d.f.pid;
                let proc = d.f.table.get_mut(pid).unwrap();
                crate::syscalls::sys_close(proc, &mut d.m, card).unwrap();
            }
        }
        // Only the display device's hold keeps A now.
        assert_eq!(d.refcount(a_bo), Some(1), "{how}");
        let ring = d.ring();
        assert!(!ring.iter().any(|(kind, ..)| *kind == SubmissionKind::BoDestroy), "{how}: not before the replacement applied");
        // The vblank that applies the flip releases it; its BoDestroy
        // follows in the ring.
        d.vblank(flip).unwrap();
        assert_eq!(d.refcount(a_bo), None, "{how}");
        let ring = d.ring();
        assert!(ring.iter().any(|(kind, _, _, _)| *kind == SubmissionKind::BoDestroy), "{how}: {ring:?}");
    }
}

/// `GEM_CLOSE` of `handle` on card0, through the KMS host.
fn gem_close_kms<H: HostIO>(d: &mut Display<H>, handle: u32) {
    d.kms(DRM_IOCTL_GEM_CLOSE, [handle, 0u32]).unwrap();
}

#[test]
fn restart_replays_display_state() {
    // Review focus 3: after a reset, the replacement executor gets the
    // live BOs (zeroed) and then the current scanout, gamma and cursor,
    // before any new work; while the device is down nothing is queued.
    let (_g, mut d) = machine();
    let (fb, _, bo) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    let reset = d.f.table.kgpu_reset(1);
    assert!(reset >= 0);
    // Down: a flip queues nothing, and completes at the timer's vblank.
    d.flip(fb).unwrap();
    assert!(d.ring().is_empty());
    let pid = d.f.pid;
    let proc = d.f.table.get_mut(pid).unwrap();
    crate::dri::retire_vblank_over(&mut d.m, [proc], 100, 0);
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
    d.f.table.kgpu_set_renderer(true);
    let ring = d.ring();
    let kinds: Vec<_> = ring.iter().map(|r| r.0).collect();
    assert_eq!(kinds, vec![SubmissionKind::BoCreate, SubmissionKind::Display, SubmissionKind::Display, SubmissionKind::Display,
        SubmissionKind::Display], "{ring:?}");
    assert_eq!(ring[1].2, Some(scanout(0)));
    assert_eq!(ring[1].3, vec![(BO_READ, bo)]);
    assert_eq!(ring[2].2, Some(DisplayOp::Gamma { crtc: kms::CRTC_ID, lut: None }));
    assert!(matches!(ring[3].2, Some(DisplayOp::Cursor { buffer: abi::DISPLAY_BUFFER_NONE, .. })));
    // The replacement executor's clock starts off; the lit CRTC needs it.
    assert_eq!(ring[4].2, Some(DisplayOp::Clock { crtc: kms::CRTC_ID, on: true }));
    d.assert_no_host_presenter();
}

#[test]
fn submit_parked_on_out_fence_completes_while_device_down() {
    // Review M6: a submission whose BO carries a KMS out-fence as its
    // writer parks; the device goes down, and the timer vblank completes
    // the commit and its out-fence; the re-executed submission then
    // answers (EIO: the reset lost its context) and never hangs.
    let (_g, mut d) = machine();
    let (fb, handle, bo) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let context = d.f.create();
    d.ring();
    d.flip(fb).unwrap();
    let out_fence = kms::dev().commit_fences.out_fence.clone();
    let out_fence = out_fence.unwrap_or_else(|| {
        // A legacy flip has no OUT_FENCE_PTR; give the pending commit the
        // out-fence an atomic commit would have, as the atomic ioctl does.
        let fence = kms::dev().crtc_fences
            .get_or_insert_with(|| crate::dri::fence::CrtcFences::new(kms::CRTC_ID, 0))
            .create("kandelo-kms");
        kms::dev().commit_fences.out_fence = Some(fence.clone());
        fence
    });
    crate::dri::with_registry(|r| r.get_mut(bo).unwrap().reservation.add(&out_fence, crate::dri::fence::Usage::Write));
    let card = d.card;
    let entry = [bo_entry(abi::KGPU_ACCESS_READ, card, handle)];
    assert_eq!(submit_v2(&mut d.f, context, &entry).0, Err(Errno::EAGAIN), "parked on the out-fence");
    d.f.table.kgpu_reset(1);
    let pid = d.f.pid;
    let proc = d.f.table.get_mut(pid).unwrap();
    crate::dri::retire_vblank_over(&mut d.m, [proc], 100, 0);
    assert!(out_fence.is_signaled());
    assert_eq!(submit_v2(&mut d.f, context, &entry).0, Err(Errno::EIO));
}

impl<H: HostIO> Display<H> {
    /// A 64x64 ARGB8888 kgpu BO on card0, set as the cursor with
    /// `DRM_IOCTL_MODE_CURSOR` (Task 8a review C1): (GEM handle, BO).
    fn gpu_cursor(&mut self) -> (u32, BoId) {
        let created = self.kms(DRM_IOCTL_WPK_CREATE_GPU_BO,
            WpkDrmGpuBoCreate { width: 64, height: 64, format: DRM_FORMAT_ARGB8888, usage: 5 }).unwrap();
        let handle = created.format;
        self.kms(DRM_IOCTL_MODE_CURSOR, WpkDrmModeCursor {
            flags: DRM_MODE_CURSOR_BO | DRM_MODE_CURSOR_MOVE, crtc_id: kms::CRTC_ID,
            width: 64, height: 64, handle, x: 7, y: 9 }).unwrap();
        let card = self.card;
        let proc = self.proc();
        let index = proc.fd_table.get(card).unwrap().ofd_ref.0;
        let bo = *proc.ofd_table.get(index).unwrap().dri().unwrap().gem.borrow().handles.get(&handle).unwrap();
        (handle, bo)
    }
}

#[test]
fn kgpu_cursor_queues_bo_entry_held_until_replaced() {
    // Task 8a review C1: a GL-rendered (kgpu) cursor BO is a legitimate
    // cursor. Its record lists the BO READ, as a kgpu entry, and the BO
    // stays held until a record replacing it has been applied.
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    d.vblank(1).unwrap();
    let (handle, bo) = d.gpu_cursor();
    let cursors = d.displays();
    assert_eq!(cursors.len(), 1, "{cursors:?}");
    let (seq, op, buffers) = cursors[0].clone();
    assert!(matches!(op, DisplayOp::Cursor { buffer: 0, width: 64, height: 64, x: 7, y: 9, .. }), "{op:?}");
    assert_eq!(buffers, vec![(BO_READ, bo)]);
    d.vblank(seq).unwrap();
    // Hide it and drop the handle: only the display hold keeps the BO.
    d.kms(DRM_IOCTL_MODE_CURSOR, WpkDrmModeCursor {
        flags: DRM_MODE_CURSOR_BO, crtc_id: kms::CRTC_ID, ..Default::default() }).unwrap();
    gem_close_kms(&mut d, handle);
    assert_eq!(d.refcount(bo), Some(1));
    let hide = d.displays();
    assert!(matches!(hide[0].1, DisplayOp::Cursor { buffer: abi::DISPLAY_BUFFER_NONE, .. }), "{hide:?}");
    d.vblank(hide[0].0).unwrap();
    assert_eq!(d.refcount(bo), None);
    d.assert_no_host_presenter();
}

#[test]
fn restart_replays_a_kgpu_cursor() {
    // Task 8a review C1: the replay of a kgpu cursor lists it as a kgpu
    // BO entry, so the replacement executor accepts it.
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    let (_, cursor_bo) = d.gpu_cursor();
    d.ring();
    assert!(d.f.table.kgpu_reset(1) >= 0);
    d.f.table.kgpu_set_renderer(true);
    let ring = d.ring();
    let cursor = ring.iter().find(|r| matches!(r.2, Some(DisplayOp::Cursor { .. }))).expect("a replayed cursor");
    assert!(matches!(cursor.2, Some(DisplayOp::Cursor { buffer: 0, .. })), "{cursor:?}");
    assert_eq!(cursor.3, vec![(BO_READ, cursor_bo)]);
}

#[test]
fn host_vblank_counts_only_while_device_down() {
    // Task 8a review M1: on a display machine the kernel worker's timer
    // vblanks are the down mode's clock only. One that arrives while the
    // device is up (a tick racing the restart) completes nothing and does
    // not count; the kernel decides, whatever the host's timer does.
    let (_g, mut d) = machine();
    let (fb, _, _) = d.gpu_fb(640, 480);
    d.modeset(fb);
    d.ring();
    d.vblank(1).unwrap();
    d.flip(fb).unwrap();
    let before = crate::dri::vblank_count();
    let pid = d.f.pid;
    let proc = d.f.table.get_mut(pid).unwrap();
    assert_eq!(crate::dri::retire_vblank_over(&mut d.m, [proc], 100, 0), before);
    assert_eq!(crate::dri::vblank_count(), before, "not counted");
    assert!(kms::flip_pending(), "not completed before its record is applied");
    assert_eq!(d.flip_events(), 0);
    // Down: the timer is the clock.
    assert!(d.f.table.kgpu_reset(1) >= 0);
    let proc = d.f.table.get_mut(pid).unwrap();
    assert_eq!(crate::dri::retire_vblank_over(&mut d.m, [proc], 116, 0), before + 1);
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
}

#[test]
fn undrained_display_records_coalesce_per_plane() {
    // Task 8a review M3: legacy commits apply unpaced, so a master can
    // queue records faster than the GPU worker drains them. A record
    // replaces every undrained record of its plane (latest wins), the
    // replaced record's BO hold ends, and the holds it was to end pass to
    // the replacement, so at most one record per plane waits.
    let (_g, mut d) = machine();
    let (a, _, a_bo) = d.gpu_fb(640, 480);
    let (b, _, b_bo) = d.gpu_fb(640, 480);
    let (c, _, c_bo) = d.gpu_fb(640, 480);
    let base = d.refcount(b_bo);
    d.modeset(a);
    d.ring();
    d.vblank(1).unwrap();
    let held_a = d.refcount(a_bo);
    // Each call is its own entry, as each ioctl ends with the settle.
    d.modeset(b);
    d.f.table.kgpu_settle(&d.f.host);
    assert_eq!(d.refcount(b_bo), base.map(|r| r + 1), "B's record holds it");
    for x in 0..50 {
        d.kms(DRM_IOCTL_MODE_CURSOR, WpkDrmModeCursor { flags: DRM_MODE_CURSOR_MOVE, crtc_id: kms::CRTC_ID, x, ..Default::default() }).unwrap();
        d.f.table.kgpu_settle(&d.f.host);
    }
    d.modeset(c);
    d.f.table.kgpu_settle(&d.f.host);
    assert_eq!(d.refcount(b_bo), base, "B's replaced record holds it no longer");
    let records = d.displays();
    assert_eq!(records.len(), 2, "one primary and one cursor record: {records:?}");
    let primary = records.iter().find(|(_, op, _)| matches!(op, DisplayOp::Scanout { .. })).unwrap();
    assert_eq!(primary.2, vec![(BO_READ, c_bo)]);
    assert!(records.windows(2).all(|w| w[0].0 < w[1].0), "display order holds");
    // A's hold passed from B's record to C's: it ends when C is applied,
    // not when the (earlier) cursor record is.
    let cursor = records.iter().find(|(_, op, _)| matches!(op, DisplayOp::Cursor { .. })).unwrap().0;
    assert!(cursor < primary.0, "the cursor moves came before C's modeset");
    d.vblank(cursor).unwrap();
    assert_eq!(d.refcount(a_bo), held_a, "A still shown");
    d.vblank(primary.0).unwrap();
    assert_eq!(d.refcount(a_bo), held_a.map(|r| r - 1));
    d.assert_no_host_presenter();
}

#[test]
fn vblank_clock_follows_crtc_and_pending_commits() {
    // Task 8a review M4: the kernel tells the executor when it needs
    // vblanks: from the first lit CRTC, until the CRTC is dark and no
    // commit is pending. A display machine whose CRTC never lights sends
    // none, so the GPU worker's clock never runs.
    let (_g, mut d) = machine();
    let clocks = |d: &mut Display<_>| -> Vec<bool> {
        d.ring().into_iter().filter_map(|(_, _, op, _)| match op {
            Some(DisplayOp::Clock { on, .. }) => Some(on),
            _ => None,
        }).collect()
    };
    let (fb, _, _) = d.gpu_fb(640, 480);
    assert_eq!(clocks(&mut d), Vec::<bool>::new(), "a dark CRTC needs no vblanks");
    d.modeset(fb);
    assert_eq!(clocks(&mut d), vec![true]);
    d.flip(fb).unwrap();
    assert_eq!(clocks(&mut d), Vec::<bool>::new(), "already on");
    let mut off = kms_modeset(&mut d.m, 0);
    off.mode_valid = 0;
    off.count_connectors = 0;
    d.kms(DRM_IOCTL_MODE_SETCRTC, off).unwrap();
    // Still on while the flip is pending: only a vblank completes it.
    assert!(kms::flip_pending(), "the flip queued before the CRTC went dark");
    assert_eq!(clocks(&mut d), Vec::<bool>::new());
    let seq = display_seq();
    d.vblank(seq).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(clocks(&mut d), vec![false]);
}

#[test]
fn applied_scanout_removed_is_held_until_dark_applied() {
    // Task 8a review M5: RMFB of the framebuffer the executor shows now
    // (no flip pending) turns the CRTC dark; the BO stays held until the
    // executor has applied that Dark, and only then is it destroyed.
    let (_g, mut d) = machine();
    let (a, a_handle, a_bo) = d.gpu_fb(640, 480);
    d.modeset(a);
    d.ring();
    d.vblank(display_seq()).unwrap();
    d.kms(DRM_IOCTL_MODE_RMFB, a).unwrap();
    gem_close_kms(&mut d, a_handle);
    assert_eq!(d.refcount(a_bo), Some(1), "only the display hold");
    let dark = d.displays();
    assert_eq!(dark.iter().map(|(_, op, _)| *op).collect::<Vec<_>>(), vec![DisplayOp::Dark { crtc: kms::CRTC_ID }]);
    assert!(!d.ring().iter().any(|(kind, ..)| *kind == SubmissionKind::BoDestroy));
    d.vblank(display_seq()).unwrap();
    assert_eq!(d.refcount(a_bo), None);
    assert!(d.ring().iter().any(|(kind, ..)| *kind == SubmissionKind::BoDestroy));
}

#[test]
fn flip_pending_at_reset_completes_from_timer() {
    // Task 8a review M5 (review focus 3, "mid-flip"): a flip whose record
    // the executor received but never applied is pending when the GPU
    // worker dies; the timer vblank of the down mode completes it and
    // sends its event.
    let (_g, mut d) = machine();
    let (a, _, _) = d.gpu_fb(640, 480);
    let (b, _, _) = d.gpu_fb(640, 480);
    d.modeset(a);
    d.ring();
    d.vblank(display_seq()).unwrap();
    d.flip(b).unwrap();
    d.ring();
    assert!(kms::flip_pending(), "drained, not applied");
    assert!(d.f.table.kgpu_reset(1) >= 0);
    assert!(kms::flip_pending());
    let pid = d.f.pid;
    let proc = d.f.table.get_mut(pid).unwrap();
    crate::dri::retire_vblank_over(&mut d.m, [proc], 100, 0);
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
}

impl<H: HostIO> Display<H> {
    /// An atomic commit of `objects` with `flags`, laid out in the
    /// caller's memory as libdrm's `drmModeAtomicCommit` lays it out.
    fn atomic(&mut self, flags: u32, objects: &[(u32, &[(u32, u64)])]) -> Result<(), Errno> {
        const IOCTL_MODE_ATOMIC: u32 = 0xc038_64bc;
        const OBJS: usize = 0x8000;
        const COUNTS: usize = 0x8100;
        const PROPS: usize = 0x8200;
        const VALUES: usize = 0x8a00;
        let memory = &mut self.m.proc_memory;
        let mut n = 0;
        for (i, (object, props)) in objects.iter().enumerate() {
            memory[OBJS + i * 4..][..4].copy_from_slice(&object.to_le_bytes());
            memory[COUNTS + i * 4..][..4].copy_from_slice(&(props.len() as u32).to_le_bytes());
            for &(prop, value) in props.iter() {
                memory[PROPS + n * 4..][..4].copy_from_slice(&prop.to_le_bytes());
                memory[VALUES + n * 8..][..8].copy_from_slice(&value.to_le_bytes());
                n += 1;
            }
        }
        self.kms(IOCTL_MODE_ATOMIC, DrmModeAtomic {
            flags, count_objs: objects.len() as u32, objs_ptr: OBJS as u64, count_props_ptr: COUNTS as u64,
            props_ptr: PROPS as u64, prop_values_ptr: VALUES as u64, reserved: 0, user_data: 0,
        }).map(drop)
    }

    /// A blob holding the connector's 640x480 mode.
    fn mode_blob(&mut self) -> u32 {
        const BLOB_DATA: usize = 0xc000;
        let mode = crate::syscalls::tests::kms_test_mode();
        let bytes = unsafe { core::slice::from_raw_parts(&mode as *const _ as *const u8,
            core::mem::size_of::<WpkDrmModeModeinfo>()) }.to_vec();
        self.m.proc_memory[BLOB_DATA..][..bytes.len()].copy_from_slice(&bytes);
        self.kms(DRM_IOCTL_MODE_CREATEPROPBLOB, [BLOB_DATA as u32, 0, bytes.len() as u32, 0]).unwrap()[3]
    }

    /// A 640x480 XRGB8888 dumb buffer's framebuffer.
    fn dumb_fb(&mut self) -> u32 {
        let created = self.kms(DRM_IOCTL_MODE_CREATE_DUMB,
            WpkDrmModeCreateDumb { width: 640, height: 480, bpp: 32, ..Default::default() }).unwrap();
        let mut request = WpkDrmModeFbCmd2 { width: 640, height: 480, pixel_format: DRM_FORMAT_XRGB8888, ..Default::default() };
        request.handles[0] = created.handle;
        request.pitches[0] = created.pitch;
        self.kms(DRM_IOCTL_MODE_ADDFB2, request).unwrap().fb_id
    }
}

#[test]
fn blocking_atomic_modeset_queues_its_records_in_its_own_entry() {
    // Rust GPU slice 7 Task 2, blocker B1: wlroots' pixman renderer lights
    // the CRTC with one blocking atomic modeset of a dumb buffer, and makes
    // no other GPU call. The commit applies and parks its caller (EAGAIN)
    // until the vblank that completes its flip, which on a display machine
    // is the GPU worker's; the worker starts at the first kick. The host
    // runs no wake-event drain for a parked call, so the kernel entry that
    // applied the commit queues its records and kicks before it returns
    // (`kgpu_queue_noted_display`, which the kernel runs after every
    // channel dispatch).
    use crate::exec_control::tests::take_kgpu_kicks;
    const ALLOW_MODESET: u32 = 0x0400;
    let (_g, mut d) = machine();
    d.kms(DRM_IOCTL_SET_CLIENT_CAP, WpkDrmSetClientCap { capability: 3, value: 1 }).unwrap();
    let fb = d.dumb_fb();
    let mode = d.mode_blob();
    let crtc = u64::from(kms::CRTC_ID);
    let modeset: [(u32, &[(u32, u64)]); 3] = [
        (kms::CRTC_ID, &[(kms::PROP_MODE_ID, u64::from(mode)), (kms::PROP_ACTIVE, 1)]),
        (kms::CONNECTOR_ID, &[(kms::PROP_CRTC_ID, crtc)]),
        (kms::PRIMARY_PLANE_ID, &[(kms::PROP_FB_ID, u64::from(fb)), (kms::PROP_CRTC_ID, crtc),
            (kms::PROP_SRC_X, 0), (kms::PROP_SRC_Y, 0), (kms::PROP_SRC_W, 640 << 16), (kms::PROP_SRC_H, 480 << 16),
            (kms::PROP_CRTC_X, 0), (kms::PROP_CRTC_Y, 0), (kms::PROP_CRTC_W, 640), (kms::PROP_CRTC_H, 480)]),
    ];
    take_kgpu_kicks();
    super::take_display_noted();
    assert_eq!(d.atomic(ALLOW_MODESET, &modeset), Err(Errno::EAGAIN), "parked on its own flip");
    assert!(kms::flip_pending());
    assert!(d.f.drain().is_empty(), "noted for the entry, not yet queued");
    // The end of the entry that applied it: the kernel's dispatch boundary
    // takes the lock-free flag the note set, then queues (follow-up R1).
    assert!(super::take_display_noted(), "the note raised the dispatch boundary's flag");
    assert!(!super::take_display_noted(), "taken once");
    d.f.table.kgpu_queue_noted_display(&d.f.host);
    assert_eq!(take_kgpu_kicks(), 1, "the host learns of the records, and starts a GPU worker");
    let bytes = d.f.drain();
    let mut displays = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let view = decode_submission(&bytes[at..]).unwrap();
        assert_eq!(view.header.kind, SubmissionKind::Display);
        displays.push((view.header.seqno, DisplayOp::decode(view.payload()).unwrap()));
        at += view.encoded_len;
    }
    assert!(matches!(displays.as_slice(), [
        (_, DisplayOp::Scanout { source: ScanoutSource::Cpu { pitch: 2560, .. }, src: [0, 0, 640, 480], .. }),
        (_, DisplayOp::Clock { on: true, .. }),
    ]), "{displays:?}");
    // Nothing left: the flag stays down, and the next entry queues and
    // kicks nothing.
    assert!(!super::take_display_noted(), "nothing kept, so nothing re-arms the flag");
    d.f.table.kgpu_queue_noted_display(&d.f.host);
    assert_eq!(take_kgpu_kicks(), 0);
    assert!(d.f.drain().is_empty());
    // The GPU worker's vblank that applies the scanout completes the
    // commit, and the host's retry of the parked call returns.
    d.vblank(displays[0].0).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(d.atomic(ALLOW_MODESET, &modeset), Ok(()));
    d.assert_no_host_presenter();
}

impl<H: HostIO> Display<H> {
    /// wlroots 0.20.2's explicit-sync path for one output frame
    /// (render/drm_syncobj.c, backend/drm/atomic.c): the render pass's
    /// sync file is imported into a temporary binary syncobj and
    /// transferred to `point` of the output's wait timeline
    /// (`wlr_drm_syncobj_timeline_import_sync_file`); at commit time that
    /// point is transferred to another temporary syncobj and exported as
    /// the sync file the commit names as IN_FENCE_FD
    /// (`wlr_drm_syncobj_timeline_export_sync_file`).
    fn through_timeline(&mut self, timeline: u32, point: u64, sync_fd: i32) -> i32 {
        use wasm_posix_shared::dri_sync::*;
        let create = |d: &mut Self| d.kms(DRM_IOCTL_SYNCOBJ_CREATE, DrmSyncobjCreate { handle: 0, flags: 0 }).unwrap().handle;
        let destroy = |d: &mut Self, handle| d.kms(DRM_IOCTL_SYNCOBJ_DESTROY, DrmSyncobjDestroy { handle, pad: 0 }).unwrap();
        let temp = create(self);
        self.kms(DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, DrmSyncobjHandle {
            handle: temp, flags: DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE, fd: sync_fd, pad: 0, point: 0 }).unwrap();
        self.kms(DRM_IOCTL_SYNCOBJ_TRANSFER, DrmSyncobjTransfer {
            src_handle: temp, dst_handle: timeline, src_point: 0, dst_point: point, flags: 0, pad: 0 }).unwrap();
        destroy(self, temp);
        let temp = create(self);
        self.kms(DRM_IOCTL_SYNCOBJ_TRANSFER, DrmSyncobjTransfer {
            src_handle: timeline, dst_handle: temp, src_point: point, dst_point: 0, flags: 0, pad: 0 }).unwrap();
        let fd = self.kms(DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, DrmSyncobjHandle {
            handle: temp, flags: DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_EXPORT_SYNC_FILE, fd: -1, pad: 0, point: 0 }).unwrap().fd;
        destroy(self, temp);
        fd
    }

    fn timeline(&mut self) -> u32 {
        use wasm_posix_shared::dri_sync::*;
        self.kms(DRM_IOCTL_SYNCOBJ_CREATE, DrmSyncobjCreate { handle: 0, flags: 0 }).unwrap().handle
    }
}

#[test]
fn explicit_sync_in_fence_through_wlroots_timeline_is_the_render_fence() {
    // Slice 7 Task 2 review I3: the IN_FENCE_FD a wlroots commit carries
    // reaches the kernel through the output's timeline syncobj, not as
    // the exported sync file itself. The commit must hold the render
    // pass's own fence. On a display machine that fence is satisfied by
    // ring order (ruling G8): the scanout record is queued behind the
    // render submission at once, and the ring order is the same whether
    // or not the commit consumed the fence. So a dropped IN_FENCE_FD is
    // not observable from the ring for a kgpu fence; this case asserts
    // that the commit consumed it instead, and
    // `explicit_sync_in_fence_holds_the_latch_until_it_signals` shows the
    // property honored where it is observable.
    let (_g, mut d) = machine();
    let (front, _, _) = d.gpu_fb(640, 480);
    let (back, _, _) = d.gpu_fb(640, 480);
    d.modeset(front);
    d.kms(DRM_IOCTL_SET_CLIENT_CAP, WpkDrmSetClientCap { capability: 3, value: 1 }).unwrap();
    // The rendering writes another BO, so the scanned-out BO carries no
    // implicit write fence: only IN_FENCE_FD can give the commit this
    // fence (an implicit fence would stand in for a dropped explicit one
    // if the render wrote `back`).
    let (_, handle, _) = d.gpu_fb(640, 480);
    let context = d.f.create();
    let card = d.card;
    let (result, seqno) = submit_v2(&mut d.f, context, &[bo_entry(abi::KGPU_ACCESS_WRITE, card, handle)]);
    assert_eq!(result, Ok(ParkOutcome::Done(0)));
    let render = d.f.export(context, seqno).unwrap();
    let timeline = d.timeline();
    let in_fence = d.through_timeline(timeline, 1, render);
    assert_ne!(in_fence, render, "a new sync file, exported from the timeline point");
    d.atomic_flip(&[(kms::PROP_FB_ID, u64::from(back)), (kms::PROP_IN_FENCE_FD, in_fence as u64)]).unwrap();
    assert!(kms::flip_pending());
    let held = &kms::dev().commit_fences.in_fences;
    assert_eq!(held.len(), 1, "the commit holds its IN_FENCE_FD");
    assert!(!held[0].is_signaled() && held[0].ring_ordered_for_kgpu(), "a pending kgpu fence");
    // It is the render pass's fence: it signals when, and only when, that
    // submission retires.
    let held = held[0].clone();
    // The executor takes the ring, runs the submission and retires it.
    let ring = d.ring();
    let kinds: Vec<_> = ring.iter().map(|r| r.0).collect();
    assert_eq!(kinds[kinds.len() - 2..], [SubmissionKind::Submit, SubmissionKind::Display], "{kinds:?}");
    assert!(!held.is_signaled());
    d.f.complete(CompletionKind::Retired, context, seqno).unwrap();
    assert!(held.is_signaled(), "the render submission's retirement signals the commit's in-fence");
}

#[test]
fn explicit_sync_in_fence_holds_the_latch_until_it_signals() {
    // The companion of the case above, with a fence the ring does not
    // order (a software fence standing in for any producer other than
    // kgpu): the commit's flip must not latch, and its scanout must not be
    // queued, until the fence signals. A commit that ignored IN_FENCE_FD
    // would latch at the first vblank.
    use crate::dri::fence::{SwTimeline, Timeline};
    use crate::dri::sync_file::{self, SyncFile};
    let (_g, mut d) = machine();
    let (front, _, _) = d.gpu_fb(640, 480);
    let (back, _, back_bo) = d.gpu_fb(640, 480);
    d.modeset(front);
    d.kms(DRM_IOCTL_SET_CLIENT_CAP, WpkDrmSetClientCap { capability: 3, value: 1 }).unwrap();
    let applied = d.ring().iter().map(|r| r.1).max().unwrap_or(0);
    let mut producer = SwTimeline::new("sw_sync", Timeline::Static("producer"));
    let fence = producer.create_fence(1, 0);
    let pid = d.f.pid;
    let render = sync_file::install_fd(d.f.table.get_mut(pid).unwrap(), SyncFile::new(fence), true).unwrap();
    let timeline = d.timeline();
    let in_fence = d.through_timeline(timeline, 1, render);
    d.atomic_flip(&[(kms::PROP_FB_ID, u64::from(back)), (kms::PROP_IN_FENCE_FD, in_fence as u64)]).unwrap();
    assert!(kms::flip_pending());
    assert_eq!(kms::dev().commit_fences.in_fences.len(), 1, "the commit holds its IN_FENCE_FD");
    // Vblanks pass; the flip stays pending and nothing scans the new BO out.
    for _ in 0..3 {
        d.vblank(applied).unwrap();
        assert!(kms::flip_pending(), "latched before its in-fence signaled");
        assert_eq!(d.flip_events(), 0);
        assert!(d.displays().iter().all(|(_, _, buffers)| !buffers.contains(&(BO_READ, back_bo))),
            "scanned out before its in-fence signaled");
    }
    // The fence signals: the next vblank queues the scanout, and the
    // vblank that reports it applied completes the flip.
    producer.inc(1, 0);
    d.vblank(applied).unwrap();
    let scanout = d.displays().into_iter().find(|(_, _, buffers)| buffers.contains(&(BO_READ, back_bo)))
        .expect("the scanout follows the signal");
    assert!(kms::flip_pending());
    d.vblank(scanout.0).unwrap();
    assert!(!kms::flip_pending());
    assert_eq!(d.flip_events(), 1);
}
