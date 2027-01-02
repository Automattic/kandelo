//! EGL on Wayland over the fake libwayland (`FakeDevice::wl`): displays,
//! window surfaces, frame reservation without the driver lock, the swap
//! with frame callbacks, retargets and resizes, drains and fork (slice 5
//! Task 10).

use super::*;
use crate::gles::{self, GL_COLOR_BUFFER_BIT, GL_NO_ERROR, Gpu};
use crate::kgpu::{Buffer, Call, Device, DRIVER_LOCK_HELD, FakeDevice, FakeWlWindow, KGPU_ACCESS_READ, KGPU_ACCESS_WRITE};
use kgpu_stream::{Command, SURFACE_COLOR_NONE};
use std::vec::Vec;
use wasm_posix_shared::kgpu::KGPU_ACCESS_BO;

const T: EGLBoolean = EGL_TRUE as EGLBoolean;
const F: EGLBoolean = EGL_FALSE as EGLBoolean;
const ES2: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE];
const WL_DISPLAY: usize = 0x3000;
const WL_WINDOW: usize = 0x4000;
/// The fake window's allocation fd, idle back and first front.
const FD: i32 = 50;
const BACK: u32 = 20;
const FRONT: u32 = 21;

/// The driver over the fake, with the lock modeled: `locked` marks
/// `DRIVER_LOCK_HELD`, which the fake's blocking hooks record.
struct L {
    drv: Driver,
    dev: FakeDevice,
}

impl Gpu for L {
    type Dev = FakeDevice;
    fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
        DRIVER_LOCK_HELD.with(|held| held.set(true));
        let out = f(&mut self.drv, &mut self.dev);
        DRIVER_LOCK_HELD.with(|held| held.set(false));
        out
    }
    fn wait(&mut self, kgpu: u32, seqno: u64) -> core::result::Result<(), i32> {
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

impl L {
    /// libwayland linked, with one connection and a 4x2 window.
    fn new() -> Self {
        let mut l = L { drv: Driver::new(), dev: FakeDevice::new() };
        l.dev.wl.linked = true;
        l.dev.wl.displays.insert(WL_DISPLAY, 91);
        l.dev.wl.windows.insert(WL_WINDOW, FakeWlWindow::new(4, 2));
        l
    }

    fn display(&mut self) -> usize {
        let dpy = self.drv.get_platform_display(&mut self.dev, EGL_PLATFORM_WAYLAND_KHR as EGLenum, WL_DISPLAY, &[]);
        assert_ne!(dpy, NO_HANDLE, "error {:#x}", thread::get_error());
        assert_eq!(self.drv.initialize(&mut self.dev, dpy, None, None), T);
        dpy
    }

    /// An RGB8 (config 4) context current on the window, through the
    /// entry path (`gles::call`).
    fn current() -> (Self, usize, usize, usize) {
        let mut l = L::new();
        let dpy = l.display();
        let config = window::wayland_config(4);
        let c = l.drv.create_context(&mut l.dev, dpy, config, NO_HANDLE, &ES2);
        assert_ne!(c, NO_HANDLE);
        let s = l.drv.create_window_surface(&mut l.dev, dpy, config, WL_WINDOW, &[]);
        assert_ne!(s, NO_HANDLE, "error {:#x}", thread::get_error());
        assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, s, s, c)), T);
        (l, dpy, c, s)
    }

    fn swap(&mut self, dpy: usize, s: usize) -> EGLBoolean {
        window::swap_buffers(self, dpy, s)
    }

    fn fake(&mut self) -> &mut FakeWlWindow {
        self.dev.wl.windows.get_mut(&WL_WINDOW).unwrap()
    }

    /// The Wayland hook and client calls, in order.
    fn wl_calls(&self) -> Vec<Call> {
        self.dev.log().iter().filter(|c| format!("{c:?}").starts_with("Wl")).cloned().collect()
    }

    fn submits(&self) -> Vec<(Vec<Command>, Vec<Buffer>)> {
        self.dev
            .log()
            .iter()
            .filter_map(|c| match c {
                Call::Submit { commands, buffers, .. } if !crate::kgpu::is_probe(commands) => {
                    Some((commands.clone(), buffers.clone()))
                }
                _ => None,
            })
            .collect()
    }
}

fn bo(fd: i32, handle: u32, access: u32) -> Buffer {
    Buffer { addr: 0, len: 0, access: access | KGPU_ACCESS_BO, fd, handle }
}

fn diags() -> Vec<String> {
    crate::sys::take_diagnostics()
}

