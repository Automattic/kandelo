//! EGL on GBM over the fake libgbm (`FakeDevice::gbm`): displays, the six
//! window configs, window surfaces, frame reservation, swaps and fork
//! (slice 5 Task 9).

use super::*;
use crate::gles::{self, GL_COLOR_BUFFER_BIT, GL_NO_ERROR, Gpu};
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
                Call::Submit { context, commands, buffers, .. } if !commands.is_empty() => {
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
fn six_configs_on_gbm_three_surfaceless() {
    let mut w = W::new();
    let dpy = w.display();
    assert_eq!(w.drv.initialize(&mut w.dev, DISPLAY, None, None), T);
    let ids = |w: &mut W, dpy: usize| {
        let (mut configs, mut n) = ([0usize; 8], 0);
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
    assert_eq!(ids(&mut w, dpy), [1, 2, 3, 4, 5, 6]);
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
    let (mut chosen, mut n) = ([0usize; 8], 0);
    let rgb = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE];
    assert_eq!(w.drv.choose_config(dpy, &rgb, Some(&mut chosen), Some(&mut n)), T);
    // The RGB8 configs, smaller buffer size first, then the RGBA8 ones.
    assert_eq!(n, 6);
    assert_eq!(chosen[0], c4);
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
    assert_eq!(commands[0], Command::SurfaceBo { surface: n, anchor: 0, depth_bits: 0, stencil_bits: 0 });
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
        assert!(of(k).contains(&Command::SurfaceBo { surface: n, anchor: 0, depth_bits: 0, stencil_bits: 0 }));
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
