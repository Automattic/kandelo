//! EGL on GBM over the fake libgbm (`FakeDevice::gbm`): displays, the six
//! window configs, window surfaces, frame reservation, swaps and fork
//! (slice 5 Task 9).

use super::*;
use crate::gles::{self, GL_COLOR_BUFFER_BIT, GL_NO_ERROR, GLenum, GLuint, Gpu};
use crate::kgpu::{Buffer, Call, Device, FakeDevice, FakeGbmSurface, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE};
use kgpu_stream::{Command, SURFACE_COLOR_NONE};
use std::vec::Vec;
use wasm_posix_shared::kgpu::KGPU_ACCESS_BO;

const T: EGLBoolean = EGL_TRUE as EGLBoolean;
const F: EGLBoolean = EGL_FALSE as EGLBoolean;
const ES2: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
const DEVICE: usize = 0x1000;
const OTHER_DEVICE: usize = 0x1100;
const WINDOW: usize = 0x2000;
const GBM_BO_USE_SCANOUT: u32 = 1;
const GBM_BO_USE_RENDERING: u32 = 1 << 2;
const XRGB: u32 = config::DRM_FORMAT_XRGB8888 as u32;
/// The fake's device fd (`fake_frame`); the alias is the first fd the
/// fake hands out.
const DEVICE_FD: i32 = 3;
const ALIAS: i32 = 100;

struct W {
    drv: Driver,
    dev: FakeDevice,
    waits: Vec<(u32, u64)>,
}

impl Gpu for W {
    type Dev = FakeDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
        f(&mut self.drv, &mut self.dev)
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> core::result::Result<(), i32> {
        self.waits.push((kgpu, seqno));
        self.dev.wait(kgpu, seqno, -1)
    }
    fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> core::result::Result<(), i32> {
        self.dev.wait(kgpu, seqno, timeout_ns)
    }
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> core::result::Result<(), i32> {
        self.dev.fd_wait(fd, timeout_ns)
    }
    fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
        f(&mut self.dev)
    }
}

fn surface(handles: Vec<u32>, flags: u32) -> FakeGbmSurface {
    FakeGbmSurface { width: 4, height: 2, format: XRGB, flags, handles, ..FakeGbmSurface::default() }
}

impl W {
    /// libgbm linked, with one device and a 4x2 XRGB8888 window of four
    /// slots (10 is the idle back the acquire takes).
    fn new() -> Self {
        let mut w = W { drv: Driver::new(), dev: FakeDevice::new(), waits: Vec::new() };
        w.dev.gbm.linked = true;
        w.dev.gbm.devices.insert(DEVICE, (DEVICE_FD, 77));
        w.dev.gbm.devices.insert(OTHER_DEVICE, (4, 78));
        w.dev.gbm.surfaces.insert(WINDOW, surface(vec![10, 11, 12, 13], GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING));
        w
    }

    /// The initialized GBM display of `DEVICE`.
    fn display(&mut self) -> usize {
        let dpy = self.drv.get_platform_display(&mut self.dev, EGL_PLATFORM_GBM_KHR as EGLenum, DEVICE, &[]);
        assert_ne!(dpy, NO_HANDLE, "error {:#x}", thread::get_error());
        assert_eq!(self.drv.initialize(&mut self.dev, dpy, None, None), T);
        dpy
    }

    fn context(&mut self, dpy: usize, config: usize) -> usize {
        let c = self.drv.create_context(&mut self.dev, dpy, config, NO_HANDLE, &ES2);
        assert_ne!(c, NO_HANDLE, "error {:#x}", thread::get_error());
        c
    }

    fn window(&mut self, dpy: usize, config: usize) -> usize {
        let s = self.drv.create_window_surface(&mut self.dev, dpy, config, WINDOW, &[]);
        assert_ne!(s, NO_HANDLE, "error {:#x}", thread::get_error());
        s
    }

    /// A GBM display with an RGB8 (config 4) context current on the window.
    fn current() -> (Self, usize, usize, usize) {
        let mut w = W::new();
        let dpy = w.display();
        let config = window::window_config(4);
        let (c, s) = (w.context(dpy, config), w.window(dpy, config));
        assert_eq!(w.drv.make_current(&mut w.dev, dpy, s, s, c), T);
        (w, dpy, c, s)
    }

    fn swap(&mut self, dpy: usize, s: usize) -> EGLBoolean {
        window::swap_buffers(self, dpy, s)
    }

    fn gbm_calls(&self) -> Vec<Call> {
        self.dev.log().iter().filter(|c| format!("{c:?}").starts_with("Gbm")).cloned().collect()
    }