#[test]
fn wayland_platform_display() {
    let mut l = L::new();
    let wayland = EGL_PLATFORM_WAYLAND_KHR as EGLenum;
    let a = l.drv.get_platform_display(&mut l.dev, wayland, WL_DISPLAY, &[]);
    assert!(a >= GBM_DISPLAY_BASE);
    // The same connection is the same display, through either entry.
    assert_eq!(l.drv.get_platform_display(&mut l.dev, wayland, WL_DISPLAY, &[]), a);
    assert_eq!(l.drv.get_display(&mut l.dev, WL_DISPLAY), a);
    // One the hook refuses: EGL_BAD_PARAMETER, or EGL_NO_DISPLAY with no
    // error from eglGetDisplay (§3.2).
    assert_eq!(l.drv.get_platform_display(&mut l.dev, wayland, 0x9999, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_PARAMETER);
    assert_eq!(l.drv.get_display(&mut l.dev, 0x9999), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_SUCCESS);
    assert_eq!(l.drv.get_platform_display(&mut l.dev, wayland, WL_DISPLAY, &[EGL_NONE as EGLAttrib + 1, 0]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_ATTRIBUTE);
    // Initializing takes no alias: frames are listed with their own file.
    assert_eq!(l.drv.initialize(&mut l.dev, a, None, None), T);
    assert!(!l.dev.log().iter().any(|c| matches!(c, Call::GbmAcquireFd { .. })));
    // Without libwayland linked the platform is not supported, and no
    // hook is called.
    let mut l = L::new();
    l.dev.wl.linked = false;
    assert_eq!(l.drv.get_platform_display(&mut l.dev, wayland, WL_DISPLAY, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_PARAMETER);
    assert_eq!(l.drv.get_display(&mut l.dev, WL_DISPLAY), NO_HANDLE);
    assert!(l.wl_calls().is_empty());
}

#[test]
fn wayland_window_surface_takes_the_back_as_anchor() {
    let mut l = L::new();
    let dpy = l.display();
    // libwayland-egl's frames are XBGR8888: an alpha config makes no
    // window (review M1), so it is refused before any hook runs.
    assert_eq!(l.drv.create_window_surface(&mut l.dev, dpy, window::wayland_config(1), WL_WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
    assert!(!l.wl_calls().iter().any(|c| matches!(c, Call::WlAcquire { .. })));
    // A GBM display's config is not this display's.
    assert_eq!(l.drv.create_window_surface(&mut l.dev, dpy, window::window_config(4), WL_WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_CONFIG);
    let s = l.drv.create_window_surface(&mut l.dev, dpy, window::wayland_config(4), WL_WINDOW, &[]);
    assert_ne!(s, NO_HANDLE);
    // The acquire's metadata frame is ended at once, and the frame-callback
    // queue is made.
    assert_eq!(l.wl_calls(), [
        Call::WlDisplayMetadata { native: WL_DISPLAY },
        Call::WlAcquire { window: WL_WINDOW },
        Call::WlFinish { lease: WL_WINDOW, present: false },
        Call::WlSurfaceHold { window: WL_WINDOW },
        Call::WlFramesCreate { display: WL_DISPLAY, window: WL_WINDOW },
    ]);
    assert!(!l.fake().active, "a resize is not refused");
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 4);
    assert_eq!(l.drv.query_surface(dpy, s, EGL_HEIGHT, Some(&mut v)), T);
    assert_eq!(v, 2);
    // One EGL surface per native window (§3.5.1); an unknown window.
    assert_eq!(l.drv.create_window_surface(&mut l.dev, dpy, window::wayland_config(4), WL_WINDOW, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_ALLOC);
    assert_eq!(l.drv.create_window_surface(&mut l.dev, dpy, window::wayland_config(4), 0x7777, &[]), NO_HANDLE);
    assert_eq!(thread::get_error(), EGL_BAD_NATIVE_WINDOW);
}

#[test]
fn wayland_configs_offer_windows_only_without_alpha() {
    // Review M1: a chooser asking for a window with alpha gets nothing,
    // truthfully; one asking for a window gets the alpha-less configs,
    // whose native visual is the frames' XBGR8888.
    let mut l = L::new();
    let dpy = l.display();
    let mut n = 0;
    let want = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_ALPHA_SIZE, 8, EGL_NONE];
    assert_eq!(l.drv.choose_config(dpy, &want, None, Some(&mut n)), T);
    assert_eq!(n, 0);
    let mut out = [0usize; 16];
    let want = [EGL_SURFACE_TYPE, EGL_WINDOW_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_NONE];
    assert_eq!(l.drv.choose_config(dpy, &want, Some(&mut out), Some(&mut n)), T);
    // The three window configs, then their multisampled twins, IDs 7-9.
    assert_eq!(n, 6);
    assert_eq!(&out[..6], [4, 5, 6, 7, 8, 9].map(window::wayland_config));
    for (i, &config) in out[..6].iter().enumerate() {
        let attr = |l: &mut L, a: EGLint| {
            let mut v = -1;
            assert_eq!(l.drv.get_config_attrib(dpy, config, a, Some(&mut v)), T);
            v
        };
        assert_eq!((attr(&mut l, EGL_ALPHA_SIZE), attr(&mut l, EGL_NATIVE_VISUAL_ID)), (0, config::DRM_FORMAT_XBGR8888));
        // The twins have 4 samples and make windows only.
        let (samples, surface_type) = if i < 3 { (0, EGL_WINDOW_BIT | EGL_PBUFFER_BIT) } else { (4, EGL_WINDOW_BIT) };
        assert_eq!((attr(&mut l, EGL_SAMPLES), attr(&mut l, EGL_SURFACE_TYPE)), (samples, surface_type));
    }
    // The alpha configs still make pbuffers.
    let want = [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES2_BIT, EGL_ALPHA_SIZE, 8, EGL_NONE];
    assert_eq!(l.drv.choose_config(dpy, &want, None, Some(&mut n)), T);
    assert_eq!(n, 3);
}

#[test]
fn frame_reserved_at_first_color_use() {
    let (mut l, _, _, _) = L::current();
    let presents = |l: &L| l.wl_calls().iter().filter(|c| matches!(c, Call::WlPreparePresent { .. })).count();
    // Not at make-current, nor at a state call.
    assert_eq!(presents(&l), 0);
    gles::clear_color(&mut l, 1.0, 0.0, 0.0, 1.0);
    assert_eq!(presents(&l), 0);
    // At the first clear, once, and without the driver lock.
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(presents(&l), 1);
    assert!(l.wl_calls().contains(&Call::WlPreparePresent { lease: WL_WINDOW, locked: false }));
    assert_eq!(gles::get_error(&mut l), GL_NO_ERROR);
    gles::flush(&mut l);
    // The frame is attached before the clear, listed WRITE with the
    // window allocation's own file and handle.
    let (commands, buffers) = l.submits().pop().unwrap();
    let color = commands.iter().position(|c| matches!(c, Command::SurfaceColor { buffer, .. } if *buffer != SURFACE_COLOR_NONE));
    let clear = commands.iter().position(|c| matches!(c, Command::Clear { .. }));
    assert!(color.unwrap() < clear.unwrap());
    assert!(buffers.contains(&bo(FD, FRONT, KGPU_ACCESS_WRITE)));
    assert!(buffers.contains(&bo(FD, BACK, KGPU_ACCESS_READ)));
}

#[test]
fn swap_order_frame_wait_submit_frame_request_finish() {
    let (mut l, dpy, _, s) = L::current();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    let mark = l.dev.log().len();
    assert_eq!(l.swap(dpy, s), T);
    // The second swap: the wait for the first present's frame callback
    // (no lock), the submission, this commit's frame request, then the
    // finish that commits.
    let log = &l.dev.log()[mark..];
    let at = |f: &dyn Fn(&Call) -> bool| log.iter().position(|c| f(c)).unwrap();
    let wait = at(&|c| matches!(c, Call::WlFrameWait { callback: 1, locked: false }));
    let submit = at(&|c| matches!(c, Call::Submit { commands, .. } if !crate::kgpu::is_probe(commands)));
    let request = at(&|c| matches!(c, Call::WlFrameRequest { callback: 2 }));
    let finish = at(&|c| matches!(c, Call::WlFinish { present: true, .. }));
    assert!(wait < submit && submit < request && request < finish, "{log:?}");
    // Nothing is copied: the stream holds only the detach after the clear.
    let (commands, _) = l.submits().pop().unwrap();
    assert_eq!(commands.last(), Some(&Command::SurfaceColor { surface: l.drv.surface(s).unwrap().name(), buffer: SURFACE_COLOR_NONE }));
    assert!(!commands.iter().any(|c| matches!(c, Command::TextureCopy(_) | Command::TextureCopySub(_))));
    // Two commits of two fronts, the size of the window.
    assert_eq!(l.fake().commits, [(21, 4, 2), (22, 4, 2)]);
}

#[test]
fn failed_present_cancels_its_frame_request() {
    // Task 10 review I1: a finish that does not commit leaves the frame
    // request pending server state no commit applies, so the next swap
    // must not wait for its `done`.
    let (mut l, dpy, _, s) = L::current();
    l.dev.wl.windows.get_mut(&WL_WINDOW).unwrap().fail_presents = 1;
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), F);
    assert_eq!(thread::get_error(), EGL_BAD_SURFACE);
    assert!(l.wl_calls().contains(&Call::WlFrameCancel { callback: 1 }));
    assert!(l.dev.wl.callbacks.is_empty());
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    let mark = l.dev.log().len();
    assert_eq!(l.swap(dpy, s), T);
    let log = &l.dev.log()[mark..];
    assert!(!log.iter().any(|c| matches!(c, Call::WlFrameWait { .. })), "{log:?}");
    assert!(log.contains(&Call::WlFinish { lease: WL_WINDOW, present: true }));
    assert_eq!(l.fake().commits.len(), 1);
}

#[test]
fn swap_reserves_a_frame_no_command_did() {
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(l.swap(dpy, s), T);
    assert!(l.wl_calls().contains(&Call::WlPreparePresent { lease: WL_WINDOW, locked: false }));
    assert_eq!(l.fake().commits, [(21, 4, 2)]);
}

#[test]
fn swap_behavior_destroyed() {
    let (mut l, dpy, _, s) = L::current();
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_SWAP_BEHAVIOR, Some(&mut v)), T);
    assert_eq!(v, EGL_BUFFER_DESTROYED);
    assert_eq!(l.drv.surface_attrib(dpy, s, EGL_SWAP_BEHAVIOR, EGL_BUFFER_PRESERVED), F);
    assert_eq!(thread::get_error(), EGL_BAD_MATCH);
}

#[test]
fn window_leaves_pbuffer_attribute_queries_unmodified() {
    // EGL 1.5 §3.5.6: querying EGL_LARGEST_PBUFFER, EGL_TEXTURE_FORMAT,
    // EGL_TEXTURE_TARGET, EGL_MIPMAP_TEXTURE or EGL_MIPMAP_LEVEL of a
    // window is not an error and leaves `value` unmodified (dEQP-EGL
    // query_surface.*.window.*). Also after eglSurfaceAttrib sets a level.
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(l.drv.surface_attrib(dpy, s, EGL_MIPMAP_LEVEL, 1), T);
    for attribute in [EGL_LARGEST_PBUFFER, EGL_TEXTURE_FORMAT, EGL_TEXTURE_TARGET, EGL_MIPMAP_TEXTURE, EGL_MIPMAP_LEVEL] {
        let mut v = -42;
        assert_eq!(l.drv.query_surface(dpy, s, attribute, Some(&mut v)), T);
        assert_eq!((attribute, v, thread::get_error()), (attribute, -42, EGL_SUCCESS));
    }
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 4);
}

#[test]
fn interval_zero_skips_frame_wait() {
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(gles::call(&mut l, |d, _| d.swap_interval(dpy, 0)), T);
    for _ in 0..3 {
        gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
        assert_eq!(l.swap(dpy, s), T);
    }
    assert!(!l.wl_calls().iter().any(|c| matches!(c, Call::WlFrameRequest { .. } | Call::WlFrameWait { .. })));
    // Back to 1: the next swap requests a callback, the one after waits.
    assert_eq!(gles::call(&mut l, |d, _| d.swap_interval(dpy, 1)), T);
    assert_eq!(l.swap(dpy, s), T);
    assert_eq!(l.swap(dpy, s), T);
    assert!(l.wl_calls().contains(&Call::WlFrameWait { callback: 1, locked: false }));
}

#[test]
fn resize_mid_frame_dropped_as_recorded() {
    // Open decision 7: libwayland-egl refuses wl_egl_window_resize while a
    // frame is reserved, so a resize between a frame's first draw and its
    // swap is lost. The driver keeps the old size and writes no error.
    let (mut l, dpy, _, s) = L::current();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    diags();
    assert!(!l.fake().resize(WL_WINDOW, 8, 8), "refused while active");
    assert_eq!(l.swap(dpy, s), T);
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 4);
    assert!(l.fake().commits.iter().all(|&(_, w, h)| (w, h) == (4, 2)));
    assert!(diags().is_empty());
    assert_eq!(gles::get_error(&mut l), GL_NO_ERROR);
}