    fn submits(&self) -> Vec<(u32, Vec<Command>, Vec<Buffer>)> {
        self.dev
            .log()
            .iter()
            .filter_map(|c| match c {
                Call::Submit { context, commands, buffers, .. } if !crate::kgpu::is_probe(commands) => {
                    Some((*context, commands.clone(), buffers.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn fake(&mut self) -> &mut FakeGbmSurface {
        self.dev.gbm.surfaces.get_mut(&WINDOW).unwrap()
    }
}

fn bo(handle: u32, access: u32) -> Buffer {
    Buffer { addr: 0, len: 0, access: access | KGPU_ACCESS_BO, fd: ALIAS, handle }
}

fn diags() -> Vec<String> {
    crate::sys::take_diagnostics()
}

#[test]
fn gbm_platform_display_per_device() {
    let mut w = W::new();
    let gbm = EGL_PLATFORM_GBM_KHR as EGLenum;
    let a = w.drv.get_platform_display(&mut w.dev, gbm, DEVICE, &[]);
    let b = w.drv.get_platform_display(&mut w.dev, gbm, OTHER_DEVICE, &[]);
    assert!(a >= GBM_DISPLAY_BASE && b >= GBM_DISPLAY_BASE && a != b);
    // The same device is the same display, through either entry.
    assert_eq!(w.drv.get_platform_display(&mut w.dev, gbm, DEVICE, &[]), a);
    assert_eq!(w.drv.get_display(&mut w.dev, DEVICE), a);
    assert_eq!(w.drv.get_display(&mut w.dev, NO_HANDLE), DISPLAY);
    // A device libgbm refuses: EGL_BAD_PARAMETER, or EGL_NO_DISPLAY and no
    // error from eglGetDisplay (§3.2).
    assert_eq!(w.drv.get_platform_display(&mut w.dev, gbm, 0x9999, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_PARAMETER);
    assert_eq!(w.drv.get_display(&mut w.dev, 0x9999), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_SUCCESS);
    // Each display initializes alone; initializing takes one alias.
    assert_eq!(w.drv.initialize(&mut w.dev, a, None, None), T);
    assert_eq!(w.drv.get_configs(b, None, Some(&mut 0)), F);
    assert_eq!(thread::get_error(), EGL_NOT_INITIALIZED);
    assert_eq!(w.drv.get_configs(DISPLAY, None, Some(&mut 0)), F);
    assert_eq!(w.drv.initialize(&mut w.dev, a, None, None), T);
    let acquires = w.dev.log().iter().filter(|c| matches!(c, Call::GbmAcquireFd { .. })).count();
    assert_eq!(acquires, 1);
    // Terminating it closes the alias, and leaves the others alone.
    assert_eq!(w.drv.initialize(&mut w.dev, DISPLAY, None, None), T);
    assert_eq!(w.drv.terminate(&mut w.dev, a), T);
    assert!(w.dev.log().contains(&Call::FdClose { fd: ALIAS }));
    assert_eq!(w.drv.get_configs(DISPLAY, None, Some(&mut 0)), T);
}

#[test]
fn gbm_platform_needs_libgbm() {
    let mut w = W::new();
    w.dev.gbm.linked = false;
    assert_eq!(w.drv.get_platform_display(&mut w.dev, EGL_PLATFORM_GBM_KHR as EGLenum, DEVICE, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_PARAMETER);
    assert_eq!(w.drv.get_display(&mut w.dev, DEVICE), NO_HANDLE);
    // No hook is called.
    assert!(w.gbm_calls().is_empty());
}

#[test]
fn twelve_configs_on_gbm_three_surfaceless() {
    let mut w = W::new();
    let dpy = w.display();
    assert_eq!(w.drv.initialize(&mut w.dev, DISPLAY, None, None), T);
    let ids = |w: &mut W, dpy: usize| {
        let (mut configs, mut n) = ([0usize; 16], 0);
        assert_eq!(w.drv.get_configs(dpy, Some(&mut configs), Some(&mut n)), T);
        configs[..n as usize]
            .iter()
            .map(|&c| {
                let mut id = 0;
                assert_eq!(w.drv.get_config_attrib(dpy, c, EGL_CONFIG_ID, Some(&mut id)), T);
                id
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&mut w, dpy), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    assert_eq!(ids(&mut w, DISPLAY), [1, 2, 3]);
    // A config belongs to its display.
    let surfaceless = config_handle(1);
    assert_eq!(w.drv.create_context(&mut w.dev, dpy, surfaceless, NO_HANDLE, &ES2), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_CONFIG);
    assert_eq!(w.drv.create_context(&mut w.dev, DISPLAY, window::window_config(1), NO_HANDLE, &ES2), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_CONFIG);
    // RGB8 configs 4-6 report alpha 0 and XRGB8888.
    let mut v = 0;
    let c4 = window::window_config(4);
    assert_eq!(w.drv.get_config_attrib(dpy, c4, EGL_ALPHA_SIZE, Some(&mut v)), T);
    assert_eq!(v, 0);
    assert_eq!(w.drv.get_config_attrib(dpy, c4, EGL_NATIVE_VISUAL_ID, Some(&mut v)), T);
    assert_eq!(v, config::DRM_FORMAT_XRGB8888);
    let (mut chosen, mut n) = ([0usize; 16], 0);
    let rgb = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE];
    assert_eq!(w.drv.choose_config(dpy, &rgb, Some(&mut chosen), Some(&mut n)), T);
    // The RGB8 configs, smaller buffer size first, then the RGBA8 ones;
    // within each, the single-sampled ones before their multisampled
    // twins (EGL 1.5 §3.4.1.2: buffer size, then sample buffers).
    assert_eq!(n, 12);
    assert_eq!(chosen[0], c4);
    assert_eq!(&chosen[..12], [4, 5, 6, 10, 11, 12, 1, 2, 3, 7, 8, 9].map(window::window_config));
}

#[test]
fn window_configs_lack_preserved_bit() {
    let mut w = W::new();
    let dpy = w.display();
    for id in 1..=6 {
        let (mut ty, mut visual) = (0, 0);
        let c = window::window_config(id);
        assert_eq!(w.drv.get_config_attrib(dpy, c, EGL_SURFACE_TYPE, Some(&mut ty)), T);
        assert_eq!(ty, EGL_WINDOW_BIT | EGL_PBUFFER_BIT, "config {id}");
        assert_eq!(w.drv.get_config_attrib(dpy, c, EGL_NATIVE_VISUAL_ID, Some(&mut visual)), T);
        let want = if id <= 3 { config::DRM_FORMAT_ARGB8888 } else { config::DRM_FORMAT_XRGB8888 };
        assert_eq!(visual, want);
    }
    // The surfaceless display's three keep it (a pbuffer swap preserves).
    for c in &config::CONFIGS {
        assert_ne!(c.get(EGL_SURFACE_TYPE).unwrap() & EGL_SWAP_BEHAVIOR_PRESERVED_BIT, 0);
    }
}

#[test]
fn window_config_visual_mismatch_bad_match() {
    let mut w = W::new();
    let dpy = w.display();
    // An ARGB8888 config for an XRGB8888 surface.
    assert_eq!(w.drv.create_window_surface(&mut w.dev, dpy, window::window_config(1), WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
    assert!(!w.gbm_calls().iter().any(|c| matches!(c, Call::GbmAcquire { .. })));
    // An unknown window, and the surfaceless display, have no windows.
    assert_eq!(w.drv.create_window_surface(&mut w.dev, dpy, window::window_config(4), 0x7777, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_NATIVE_WINDOW);
    assert_eq!(w.drv.initialize(&mut w.dev, DISPLAY, None, None), T);
    assert_eq!(w.drv.create_window_surface(&mut w.dev, DISPLAY, config_handle(1), WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_NATIVE_WINDOW);
    // A live surface libgbm cannot give a GPU frame (a machine that is not
    // a kgpu display machine, ruling H2): EGL_BAD_NATIVE_WINDOW, with one
    // diagnostic naming the boundary.
    let _ = crate::sys::take_diagnostics();
    w.dev.gbm.acquire_errno = Some(19);
    assert_eq!(w.drv.create_window_surface(&mut w.dev, dpy, window::window_config(4), WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_NATIVE_WINDOW);
    assert_eq!(crate::sys::take_diagnostics(), [
        "kandelo-gl: eglCreateWindowSurface: the GBM surface has no kgpu frame (ENODEV): kgpu windows draw only on a kgpu display machine\n",
    ]);
    w.dev.gbm.acquire_errno = None;
    // The matching config takes the lease; a second surface on the same
    // window is EGL_BAD_ALLOC (§3.5.1).
    let s = w.window(dpy, window::window_config(4));
    let mut v = 0;
    assert_eq!(w.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 4);
    assert_eq!(w.drv.query_surface(dpy, s, EGL_CONFIG_ID, Some(&mut v)), T);
    assert_eq!(v, 4);
    assert_eq!(w.drv.create_window_surface(&mut w.dev, dpy, window::window_config(4), WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_ALLOC);
}

#[test]
fn cpu_front_surface_flags_bad_match() {
    for flag in [window::GBM_BO_USE_WRITE, window::GBM_BO_USE_LINEAR, window::GBM_BO_USE_CURSOR] {
        let mut w = W::new();
        let flags = GBM_BO_USE_RENDERING | flag;
        w.fake().flags = flags;
        let dpy = w.display();
        diags();
        assert_eq!(w.drv.create_window_surface(&mut w.dev, dpy, window::window_config(4), WINDOW, &[]), NO_HANDLE);
        assert_eq!(thread::get_error(), EGL_BAD_MATCH);
        assert_eq!(diags(), [format!(
            "kandelo-gl: GBM surface flags {flags:#x} need a CPU front, which kgpu windows do not support\n"
        )]);
        // Refused before any lease is taken.
        assert!(!w.gbm_calls().iter().any(|c| matches!(c, Call::GbmAcquire { .. })));
    }
}

#[test]
fn swap_behavior_destroyed() {
    let (mut w, dpy, _, s) = W::current();
    let mut v = 0;
    assert_eq!(w.drv.query_surface(dpy, s, EGL_SWAP_BEHAVIOR, Some(&mut v)), T);
    assert_eq!(v, EGL_BUFFER_DESTROYED);
    assert_eq!(w.drv.surface_attrib(dpy, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED), F);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
    assert_eq!(w.drv.surface_attrib(dpy, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_DESTROYED), T);
    // A pbuffer of a window config lacks the bit too.
    let p = w.drv.create_pbuffer_surface(dpy, window::window_config(4), &[EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE]);
    assert_eq!(w.drv.surface_attrib(dpy, p, EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED), F);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
}

#[test]
fn frame_buffer_reserved_at_first_color_use() {
    let (mut w, _, _, _) = W::current();
    let prepares = |w: &W| w.gbm_calls().iter().filter(|c| matches!(c, Call::GbmPrepare { .. })).count();
    // Not at make-current, nor at a state call.
    assert_eq!(prepares(&w), 0);
    gles::clear_color(&mut w, 1.0, 0.0, 0.0, 1.0);
    assert_eq!(prepares(&w), 0);
    // At the first clear, once.
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(prepares(&w), 1);
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(prepares(&w), 1);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
}

#[test]
fn swap_order_submit_finish_no_copy() {
    let (mut w, dpy, _, s) = W::current();
    let n = w.drv.surface(s).unwrap().name();
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    // One submission: the window registered with its anchor READ, its
    // frame attached WRITE before the clear, and detached before the hand
    // over. Nothing is copied.
    let submits = w.submits();
    assert_eq!(submits.len(), 1);
    let (_, commands, buffers) = &submits[0];
    assert_eq!(commands[0], Command::SurfaceBo { surface: n, anchor: 0, depth_bits: 0, stencil_bits: 0, samples: 0 });
    assert_eq!(commands[1], Command::SurfaceBind { surface: n });
    let color = commands.iter().position(|c| *c == Command::SurfaceColor { surface: n, buffer: 1 }).unwrap();
    let clear = commands.iter().position(|c| matches!(c, Command::Clear { .. })).unwrap();
    assert!(color < clear);
    assert_eq!(commands.last(), Some(&Command::SurfaceColor { surface: n, buffer: SURFACE_COLOR_NONE }));
    assert!(!commands.iter().any(|c| matches!(c, Command::TextureCopy(_) | Command::TextureCopySub(_))));
    assert_eq!(buffers, &[bo(10, KGPU_ACCESS_READ), bo(11, KGPU_ACCESS_WRITE)]);
    // The submit, then the finish that hands frame 11 over.
    let log = w.dev.log();
    let submit = log.iter().rposition(|c| matches!(c, Call::Submit { .. })).unwrap();
    let finish = log.iter().position(|c| *c == Call::GbmFinish { lease: WINDOW, accepted: true }).unwrap();
    assert!(submit < finish);
    assert_eq!(w.fake().lock_front(), Some(11));
    // The next frame takes another slot.
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.fake().pending, Some(12));
}

#[test]
fn swap_without_free_slot_bad_alloc() {
    let mut w = W::new();
    // The idle back (10) and one more slot.
    w.dev.gbm.surfaces.insert(WINDOW, surface(vec![10, 11], GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING));
    let dpy = w.display();
    let config = window::window_config(4);
    let (c, s) = (w.context(dpy, config), w.window(dpy, config));
    assert_eq!(w.drv.make_current(&mut w.dev, dpy, s, s, c), T);
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    // The program locks the front and never releases it.
    assert_eq!(w.fake().lock_front(), Some(11));
    let clears = |w: &W| {
        w.submits().iter().flat_map(|(_, c, _)| c.clone()).filter(|c| matches!(c, Command::Clear { .. })).count()
    };
    let before = clears(&w);
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    // Skipped, with no GL error; the swap is EGL_BAD_ALLOC.
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    assert_eq!(w.swap(dpy, s), F);
    assert_eq!(thread::get_error(), EGL_BAD_ALLOC);
    gles::flush(&mut w);
    assert_eq!(clears(&w), before);
    assert!(diags().is_empty());
    // Once released, the next frame renders and swaps.
    w.fake().release(11);
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    assert_eq!(clears(&w), before + 1);
}

#[test]
fn swap_throttles_to_two_in_flight() {
    let (mut w, dpy, _, s) = W::current();
    let mut seqnos = Vec::new();
    for frame in 0..4 {
        gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
        let waits = w.waits.clone();
        assert_eq!(w.swap(dpy, s), T);
        let new: Vec<_> = w.waits[waits.len()..].to_vec();
        // Swaps 0 and 1 wait for nothing; swap N waits for swap N-2.
        let want: Vec<(u32, u64)> = if frame < 2 { vec![] } else { vec![(2, seqnos[frame - 2])] };
        assert_eq!(new, want, "frame {frame}");
        let (_, r) = current().unwrap();
        let seqno = w.drv.context_mut(r).unwrap().cmds.last_seqno().unwrap();
        seqnos.push(seqno);
        let front = w.fake().lock_front().unwrap();
        w.fake().release(front);
    }
}

#[test]
fn window_surface_current_with_second_context() {
    let (mut w, dpy, c1, s) = W::current();
    let n = w.drv.surface(s).unwrap().name();
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    let c2 = w.context(dpy, window::window_config(4));
    assert_eq!(w.drv.make_current(&mut w.dev, dpy, s, s, c2), T);
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    // c2 registered the window too, and attached the frame c1 reserved:
    // one prepare for the frame.
    let (k1, k2) = (w.drv.contexts[&c1].kgpu, w.drv.contexts[&c2].kgpu);
    let submits = w.submits();
    let of = |k: u32| submits.iter().filter(|(c, _, _)| *c == k).flat_map(|(_, c, _)| c.clone()).collect::<Vec<_>>();
    for k in [k1, k2] {
        assert!(of(k).contains(&Command::SurfaceBo { surface: n, anchor: 0, depth_bits: 0, stencil_bits: 0, samples: 0 }));
        assert!(of(k).contains(&Command::SurfaceColor { surface: n, buffer: 1 }));
    }
    assert_eq!(w.gbm_calls().iter().filter(|c| matches!(c, Call::GbmPrepare { .. })).count(), 1);
    // c1's executor detaches the handed-over frame too (ruling F19),
    // first in its next submission, before any bind.
    assert_eq!(w.drv.make_current(&mut w.dev, dpy, NO_HANDLE, NO_HANDLE, c1), T);
    gles::flush(&mut w);
    let submits = w.submits();
    let last_c1 = submits.iter().rev().find(|(c, _, _)| *c == k1).unwrap();
    assert_eq!(last_c1.1[0], Command::SurfaceColor { surface: n, buffer: SURFACE_COLOR_NONE });
}

#[test]
fn retirement_capsule_globally_reachable() {
    let mut w = W::new();
    let dpy = w.display();
    let config = window::window_config(4);
    let s = w.window(dpy, config);
    let used = native::used_capsules_for_test();
    assert_eq!(used.len(), 1);
    let (capsule, fields) = used[0];
    assert_eq!(fields, native::GbmRetirement { live: WINDOW as *mut _, retired: core::ptr::null_mut() });
    assert!(native::capsule_addresses_for_test().contains(&capsule));
    // Destroying the surface releases the lease through that capsule, once
    // the driver lock is released (Task 9 review M4): libgbm may run the
    // program's BO callbacks. The node stays in the list, free, and the
    // next window reuses it.
    assert_eq!(gles::call(&mut w, |d, dev| {
        let destroyed = d.destroy_surface(dev, dpy, s);
        assert!(!dev.log().iter().any(|c| matches!(c, Call::GbmReleasePending { .. })), "not under the lock");
        destroyed
    }), T);
    assert_eq!(w.gbm_calls().last(), Some(&Call::GbmReleasePending { live: WINDOW }));
    assert!(native::used_capsules_for_test().is_empty());
    assert!(native::capsule_addresses_for_test().contains(&capsule));
    w.window(dpy, config);
    assert_eq!(native::used_capsules_for_test()[0].0, capsule);
}

#[test]
fn fork_child_releases_inherited_window_lease() {
    let (mut w, _, _, _) = W::current();
    let before = w.gbm_calls().len();
    // The child handler makes no libgbm call.
    w.drv.reset_after_fork();
    assert_eq!(w.gbm_calls().len(), before);
    // The first entry marks the inherited lease under the lock, and its
    // sweep releases it once the lock is released, once.
    native::adopt_inherited();
    assert_eq!(w.gbm_calls().len(), before);
    native::release_requested(&mut w.dev, true);
    assert_eq!(w.gbm_calls()[before..], [Call::GbmReleasePending { live: WINDOW }]);
    assert!(!w.fake().owned);
    native::adopt_inherited();
    native::release_requested(&mut w.dev, true);
    assert_eq!(w.gbm_calls().len(), before + 1);
    assert!(native::used_capsules_for_test().is_empty());
}

#[test]
fn window_queries_make_no_device_calls() {
    let (mut w, dpy, c, s) = W::current();
    let calls = w.dev.calls();
    let mut v = 0;
    for _ in 0..3 {
        assert_eq!(w.drv.query_surface(dpy, s, EGL_HEIGHT, Some(&mut v)), T);
        assert_eq!(v, 2);
        assert_eq!(w.drv.query_surface(dpy, s, EGL_SWAP_BEHAVIOR, Some(&mut v)), T);
        assert_eq!(w.drv.query_context(dpy, c, EGL_CONFIG_ID, Some(&mut v)), T);
        assert_eq!(v, 4);
        assert_eq!(w.drv.get_current_display(), dpy);
        assert_eq!(gles::get(&mut w, gles::GL_ALPHA_BITS).unwrap().integers().0[0], 0);
    }
    assert_eq!(w.dev.calls(), calls);
}

#[test]
fn window_draws_list_only_through_the_alias() {
    // Every window BO entry names the display's alias, never libgbm's own
    // device fd (G9).
    let (mut w, dpy, _, s) = W::current();
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    for (_, _, buffers) in w.submits() {
        for b in buffers.iter().filter(|b| b.access & KGPU_ACCESS_BO != 0) {
            assert_eq!(b.fd, ALIAS);
        }
    }
    let _ = DEVICE_FD;
}

#[test]
fn make_current_flushes_draws_before_another_context_swaps_the_frame() {
    // Task 9 review I1, EGL 1.5 §3.7.3: thread 1's context A clears the
    // window, reserving frame X, then switches A to a pbuffer. Thread 2's
    // context B takes the window, draws and swaps X to the display. A's
    // clear into X must reach the ring before that swap, or it would land
    // in a front the display already shows.
    use std::sync::Mutex;
    let (mut w, dpy, a, s) = W::current();
    let config = window::window_config(4);
    let p = w.drv.create_pbuffer_surface(dpy, config, &[EGL_WIDTH, 4, EGL_HEIGHT, 2, EGL_NONE]);
    assert_ne!(p, NO_HANDLE);
    let b = w.context(dpy, config);
    let ka = w.drv.contexts[&a].kgpu;
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.drv.make_current(&mut w.dev, dpy, p, p, a), T);
    let m = Mutex::new(w);
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let mut g = m.lock().unwrap();
                let g = &mut *g;
                assert_eq!(g.drv.make_current(&mut g.dev, dpy, s, s, b), T);
                gles::clear(g, GL_COLOR_BUFFER_BIT);
                assert_eq!(g.swap(dpy, s), T);
            })
            .join()
            .unwrap();
    });
    let w = m.into_inner().unwrap();
    let log = w.dev.log();
    let a_clear = log.iter().position(|c| {
        matches!(c, Call::Submit { context, commands, .. }
            if *context == ka && commands.iter().any(|c| matches!(c, Command::Clear { .. })))
    });
    let finish = log.iter().position(|c| matches!(c, Call::GbmFinish { accepted: true, .. })).unwrap();
    assert!(a_clear.is_some_and(|i| i < finish), "A's clear is submitted before the swap hands X over: {log:?}");
}

#[test]
fn pending_capsule_release_retried_by_the_next_entry() {
    // Task 9 review M3: a release that leaves the ring retired but pending
    // (libgbm could not finish it yet) keeps its capsule marked, and the
    // parent's next entry retries it until both fields clear.
    let mut w = W::new();
    let dpy = w.display();
    let s = w.window(dpy, window::window_config(4));
    w.dev.gbm.stall_retirements = 1;
    assert_eq!(gles::call(&mut w, |d, dev| d.destroy_surface(dev, dpy, s)), T);
    let used = native::used_capsules_for_test();
    assert_eq!(used.len(), 1, "still pending");
    assert_eq!(used[0].1.live, core::ptr::null_mut());
    assert_ne!(used[0].1.retired, core::ptr::null_mut());
    // A GL entry does not retry it (Task 10 review M3): it would take
    // libgbm's surface mutex on every GL call.
    gles::call(&mut w, |_, _| ());
    assert_eq!(native::used_capsules_for_test().len(), 1);
    assert_eq!(w.gbm_calls().iter().filter(|c| matches!(c, Call::GbmReleasePending { .. })).count(), 1);
    // The next EGL entry retries it.
    assert_eq!(gles::call_egl(&mut w, |d, _| d.get_current_context()), NO_HANDLE);
    assert!(native::used_capsules_for_test().is_empty());
    assert_eq!(w.gbm_calls().iter().filter(|c| matches!(c, Call::GbmReleasePending { .. })).count(), 2);
}

// --- Multisampled windows: configs 7-12, twins of 1-6 ---

const ES3: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];

impl W {
    /// A GBM display with an OpenGL ES 3.0 context current on the 4x2
    /// window through window config `id`.
    fn current_es3(id: EGLint) -> (Self, usize, usize, usize) {
        let mut w = W::new();
        let dpy = w.display();
        let config = window::window_config(id);
        let c = w.drv.create_context(&mut w.dev, dpy, config, NO_HANDLE, &ES3);
        assert_ne!(c, NO_HANDLE, "error {:#x}", thread::get_error());
        let s = w.window(dpy, config);
        assert_eq!(w.drv.make_current(&mut w.dev, dpy, s, s, c), T);
        (w, dpy, c, s)
    }

    /// Every command submitted so far, flushing the current context first.
    fn sent(&mut self) -> Vec<Command> {
        gles::flush(self);
        self.submits().into_iter().flat_map(|(_, commands, _)| commands).collect()
    }
}

fn int(w: &mut W, pname: GLenum) -> i32 {
    gles::get(w, pname).expect("a value").integers().0[0]
}

/// A framebuffer object of one single-sampled `format` renderbuffer at
/// `point`, 4x2 like the window, bound for drawing.
fn draw_fbo(w: &mut W, format: GLenum, point: GLenum) -> GLuint {
    use crate::gles::es3::GL_DRAW_FRAMEBUFFER;
    let (mut fbo, mut rb) = (0, 0);
    unsafe {
        gles::gen_framebuffers(w, 1, &mut fbo);
        gles::gen_renderbuffers(w, 1, &mut rb);
    }
    gles::state(w, |s| s.bind_renderbuffer(gles::GL_RENDERBUFFER, rb)).unwrap();
    gles::renderbuffer_storage(w, gles::GL_RENDERBUFFER, format, 4, 2);
    gles::state(w, |s| s.bind_framebuffer(GL_DRAW_FRAMEBUFFER, fbo)).unwrap();
    gles::framebuffer_renderbuffer(w, GL_DRAW_FRAMEBUFFER, point, gles::GL_RENDERBUFFER, rb);
    assert_eq!(gles::get_error(w), GL_NO_ERROR);
    fbo
}

fn position(commands: &[Command], f: impl Fn(&Command) -> bool) -> usize {
    commands.iter().position(f).expect("the command was sent")
}

#[test]
fn multisampled_twins_follow_the_window_configs() {
    // IDs 1-6 keep every attribute; 7-12 are their twins with one
    // multisample buffer of 4 samples, windows only, and no preserved bit.
    let mut w = W::new();
    let dpy = w.display();
    let attr = |w: &mut W, id: EGLint, a: EGLint| {
        let mut v = -1;
        assert_eq!(w.drv.get_config_attrib(dpy, window::window_config(id), a, Some(&mut v)), T);
        v
    };
    let same = [
        EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE, EGL_ALPHA_SIZE, EGL_BUFFER_SIZE, EGL_DEPTH_SIZE,
        EGL_STENCIL_SIZE, EGL_NATIVE_VISUAL_ID, EGL_RENDERABLE_TYPE, EGL_CONFORMANT, EGL_CONFIG_CAVEAT,
    ];
    for id in 1..=6 {
        assert_eq!((attr(&mut w, id, EGL_SAMPLE_BUFFERS), attr(&mut w, id, EGL_SAMPLES)), (0, 0), "config {id}");
        assert_eq!(attr(&mut w, id, EGL_SURFACE_TYPE), EGL_WINDOW_BIT | EGL_PBUFFER_BIT, "config {id}");
        let twin = id + 6;
        assert_eq!(attr(&mut w, twin, EGL_CONFIG_ID), twin);
        assert_eq!((attr(&mut w, twin, EGL_SAMPLE_BUFFERS), attr(&mut w, twin, EGL_SAMPLES)), (1, 4), "config {twin}");
        assert_eq!(attr(&mut w, twin, EGL_SURFACE_TYPE), EGL_WINDOW_BIT, "config {twin}");
        for a in same {
            assert_eq!(attr(&mut w, twin, a), attr(&mut w, id, a), "config {twin} attribute {a:#x}");
        }
    }
    // Choosing, for OpenGL ES 2.0 (EGL_RENDERABLE_TYPE's default is
    // OpenGL ES 1.x, which no config offers).
    let choose = |w: &mut W, list: &[EGLint]| {
        let mut full = std::vec![EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT];
        full.extend_from_slice(list);
        let (mut out, mut n) = ([0usize; 16], 0);
        assert_eq!(w.drv.choose_config(dpy, &full, Some(&mut out), Some(&mut n)), T);
        out[..n as usize].to_vec()
    };
    let twins = [10, 11, 12, 7, 8, 9].map(window::window_config);
    assert_eq!(choose(&mut w, &[EGL_SAMPLES, 4, EGL_NONE]), twins);
    assert_eq!(choose(&mut w, &[EGL_SAMPLE_BUFFERS, 1, EGL_NONE]), twins);
    assert_eq!(choose(&mut w, &[EGL_SAMPLE_BUFFERS, 1, EGL_SAMPLES, 1, EGL_NONE]), twins);
    assert_eq!(choose(&mut w, &[EGL_SAMPLES, 5, EGL_NONE]), []);
    assert_eq!(choose(&mut w, &[EGL_SAMPLES, 4, EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_NONE]), []);
    // A request that names no samples still gets today's first config,
    // and a request for 8-bit alpha and 24-bit depth its single-sampled
    // configs before their twins.
    assert_eq!(choose(&mut w, &[EGL_NONE])[0], window::window_config(4));
    let alpha_depth = [EGL_ALPHA_SIZE, 8, EGL_DEPTH_SIZE, 24, EGL_NONE];
    assert_eq!(choose(&mut w, &alpha_depth), [2, 3, 8, 9].map(window::window_config));
}

#[test]
fn multisampled_window_surfaces_are_windows_only_and_destroy_their_buffers() {
    let (mut w, dpy, _, s) = W::current_es3(12);
    // No pbuffer of a twin.
    let p = w.drv.create_pbuffer_surface(dpy, window::window_config(12), &[EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE]);
    assert_eq!(p, NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
    // A swap destroys the color buffer, as for every window, and the
    // resolve is the implementation's (no box filter).
    let mut v = 0;
    assert_eq!(w.drv.query_surface(dpy, s, EGL_SWAP_BEHAVIOR, Some(&mut v)), T);
    assert_eq!(v, EGL_BUFFER_DESTROYED);
    assert_eq!(w.drv.surface_attrib(dpy, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED), F);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
    assert_eq!(w.drv.surface_attrib(dpy, s, EGL_MULTISAMPLE_RESOLVE, EGL_MULTISAMPLE_RESOLVE_BOX), F);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
}

#[test]
fn multisampled_window_draws_into_samples_and_resolves_at_swap() {
    use crate::gles::{GL_SAMPLE_BUFFERS, GL_SAMPLES};
    let (mut w, dpy, _, s) = W::current_es3(12);
    let n = w.drv.surface(s).unwrap().name();
    // The default framebuffer is multisampled (ES 3.0.6 §4.4.4.2).
    assert_eq!((int(&mut w, GL_SAMPLE_BUFFERS), int(&mut w, GL_SAMPLES)), (1, 4));
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    assert_eq!(w.swap(dpy, s), T);
    let submits = w.submits();
    assert_eq!(submits.len(), 1);
    let (_, commands, buffers) = &submits[0];
    // Registered with its samples, depth and stencil.
    assert_eq!(commands[0], Command::SurfaceBo { surface: n, anchor: 0, depth_bits: 24, stencil_bits: 8, samples: 4 });
    // The clear goes to the samples; the swap resolves them into the
    // frame, then detaches the frame it hands over.
    let clear = position(commands, |c| matches!(c, Command::Clear { .. }));
    let resolve = position(commands, |c| *c == Command::SurfaceResolve { surface: n });
    assert!(clear < resolve);
    assert_eq!(commands[resolve + 1], Command::SurfaceColor { surface: n, buffer: SURFACE_COLOR_NONE });
    assert_eq!(commands.len(), resolve + 2);
    assert_eq!(buffers, &[bo(10, KGPU_ACCESS_READ), bo(11, KGPU_ACCESS_WRITE)]);
    assert_eq!(w.fake().lock_front(), Some(11));
    // A framebuffer object of its own is single-sampled.
    draw_fbo(&mut w, crate::gles::es3::GL_RGBA8, gles::GL_COLOR_ATTACHMENT0);
    assert_eq!((int(&mut w, GL_SAMPLE_BUFFERS), int(&mut w, GL_SAMPLES)), (0, 0));
}

#[test]
fn single_sampled_window_never_resolves() {
    let (mut w, dpy, _, s) = W::current_es3(6);
    assert_eq!((int(&mut w, gles::GL_SAMPLE_BUFFERS), int(&mut w, gles::GL_SAMPLES)), (0, 0));
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    let mut pixel = [0u8; 4];
    unsafe { gles::read_pixels(&mut w, 0, 0, 1, 1, gles::GL_RGBA, gles::GL_UNSIGNED_BYTE, pixel.as_mut_ptr()) };
    assert_eq!(w.swap(dpy, s), T);
    let commands = w.sent();
    assert!(!commands.iter().any(|c| matches!(c, Command::SurfaceResolve { .. })));
    assert!(commands.iter().any(|c| matches!(c, Command::SurfaceBo { samples: 0, .. })));
}

#[test]
fn multisampled_window_reads_and_copies_resolve_first() {
    // ES 3.0.6 §4.3.2 and §3.8.5 refuse reads and copies of a multisampled
    // framebuffer object only; the default framebuffer's are of its
    // resolved samples (EGL 1.5 §3.4).
    let (mut w, _, _, s) = W::current_es3(12);
    let n = w.drv.surface(s).unwrap().name();
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    let mut pixels = [0u8; 4 * 8];
    unsafe { gles::read_pixels(&mut w, 0, 0, 4, 2, gles::GL_RGBA, gles::GL_UNSIGNED_BYTE, pixels.as_mut_ptr()) };
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    let mut texture = 0;
    unsafe { gles::gen_textures(&mut w, 1, &mut texture) };
    gles::state(&mut w, |st| st.bind_texture(gles::GL_TEXTURE_2D, texture)).unwrap();
    gles::copy_tex_image_2d(&mut w, gles::GL_TEXTURE_2D, 0, gles::GL_RGB, 0, 0, 4, 2, 0);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    gles::copy_tex_sub_image_2d(&mut w, gles::GL_TEXTURE_2D, 0, 0, 0, 1, 0, 2, 2);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    let commands = w.sent();
    let resolves: Vec<usize> = commands
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (*c == Command::SurfaceResolve { surface: n }).then_some(i))
        .collect();
    let read = position(&commands, |c| matches!(c, Command::ReadPixels { .. }));
    let copy = position(&commands, |c| matches!(c, Command::TextureCopy(t) if t.flip_y));
    let sub = position(&commands, |c| matches!(c, Command::TextureCopySub(t) if t.flip_y));
    // One resolve before each, after the clear.
    let clear = position(&commands, |c| matches!(c, Command::Clear { .. }));
    assert_eq!(resolves.len(), 3, "{commands:?}");
    assert!(clear < resolves[0] && resolves[0] < read && read < resolves[1]);
    assert!(resolves[1] < copy && copy < resolves[2] && resolves[2] < sub);
    // A multisampled framebuffer object is still refused.
    use crate::gles::es3::{GL_READ_FRAMEBUFFER, GL_RGBA8};
    let (mut fbo, mut rb) = (0, 0);
    unsafe {
        gles::gen_framebuffers(&mut w, 1, &mut fbo);
        gles::gen_renderbuffers(&mut w, 1, &mut rb);
    }
    gles::state(&mut w, |st| st.bind_renderbuffer(gles::GL_RENDERBUFFER, rb)).unwrap();
    gles::renderbuffer_storage_multisample(&mut w, gles::GL_RENDERBUFFER, 4, GL_RGBA8, 4, 2);
    gles::state(&mut w, |st| st.bind_framebuffer(GL_READ_FRAMEBUFFER, fbo)).unwrap();
    gles::framebuffer_renderbuffer(&mut w, GL_READ_FRAMEBUFFER, gles::GL_COLOR_ATTACHMENT0, gles::GL_RENDERBUFFER, rb);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    unsafe { gles::read_pixels(&mut w, 0, 0, 1, 1, gles::GL_RGBA, gles::GL_UNSIGNED_BYTE, pixels.as_mut_ptr()) };
    assert_eq!(gles::get_error(&mut w), gles::GL_INVALID_OPERATION);
    gles::copy_tex_image_2d(&mut w, gles::GL_TEXTURE_2D, 0, gles::GL_RGB, 0, 0, 1, 1, 0);
    assert_eq!(gles::get_error(&mut w), gles::GL_INVALID_OPERATION);
}

#[test]
fn multisampled_window_blits_resolve_out_and_refuse_in() {
    use crate::gles::es3::{GL_DEPTH24_STENCIL8, GL_DRAW_FRAMEBUFFER, GL_READ_FRAMEBUFFER, GL_RGBA8};
    use crate::gles::{GL_DEPTH_BUFFER_BIT, GL_INVALID_OPERATION, GL_NEAREST, GL_STENCIL_BUFFER_BIT};
    let (mut w, _, _, s) = W::current_es3(12);
    let n = w.drv.surface(s).unwrap().name();
    gles::clear(&mut w, GL_COLOR_BUFFER_BIT);
    let fbo = draw_fbo(&mut w, GL_RGBA8, gles::GL_COLOR_ATTACHMENT0);
    let from = w.sent().len();
    // Out of the window, rectangle for rectangle: a resolve. The window
    // is stored top row first, so the executor resolves into an image of
    // the window's own format (RGB8) and flips that copy.
    gles::blit_framebuffer(&mut w, [0, 0, 4, 2], [0, 0, 4, 2], GL_COLOR_BUFFER_BIT, GL_NEAREST);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    let commands = w.sent()[from..].to_vec();
    let blit = commands.iter().find_map(|c| if let Command::BlitFramebuffer(b) = c { Some(*b) } else { None }).unwrap();
    assert_eq!((blit.read, blit.src, blit.dst), (0, [0, 2, 4, 0], [0, 0, 4, 2]));
    let resolve = kgpu_stream::BlitResolve { width: 4, height: 2, color: kgpu_stream::fb::RGB8, depth: 0, stencil: 0 };
    assert_eq!(blit.resolve, resolve);
    // The blit reads the samples themselves: no resolve into the frame.
    assert!(!commands.iter().any(|c| *c == Command::SurfaceResolve { surface: n }));
    // Other rectangles are refused (§4.3.3), as is a blit into the
    // multisampled window.
    gles::blit_framebuffer(&mut w, [0, 0, 2, 2], [0, 0, 4, 2], GL_COLOR_BUFFER_BIT, GL_NEAREST);
    assert_eq!(gles::get_error(&mut w), GL_INVALID_OPERATION);
    gles::state(&mut w, |st| {
        st.bind_framebuffer(GL_READ_FRAMEBUFFER, fbo);
        st.bind_framebuffer(GL_DRAW_FRAMEBUFFER, 0);
    })
    .unwrap();
    gles::blit_framebuffer(&mut w, [0, 0, 4, 2], [0, 0, 4, 2], GL_COLOR_BUFFER_BIT, GL_NEAREST);
    assert_eq!(gles::get_error(&mut w), GL_INVALID_OPERATION);
    // Depth and stencil resolve out of it into a buffer of their format.
    gles::state(&mut w, |st| st.bind_framebuffer(GL_READ_FRAMEBUFFER, 0)).unwrap();
    draw_fbo(&mut w, GL_DEPTH24_STENCIL8, crate::gles::es3::GL_DEPTH_STENCIL_ATTACHMENT);
    let from = w.sent().len();
    let mask = GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT;
    gles::blit_framebuffer(&mut w, [0, 0, 4, 2], [0, 0, 4, 2], mask, GL_NEAREST);
    assert_eq!(gles::get_error(&mut w), GL_NO_ERROR);
    let commands = w.sent()[from..].to_vec();
    let blit = commands.iter().find_map(|c| if let Command::BlitFramebuffer(b) = c { Some(*b) } else { None }).unwrap();
    let ds = kgpu_stream::tex::DEPTH24_STENCIL8;
    assert_eq!(blit.resolve, kgpu_stream::BlitResolve { width: 4, height: 2, color: 0, depth: ds, stencil: ds });
}

#[test]
fn a_gbm_bo_is_a_native_pixmap_of_its_display() {
    use super::image::{EGL_IMAGE_PRESERVED_KHR, EGL_LINUX_DMA_BUF_EXT, EGL_NATIVE_PIXMAP_KHR};
    use super::native::GbmBo;
    const BO: usize = 0x9000;
    const CPU_BO: usize = 0x9100;
    let mut w = W::new();
    let dpy = w.display();
    let bo = |fd| GbmBo { fd, width: 64, height: 64, format: XRGB, offset: 0, stride: 256, modifier: 0 };
    let (fd, cpu_fd) = (w.dev.add_dmabuf(7, false, true), w.dev.add_dmabuf(8, true, true));
    w.dev.gbm.bos.insert(BO, bo(fd));
    w.dev.gbm.bos.insert(CPU_BO, bo(cpu_fd));
    let pixmap = EGL_NATIVE_PIXMAP_KHR as EGLenum;
    let preserved = [EGL_IMAGE_PRESERVED_KHR as EGLAttrib, 1, EGL_NONE as EGLAttrib];

    let image = w.drv.create_image(&mut w.dev, dpy, NO_HANDLE, pixmap, BO, &preserved);
    assert_ne!(image, NO_HANDLE, "error {:#x}", thread::get_error());
    let i = w.drv.image(image).unwrap();
    assert_eq!((i.width, i.height, i.fourcc, i.rgb_only), (64, 64, XRGB, true));
    // The exported fd was the driver's to close.
    assert!(w.dev.log().contains(&Call::FdClose { fd }));

    let mut refused = |w: &mut W, dpy, ctx, target, bo, attribs: &[EGLAttrib]| {
        assert_eq!(w.drv.create_image(&mut w.dev, dpy, ctx, target, bo, attribs), NO_HANDLE);
        thread::get_error()
    };
    assert_eq!(refused(&mut w, dpy, NO_HANDLE, pixmap, 0, &[]), EGL_BAD_PARAMETER);
    assert_eq!(refused(&mut w, dpy, NO_HANDLE, pixmap, BO, &[EGL_WIDTH as EGLAttrib, 64]), EGL_BAD_PARAMETER);
    let context = w.context(dpy, window::window_config(4));
    assert_eq!(refused(&mut w, dpy, context, pixmap, BO, &[]), EGL_BAD_CONTEXT);
    // G10 holds for a pixmap too, and its fd is still closed.
    assert_eq!(refused(&mut w, dpy, NO_HANDLE, pixmap, CPU_BO, &[]), EGL_BAD_MATCH);
    assert!(w.dev.log().contains(&Call::FdClose { fd: cpu_fd }));
    assert_eq!(refused(&mut w, dpy, NO_HANDLE, EGL_LINUX_DMA_BUF_EXT as EGLenum, BO, &[]), EGL_BAD_PARAMETER);
    // The surfaceless display has no native pixmaps.
    assert_eq!(w.drv.initialize(&mut w.dev, DISPLAY, None, None), T);
    assert_eq!(refused(&mut w, DISPLAY, NO_HANDLE, pixmap, BO, &[]), EGL_BAD_PARAMETER);
}