#[test]
fn retarget_reacquires_back_next_frame() {
    let (mut l, dpy, _, s) = L::current();
    let n = l.drv.surface(s).unwrap().name();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    // Between frames the resize is accepted and announced by the retarget.
    assert!(l.fake().resize(WL_WINDOW, 8, 6));
    let mark = l.dev.log().len();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    // The back is read again (prepare, then its metadata frame ended), the
    // window's executor surface is replaced with the new anchor, and the
    // frame comes from the new allocation.
    let log = &l.dev.log()[mark..];
    let prepare = log.iter().position(|c| *c == Call::WlPrepare { lease: WL_WINDOW }).unwrap();
    assert_eq!(log[prepare + 1], Call::WlFinish { lease: WL_WINDOW, present: false });
    let (commands, buffers) = l.submits().pop().unwrap();
    let destroy = commands.iter().position(|c| *c == Command::SurfaceDestroy { surface: n }).unwrap();
    let anchor = commands.iter().position(|c| matches!(c, Command::SurfaceBo { surface, .. } if *surface == n)).unwrap();
    let bind = commands.iter().position(|c| *c == Command::SurfaceBind { surface: n }).unwrap();
    assert!(destroy < anchor && anchor < bind);
    assert!(buffers.contains(&bo(FD + 1, BACK + 10, KGPU_ACCESS_READ)));
    assert!(buffers.contains(&bo(FD + 1, FRONT + 10, KGPU_ACCESS_WRITE)));
    assert_eq!(l.fake().commits.last(), Some(&(31, 8, 6)));
    // The surface and the flip take the new size.
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 8);
    assert_eq!(l.drv.query_surface(dpy, s, EGL_HEIGHT, Some(&mut v)), T);
    assert_eq!(v, 6);
    let (_, r) = current().unwrap();
    assert_eq!(l.drv.context_mut(r).unwrap().gl().flip_height(), Some(6));
    // The next frame reads nothing again.
    let prepares = l.wl_calls().iter().filter(|c| matches!(c, Call::WlPrepare { .. })).count();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    assert_eq!(l.wl_calls().iter().filter(|c| matches!(c, Call::WlPrepare { .. })).count(), prepares);
}

#[test]
fn front_of_another_allocation_is_dropped_and_the_anchor_reread() {
    // A resize the driver had not seen when it reserved (no retarget): the
    // front does not belong to the anchor's allocation, so it is dropped,
    // the anchor re-read, and the reservation made again, so the clear is
    // not lost (Task 10 review M2).
    let (mut l, dpy, _, s) = L::current();
    l.fake().stray = Some((FD + 7, 77));
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    let calls = l.wl_calls();
    let dropped = calls.iter().position(|c| *c == Call::WlFinish { lease: WL_WINDOW, present: false }).unwrap();
    let reread = calls.iter().rposition(|c| *c == Call::WlPrepare { lease: WL_WINDOW }).unwrap();
    assert!(dropped < reread, "{calls:?}");
    assert!(l.fake().active, "the second reservation holds a front");
    gles::flush(&mut l);
    let (commands, buffers) = l.submits().pop().unwrap();
    assert!(commands.iter().any(|c| matches!(c, Command::Clear { .. })));
    assert!(buffers.contains(&bo(FD, FRONT, KGPU_ACCESS_WRITE)));
    assert_eq!(l.swap(dpy, s), T);
    assert_eq!(l.fake().commits, [(21, 4, 2)]);
}

#[test]
fn resize_racing_a_draw_keeps_the_draw() {
    // Task 10 review M2: another thread resizes the window between the
    // driver's two reservation halves, so the first front is of the new
    // allocation. The driver re-reads the anchor, reserves again, and the
    // clear lands in a front of the new size.
    let (mut l, dpy, _, s) = L::current();
    l.fake().resize_at_prepare = Some((8, 6));
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(gles::get_error(&mut l), GL_NO_ERROR);
    assert!(l.fake().active, "a front of the new allocation is reserved");
    let (fd, back) = (l.fake().fd, l.fake().back);
    gles::flush(&mut l);
    let (commands, buffers) = l.submits().pop().unwrap();
    assert!(commands.iter().any(|c| matches!(c, Command::Clear { .. })));
    assert!(buffers.contains(&bo(fd, FRONT + 10, KGPU_ACCESS_WRITE)), "{buffers:?}");
    assert!(buffers.contains(&bo(fd, back, KGPU_ACCESS_READ)));
    let mut v = 0;
    assert_eq!(l.drv.query_surface(dpy, s, EGL_WIDTH, Some(&mut v)), T);
    assert_eq!(v, 8);
    assert_eq!(l.swap(dpy, s), T);
    assert_eq!(l.fake().commits, [(31, 8, 6)]);
}

#[test]
fn native_drain_runs_outside_lock() {
    let (mut l, _, _, _) = L::current();
    // libwayland-egl asks for a drain, perhaps from inside a hook the
    // driver called under its lock.
    gles::call(&mut l, |_, _| window_drain_request());
    let drains: Vec<Call> = l.wl_calls().into_iter().filter(|c| matches!(c, Call::WlDrain { .. })).collect();
    assert_eq!(drains, [Call::WlDrain { locked: false }]);
    // Served once; a drain that asks for another pass runs at the next
    // entry.
    l.dev.wl.drain_again = 1;
    gles::call(&mut l, |_, _| window_drain_request());
    gles::call(&mut l, |_, _| ());
    gles::call(&mut l, |_, _| ());
    let drains = l.wl_calls().into_iter().filter(|c| matches!(c, Call::WlDrain { .. })).count();
    assert_eq!(drains, 3);
}

fn window_drain_request() {
    native::wayland::_kandelo_egl_request_native_drain();
}

#[test]
fn unreleased_fronts_block_only_client() {
    // Review focus 2: while every front awaits wl_buffer.release, the
    // reservation dispatches libwayland-egl's private queue until one is
    // released. It runs without the driver lock, so another thread's EGL
    // and GL calls proceed meanwhile.
    use std::sync::Mutex;
    struct Shared<'a>(&'a Mutex<L>, bool);
    impl Gpu for Shared<'_> {
        type Dev = FakeDevice;
        fn locked<R>(&mut self, f: impl FnOnce(&mut Driver, &mut FakeDevice) -> R) -> R {
            let mut l = self.0.lock().unwrap();
            let l = &mut *l;
            DRIVER_LOCK_HELD.with(|held| held.set(true));
            let out = f(&mut l.drv, &mut l.dev);
            DRIVER_LOCK_HELD.with(|held| held.set(false));
            out
        }
        fn wait(&mut self, kgpu: u32, seqno: u64) -> core::result::Result<(), i32> {
            self.0.lock().unwrap().dev.wait(kgpu, seqno, -1)
        }
        fn wait_timeout(&mut self, kgpu: u32, seqno: u64, timeout_ns: i64) -> core::result::Result<(), i32> {
            self.0.lock().unwrap().dev.wait(kgpu, seqno, timeout_ns)
        }
        fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> core::result::Result<(), i32> {
            self.0.lock().unwrap().dev.fd_wait(fd, timeout_ns)
        }
        fn unlocked<R>(&mut self, f: impl FnOnce(&mut FakeDevice) -> R) -> R {
            // While this thread would block, another makes a GL call on its
            // own context and pbuffer: the driver lock is free.
            if !self.1 {
                self.1 = true;
                let other = std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            let mut g = Shared(self.0, true);
                            let dpy = {
                                let l = &mut *self.0.lock().unwrap();
                                let dpy = l.drv.get_platform_display(&mut l.dev, EGL_PLATFORM_WAYLAND_KHR as EGLenum, WL_DISPLAY, &[]);
                                let config = window::wayland_config(4);
                                let c = l.drv.create_context(&mut l.dev, dpy, config, NO_HANDLE, &ES2);
                                let p = l.drv.create_pbuffer_surface(dpy, config, &[EGL_WIDTH, 2, EGL_HEIGHT, 2, EGL_NONE]);
                                assert_eq!(l.drv.make_current(&mut l.dev, dpy, p, p, c), T);
                                dpy
                            };
                            gles::clear(&mut g, GL_COLOR_BUFFER_BIT);
                            gles::flush(&mut g);
                            dpy != NO_HANDLE
                        })
                        .join()
                        .unwrap()
                });
                assert!(other, "another thread's calls ran during the reservation");
            }
            f(&mut self.0.lock().unwrap().dev)
        }
    }
    let (mut l, dpy, _, s) = L::current();
    // Three frames committed and none released: every front is busy.
    for _ in 0..3 {
        gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
        assert_eq!(l.swap(dpy, s), T);
    }
    assert_eq!(l.fake().busy, [21, 22, 23]);
    let m = Mutex::new(l);
    let mut g = Shared(&m, false);
    gles::clear(&mut g, GL_COLOR_BUFFER_BIT);
    let l = m.into_inner().unwrap();
    let log = l.dev.log();
    // The blocked reservation dispatched for a release, without the lock.
    let present = log.iter().rposition(|c| matches!(c, Call::WlPreparePresent { locked: false, .. })).unwrap();
    assert_eq!(log[present + 1], Call::WlDispatchRelease { lease: WL_WINDOW });
    // The other thread's clear was submitted before this frame's.
    let other_clear = log.iter().position(|c| matches!(c, Call::Submit { commands, .. } if commands.iter().any(|c| matches!(c, Command::SurfaceCreate { .. }))));
    assert!(other_clear.is_some_and(|i| i < present), "{log:?}");
    assert!(!log.iter().any(|c| matches!(c, Call::WlPreparePresent { locked: true, .. } | Call::WlFrameWait { locked: true, .. })));
}

#[test]
fn failed_reservation_skips_commands_and_swap_is_bad_surface() {
    let (mut l, dpy, _, s) = L::current();
    for _ in 0..3 {
        gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
        assert_eq!(l.swap(dpy, s), T);
    }
    // The compositor's connection fails: a dispatch releases nothing.
    l.fake().releases_on_dispatch = false;
    diags();
    let submits = l.submits().len();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(gles::get_error(&mut l), GL_NO_ERROR, "skipped with no GL error");
    assert_eq!(l.swap(dpy, s), F);
    assert_eq!(thread::get_error(), EGL_BAD_SURFACE);
    assert_eq!(diags().len(), 1, "reported once");
    assert_eq!(l.submits().len(), submits);
    assert!(!l.fake().active);
}

#[test]
fn destroy_releases_the_lease_outside_the_lock() {
    let (mut l, dpy, _, s) = L::current();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    assert_eq!(native::wl_leases_for_test(), [WL_WINDOW]);
    assert_eq!(gles::call(&mut l, |d, dev| d.destroy_surface(dev, dpy, s)), T);
    // Still current: nothing is released until the release.
    assert!(!l.wl_calls().iter().any(|c| matches!(c, Call::WlReleasePending { .. })));
    assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, NO_HANDLE, NO_HANDLE, NO_HANDLE)), T);
    let calls = l.wl_calls();
    // The pending callback and the queue go under the lock; the lease
    // after it.
    let cancel = calls.iter().position(|c| matches!(c, Call::WlFrameCancel { callback: 1 })).unwrap();
    let destroy = calls.iter().position(|c| *c == Call::WlFramesDestroy).unwrap();
    let hold = calls.iter().position(|c| *c == Call::WlSurfaceRelease { hold: WL_WINDOW + 3 }).unwrap();
    let release = calls.iter().position(|c| *c == Call::WlReleasePending { lease: WL_WINDOW }).unwrap();
    assert!(cancel < destroy && destroy < hold && hold < release);
    // The parent destroyed its queue and callback itself: nothing is
    // discarded as inherited.
    assert!(!calls.iter().any(|c| matches!(c, Call::WlDiscardInherited { .. })));
    assert!(native::wl_leases_for_test().is_empty());
    assert_eq!((l.fake().refs, l.fake().holds), (0, 0));
}

#[test]
fn fork_child_releases_inherited_wayland_lease() {
    let (mut l, dpy, _, s) = L::current();
    // A present leaves its frame callback pending (interval 1).
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    let before = l.wl_calls().len();
    l.drv.reset_after_fork();
    assert_eq!(l.wl_calls().len(), before, "the handler calls nothing");
    native::adopt_inherited();
    native::release_requested(&mut l.dev, true);
    // Task 10 review M5: the inherited callback and queue are discarded
    // with the surface hold, through the hooks that touch none of the
    // parent's state; then the hold and the lease are released once,
    // through their capsules.
    assert_eq!(l.wl_calls()[before..], [
        Call::WlDiscardInherited { hold: WL_WINDOW + 3, callback: 1, queue: WL_WINDOW + 1 },
        Call::WlSurfaceRelease { hold: WL_WINDOW + 3 },
        Call::WlReleasePending { lease: WL_WINDOW },
    ]);
    assert_eq!((l.fake().refs, l.fake().holds), (0, 0));
    native::adopt_inherited();
    native::release_requested(&mut l.dev, true);
    assert_eq!(l.wl_calls().len(), before + 3, "released once");
}

#[test]
fn fork_mid_release_drops_the_reference_once() {
    // The other timing of Task 10 review M4: a fork that lands in the
    // parent's sweep just after the release returned. The child's capsule
    // shows the reference already gone (libwayland-egl clears `live` with
    // it), so the child's sweep drops nothing and frees the node. The fork
    // before the call is `fork_before_the_release_call_drops_the_child_reference_once`.
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, NO_HANDLE, NO_HANDLE, NO_HANDLE)), T);
    let before = l.wl_calls().len();
    assert_eq!(l.drv.destroy_surface(&mut l.dev, dpy, s), T);
    native::wl_release_then_fork_for_test(&mut l.dev);
    assert_eq!(l.fake().refs, 0);
    native::adopt_inherited();
    native::release_requested(&mut l.dev, true);
    let releases: Vec<Call> = l.wl_calls()[before..].iter().filter(|c| matches!(c, Call::WlReleasePending { .. })).cloned().collect();
    assert_eq!(releases, [Call::WlReleasePending { lease: WL_WINDOW }, Call::WlReleasePending { lease: 0 }]);
    assert_eq!(l.fake().refs, 0);
    assert!(native::wl_leases_for_test().is_empty());
}

#[test]
fn fork_before_the_release_call_drops_the_child_reference_once() {
    // Task 11 review M1, aimed at Task 10 review M4's defect: a fork that
    // lands in the parent's sweep after it took the node (RELEASING) and
    // before the release call. The child's copy still holds the lease in
    // its capsule; the child's first entry adopts the node and its sweep
    // drops that reference exactly once. The old design took the lease out
    // of the node before the call, so a fork here leaked the child's
    // reference.
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, NO_HANDLE, NO_HANDLE, NO_HANDLE)), T);
    let before = l.wl_calls().len();
    assert_eq!(l.drv.destroy_surface(&mut l.dev, dpy, s), T);
    native::wl_fork_before_release_for_test();
    assert_eq!(l.fake().refs, 1);
    native::adopt_inherited();
    native::release_requested(&mut l.dev, true);
    let releases: Vec<Call> = l.wl_calls()[before..].iter().filter(|c| matches!(c, Call::WlReleasePending { .. })).cloned().collect();
    assert_eq!(releases, [Call::WlReleasePending { lease: WL_WINDOW }]);
    assert_eq!(l.fake().refs, 0);
    assert!(native::wl_leases_for_test().is_empty());
}

#[test]
fn a_release_refused_for_good_is_said_once_and_not_retried() {
    // Task 11 review M5: a release hook that answers KANDELO_WL_RETIRE_ERROR
    // (the lease is not found, or holds no reference) changes nothing, so
    // retrying it at every EGL entry could never succeed. The driver says
    // so once and stops retrying the node.
    let (mut l, dpy, _, s) = L::current();
    assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, NO_HANDLE, NO_HANDLE, NO_HANDLE)), T);
    let before = (l.wl_calls().len(), diags().len());
    // libwayland-egl lost the reference by some other path.
    l.fake().refs = 0;
    assert_eq!(l.drv.destroy_surface(&mut l.dev, dpy, s), T);
    native::release_requested(&mut l.dev, true);
    for _ in 0..3 {
        assert_eq!(gles::call_egl(&mut l, |d, dev| d.make_current(dev, dpy, NO_HANDLE, NO_HANDLE, NO_HANDLE)), T);
    }
    let releases = l.wl_calls()[before.0..].iter().filter(|c| matches!(c, Call::WlReleasePending { .. })).count();
    assert_eq!(releases, 1);
    let said: Vec<String> = diags()[before.1..].iter().filter(|d| d.contains("KANDELO_WL_RETIRE_ERROR")).cloned().collect();
    assert_eq!(said.len(), 1, "{:?}", diags());
    assert!(native::wl_leases_for_test().is_empty());
}

#[test]
fn client_next_frame_does_not_list_its_committed_front() {
    // Task 9 review M6, F19 on Wayland, the client's half: while a
    // compositor samples the client's committed front, the client renders
    // its next front (WRITE) and does not list the committed one, so its
    // implicit fences never wait on the compositor's read. No compositor
    // context is modeled here (Task 10 review M7): the compositor's READ
    // listing is Task 9's sibling listing, and the whole exchange is
    // egl_wayland_client_presents_through_a_compositor (Node).
    let (mut l, dpy, _, s) = L::current();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    gles::flush(&mut l);
    let (_, client) = l.submits().pop().unwrap();
    assert!(client.contains(&bo(FD, 22, KGPU_ACCESS_WRITE)));
    assert!(!client.iter().any(|b| b.handle == 21), "the committed front is not listed: {client:?}");
}

#[test]
fn multisampled_window_resolves_before_the_present() {
    // A twin's window registers its samples, and the swap resolves them
    // into the front it commits, before the detach.
    let mut l = L::new();
    let dpy = l.display();
    let config = window::wayland_config(9);
    let c = l.drv.create_context(&mut l.dev, dpy, config, NO_HANDLE, &ES2);
    assert_ne!(c, NO_HANDLE);
    let s = l.drv.create_window_surface(&mut l.dev, dpy, config, WL_WINDOW, &[]);
    assert_ne!(s, NO_HANDLE, "error {:#x}", thread::get_error());
    assert_eq!(gles::call(&mut l, |d, dev| d.make_current(dev, dpy, s, s, c)), T);
    let n = l.drv.surface(s).unwrap().name();
    gles::clear(&mut l, GL_COLOR_BUFFER_BIT);
    assert_eq!(l.swap(dpy, s), T);
    let (commands, _) = l.submits().pop().unwrap();
    assert!(commands.iter().any(|c| matches!(c, Command::SurfaceBo { samples: 4, depth_bits: 24, stencil_bits: 8, .. })));
    let resolve = commands.iter().position(|c| *c == Command::SurfaceResolve { surface: n }).unwrap();
    assert_eq!(commands[resolve + 1], Command::SurfaceColor { surface: n, buffer: SURFACE_COLOR_NONE });
}
