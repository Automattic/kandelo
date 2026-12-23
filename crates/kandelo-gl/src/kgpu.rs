//! The driver's one seam to the kernel: the `kandelo.kgpu.v2` program
//! extension (Rust GPU slice 5, ruling G7), the only GPU interface since
//! `kandelo.kgpu.v1` was retired by the Rust GPU switch.
//!
//! Ownership: everything above this module models EGL and GL state in
//! process; only `Device` reaches the kernel, and only to create and destroy
//! kgpu contexts, submit `kgpu-stream` command buffers, wait for them, ask
//! a lost context's status, export a submission's fence as a `sync_file`,
//! and poll, duplicate and close the `sync_file` fds EGL syncs own.
//! Keeping that seam a trait lets native tests run the same driver code over
//! `FakeDevice` and count exactly how many kgpu trips each GL call makes.
//!
//! The argument structs and constants come from `wasm_posix_shared::kgpu`,
//! the definition `<kandelo/kgpu_v2.h>` is generated from, so the driver, the
//! kernel and C clients read one layout. The asserts below pin it to the
//! header's sizes and offsets as well.

use core::mem::{offset_of, size_of};
use wasm_posix_shared::kgpu::{
    KgpuContextCreate, KgpuContextDestroy, KgpuContextStatus, KgpuFenceExport, KgpuSubmit, KgpuWait,
};
pub use wasm_posix_shared::kgpu::{
    KGPU_ACCESS_READ, KGPU_ACCESS_WRITE, KGPU_MAX_BUFFERS, KGPU_MAX_STREAM, KGPU_RESET_GUILTY,
    KGPU_RESET_INNOCENT, KGPU_RESET_NONE, KGPU_RESET_UNKNOWN, KGPU2_OP_CONTEXT_CREATE,
    KGPU2_OP_CONTEXT_DESTROY, KGPU2_OP_CONTEXT_STATUS, KGPU2_OP_FENCE_EXPORT, KGPU2_OP_SUBMIT,
    KGPU2_OP_WAIT,
};

/// One submission buffer-table entry (`struct kgpu_buffer_v2`); the driver
/// lists only guest memory so far (`Buffer::memory`).
pub type Buffer = wasm_posix_shared::kgpu::KgpuBufferV2;

const _: () = {
    assert!(size_of::<KgpuContextCreate>() == 8);
    assert!(size_of::<KgpuContextDestroy>() == 8);
    assert!(size_of::<KgpuSubmit>() == 40);
    assert!(size_of::<Buffer>() == 24);
    assert!(size_of::<KgpuContextStatus>() == 16);
    assert!(size_of::<KgpuFenceExport>() == 24);
    assert!(size_of::<KgpuWait>() == 24);
    assert!(offset_of!(KgpuSubmit, stream_addr) == 8);
    assert!(offset_of!(KgpuSubmit, buffers_addr) == 24);
    assert!(offset_of!(KgpuSubmit, seqno) == 32);
    assert!(offset_of!(KgpuWait, seqno) == 8);
    assert!(offset_of!(KgpuWait, timeout_ns) == 16);
};

/// The kernel operations the driver uses. Every error is a negative errno,
/// exactly as `__kandelo_kgpu_v2` returns it. libgbm's window hooks are
/// reached through the same value (`egl::native::Native`, ruling G12).
pub trait Device: crate::egl::native::Native {
    /// Creates a kgpu context and returns its id.
    fn context_create(&mut self) -> Result<u32, i32>;
    fn context_destroy(&mut self, context: u32) -> Result<(), i32>;
    /// Queues `stream` (a complete `kgpu-stream` buffer) on `context` with
    /// the guest ranges it references, and returns its sequence number.
    fn submit(&mut self, context: u32, stream: &[u8], buffers: &[Buffer]) -> Result<u64, i32>;
    /// Waits until `seqno` on `context` retires. A negative `timeout_ns`
    /// waits forever; zero polls.
    fn wait(&mut self, context: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32>;
    /// Why `context` was lost (ruling G6): the executor's errno (0 while
    /// live) and its `KGPU_RESET_*` class. A model answer: the kernel
    /// decides it from what it stored, with no GPU work.
    fn status(&mut self, context: u32) -> Result<(i32, u32), i32>;
    /// A close-on-exec `sync_file` fd for submission `seqno` of
    /// `context` (`KGPU2_OP_FENCE_EXPORT`, ruling G8): signaled once that
    /// submission retires.
    fn fence_export(&mut self, context: u32, seqno: u64) -> Result<i32, i32>;
    /// Waits until `fd` (a `sync_file`) is readable, which it is once its
    /// fence signaled: `poll(2)`. A negative `timeout_ns` waits forever;
    /// zero polls. `-ETIME` when the time runs out first.
    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32>;
    /// Whether `fd` is a `sync_file`: `SYNC_IOC_FILE_INFO` succeeds on it,
    /// as Mesa checks an imported native fence fd (Task 5 review M3).
    fn fd_is_sync_file(&mut self, fd: i32) -> bool;
    /// A new close-on-exec descriptor of `fd` (`F_DUPFD_CLOEXEC`).
    fn fd_dup(&mut self, fd: i32) -> Result<i32, i32>;
    /// Closes `fd`, which the driver owns.
    fn fd_close(&mut self, fd: i32);
    /// Opens the driver's own DRM file, `/dev/dri/renderD128`
    /// (`O_RDWR | O_CLOEXEC`; ruling G9, review I4). `drm::Handles` makes
    /// it once per process.
    fn drm_open(&mut self) -> Result<i32, i32>;
    /// `DRM_IOCTL_PRIME_FD_TO_HANDLE` on DRM file `drm`: the GEM handle of
    /// the BO dma-buf `prime_fd` names in that file. A BO the file already
    /// holds answers its existing handle, as on Linux.
    fn prime_to_handle(&mut self, drm: i32, prime_fd: i32) -> Result<u32, i32>;
    /// `DRM_IOCTL_GEM_CLOSE` of `handle` on `drm`.
    fn gem_close(&mut self, drm: i32, handle: u32);
    /// Whether BO `handle` of `drm` has CPU storage: `MODE_MAP_DUMB`
    /// succeeds only for a CPU-tier BO (a kgpu BO has none, G9).
    fn bo_is_cpu(&mut self, drm: i32, handle: u32) -> bool;
    /// `DRM_IOCTL_WPK_CHECK_BO_FORMAT`: `fourcc` names BO `handle`'s storage.
    fn bo_check_format(&mut self, drm: i32, handle: u32, fourcc: u32) -> Result<(), i32>;
    /// The size of dma-buf `fd`'s buffer: `lseek(fd, 0, SEEK_END)`, as on
    /// a Linux dma-buf (then rewound).
    fn dmabuf_size(&mut self, fd: i32) -> Result<u64, i32>;
}

/// The real device: the `kandelo.kgpu.v2` import of the program the driver
/// is linked into. The module is named here as well as in the SDK's link
/// allowance (`libc/glue/kandelo-link-imports.txt`), so the archive links
/// with or without it.
///
/// Its submits never set `KGPU_SUBMIT_NONBLOCK`: issuing a submit without
/// the lock after an `EAGAIN` needs the flush, and every reader of its
/// sequence number, out of the locked section (architecture, "Userspace
/// driver"), which is a follow-up. An `EAGAIN` therefore never reaches the
/// driver: the kernel answers it only to a non-blocking submit.
pub struct KgpuDevice;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "kandelo.kgpu.v2")]
unsafe extern "C" {
    fn __kandelo_kgpu_v2(arg: *mut u8, size: i32, op: i32) -> i32;
}

#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    /// libc's signal checkpoint (`libc/glue/channel_syscall.c`): one
    /// ordinary channel request, whose completion runs a pending caught
    /// handler through libc's trampoline.
    fn __wasm_posix_signal_checkpoint();
}

#[cfg(target_arch = "wasm32")]
const EINVAL: i32 = 22;

/// One `kandelo.kgpu.v2` op, exactly as the import answers it, except
/// that a caught signal that interrupted it has been delivered.
///
/// The import is completed by the process worker's JavaScript, not by
/// libc's syscall trampoline, so a caught signal is left pending when the
/// kernel ends a kgpu park with `-EINTR` (defect D1). Running libc's
/// checkpoint here runs its handler before the caller sees `-EINTR`, as a
/// Linux handler runs before an interrupted ioctl returns. Without it the
/// handler would wait for the program's next libc call, and a re-issued
/// kgpu call would meet the same pending signal and answer `-EINTR` again,
/// forever.
#[cfg(target_arch = "wasm32")]
fn raw<T>(op: i32, arg: &mut T) -> i32 {
    let r = unsafe { __kandelo_kgpu_v2(arg as *mut T as *mut u8, size_of::<T>() as i32, op) };
    if r == EINTR {
        unsafe { __wasm_posix_signal_checkpoint() };
    }
    r
}

#[cfg(target_arch = "wasm32")]
fn call<T>(op: i32, arg: &mut T) -> Result<i32, i32> {
    retry_interrupted(|| {
        let r = raw(op, arg);
        if r < 0 { Err(r) } else { Ok(r) }
    })
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// `-EINTR`: a caught signal ended a kgpu call that was waiting (a
/// submission parked on another source's fence, ruling G8, or a wait).
const EINTR: i32 = -4;

/// Run `call` until it answers anything but `-EINTR`, as libdrm's
/// `drmIoctl` re-issues an interrupted DRM ioctl: an interrupted kgpu
/// call committed nothing (Task 6 review I2), and GL and EGL entry points
/// have no `EINTR` to report. A timed wait is re-issued against its
/// deadline instead (`wait_until_deadline`).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn retry_interrupted<T>(mut call: impl FnMut() -> Result<T, i32>) -> Result<T, i32> {
    loop {
        match call() {
            Err(EINTR) => continue,
            other => return other,
        }
    }
}

/// `-ETIME`: a timed kgpu wait that ran out.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
const ETIME: i32 = -62;

/// A kgpu wait of `timeout_ns` (negative: forever; 0: a poll), re-issued
/// on `-EINTR` for only the time left before its deadline on `now`'s
/// clock (Task 7 review M3), so periodic signals cannot stretch an
/// `eglClientWaitSync` timeout: once the deadline has passed it answers
/// `-ETIME`, as the wait itself would have.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn wait_until_deadline(
    timeout_ns: i64,
    mut now: impl FnMut() -> i64,
    mut wait: impl FnMut(i64) -> Result<(), i32>,
) -> Result<(), i32> {
    if timeout_ns <= 0 {
        return retry_interrupted(|| wait(timeout_ns));
    }
    let deadline = now().saturating_add(timeout_ns);
    let mut left = timeout_ns;
    loop {
        match wait(left) {
            Err(EINTR) => {
                left = deadline.saturating_sub(now());
                if left <= 0 {
                    return Err(ETIME);
                }
            }
            other => return other,
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Device for KgpuDevice {
    fn context_create(&mut self) -> Result<u32, i32> {
        let mut arg = KgpuContextCreate { flags: 0, context: 0 };
        call(KGPU2_OP_CONTEXT_CREATE, &mut arg)?;
        Ok(arg.context)
    }

    fn context_destroy(&mut self, context: u32) -> Result<(), i32> {
        call(KGPU2_OP_CONTEXT_DESTROY, &mut KgpuContextDestroy { context, pad: 0 }).map(drop)
    }

    fn submit(&mut self, context: u32, stream: &[u8], buffers: &[Buffer]) -> Result<u64, i32> {
        // Guest addresses are the program's own pointers; the kernel
        // resolves and bounds them, and refuses oversized counts itself.
        let mut arg = KgpuSubmit {
            context,
            flags: 0,
            stream_addr: stream.as_ptr() as usize as u64,
            stream_len: u32::try_from(stream.len()).map_err(|_| -EINVAL)?,
            buffer_count: u32::try_from(buffers.len()).map_err(|_| -EINVAL)?,
            buffers_addr: buffers.as_ptr() as usize as u64,
            seqno: 0,
        };
        call(KGPU2_OP_SUBMIT, &mut arg)?;
        Ok(arg.seqno)
    }

    fn wait(&mut self, context: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
        wait_until_deadline(timeout_ns, fdio::now_ns, |timeout_ns| {
            let mut arg = KgpuWait { context, flags: 0, seqno, timeout_ns };
            let r = raw(KGPU2_OP_WAIT, &mut arg);
            if r < 0 { Err(r) } else { Ok(()) }
        })
    }

    fn status(&mut self, context: u32) -> Result<(i32, u32), i32> {
        let mut arg = KgpuContextStatus { context, flags: 0, status: 0, reset: 0 };
        call(KGPU2_OP_CONTEXT_STATUS, &mut arg)?;
        Ok((arg.status, arg.reset))
    }

    fn fence_export(&mut self, context: u32, seqno: u64) -> Result<i32, i32> {
        let mut arg = KgpuFenceExport { context, flags: 0, seqno, fd: -1, pad: 0 };
        call(KGPU2_OP_FENCE_EXPORT, &mut arg)?;
        Ok(arg.fd)
    }

    fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32> {
        fdio::wait(fd, timeout_ns)
    }

    fn fd_is_sync_file(&mut self, fd: i32) -> bool {
        fdio::is_sync_file(fd)
    }

    fn fd_dup(&mut self, fd: i32) -> Result<i32, i32> {
        fdio::dup(fd)
    }

    fn fd_close(&mut self, fd: i32) {
        fdio::close(fd)
    }

    fn drm_open(&mut self) -> Result<i32, i32> {
        fdio::open_render_node()
    }

    fn prime_to_handle(&mut self, drm: i32, prime_fd: i32) -> Result<u32, i32> {
        // struct drm_prime_handle { u32 handle; u32 flags; s32 fd; }
        let mut arg = [0u32, 0, prime_fd as u32];
        fdio::drm_ioctl(drm, wasm_posix_shared::dri::DRM_IOCTL_PRIME_FD_TO_HANDLE, arg.as_mut_ptr().cast())?;
        Ok(arg[0])
    }

    fn gem_close(&mut self, drm: i32, handle: u32) {
        let mut arg = [handle, 0u32];
        let _ = fdio::drm_ioctl(drm, wasm_posix_shared::dri::DRM_IOCTL_GEM_CLOSE, arg.as_mut_ptr().cast());
    }

    fn bo_is_cpu(&mut self, drm: i32, handle: u32) -> bool {
        // struct drm_mode_map_dumb { u32 handle; u32 pad; u64 offset; }
        let mut arg = [handle, 0u32, 0, 0];
        fdio::drm_ioctl(drm, wasm_posix_shared::dri::DRM_IOCTL_MODE_MAP_DUMB, arg.as_mut_ptr().cast()).is_ok()
    }

    fn bo_check_format(&mut self, drm: i32, handle: u32, fourcc: u32) -> Result<(), i32> {
        let mut arg = [handle, fourcc];
        fdio::drm_ioctl(drm, wasm_posix_shared::dri::DRM_IOCTL_WPK_CHECK_BO_FORMAT, arg.as_mut_ptr().cast())
    }

    fn dmabuf_size(&mut self, fd: i32) -> Result<u64, i32> {
        fdio::dmabuf_size(fd)
    }
}

/// The libc calls on `sync_file` descriptors, from the C runtime the
/// driver is linked into.
#[cfg(target_arch = "wasm32")]
mod fdio {
    use core::ffi::{c_int, c_long};

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: c_long,
    }

    unsafe extern "C" {
        fn ppoll(fds: *mut PollFd, nfds: u32, timeout: *const Timespec, sigmask: *const core::ffi::c_void) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        #[link_name = "close"]
        fn close_fd(fd: c_int) -> c_int;
        fn clock_gettime(clock: c_int, ts: *mut Timespec) -> c_int;
        fn __errno_location() -> *mut c_int;
        fn ioctl(fd: c_int, request: c_int, ...) -> c_int;
        fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
    }

    const POLLIN: i16 = 0x001;
    const POLLERR: i16 = 0x008;
    const POLLHUP: i16 = 0x010;
    const POLLNVAL: i16 = 0x020;
    const EIO: i32 = 5;
    /// `SYNC_IOC_FILE_INFO` (`wasm_posix_shared::dri_sync`), with its
    /// 56-byte `struct sync_file_info`.
    const SYNC_IOC_FILE_INFO: u32 = wasm_posix_shared::dri_sync::SYNC_IOC_FILE_INFO;
    const SYNC_FILE_INFO_BYTES: usize = 56;
    const F_DUPFD_CLOEXEC: c_int = 1030;
    const CLOCK_MONOTONIC: c_int = 1;
    const EINTR: c_int = 4;
    const EINVAL: i32 = 22;
    const ETIME: i32 = 62;

    fn errno() -> i32 {
        unsafe { *__errno_location() }
    }

    unsafe extern "C" {
        fn open(path: *const u8, flags: c_int, ...) -> c_int;
    }
    const O_RDWR: c_int = 2;
    const O_CLOEXEC: c_int = 0o2000000;

    /// The driver's own render node (ruling G9).
    pub fn open_render_node() -> Result<i32, i32> {
        let fd = unsafe { open(c"/dev/dri/renderD128".as_ptr().cast(), O_RDWR | O_CLOEXEC) };
        if fd < 0 { Err(-errno()) } else { Ok(fd) }
    }

    /// A dma-buf's size, as `lseek(fd, 0, SEEK_END)` reports it, with the
    /// file rewound after (a dma-buf seeks only to 0 or its end).
    pub fn dmabuf_size(fd: i32) -> Result<u64, i32> {
        const SEEK_SET: c_int = 0;
        const SEEK_END: c_int = 2;
        let size = unsafe { lseek(fd, 0, SEEK_END) };
        if size < 0 {
            return Err(-errno());
        }
        unsafe { lseek(fd, 0, SEEK_SET) };
        Ok(size as u64)
    }

    /// One DRM ioctl, re-issued on `EINTR` as `drmIoctl` does.
    pub fn drm_ioctl(fd: i32, request: u32, arg: *mut core::ffi::c_void) -> Result<(), i32> {
        loop {
            if unsafe { ioctl(fd, request as c_int, arg) } == 0 {
                return Ok(());
            }
            if errno() != EINTR {
                return Err(-errno());
            }
        }
    }

    pub fn now_ns() -> i64 {
        let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { clock_gettime(CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec.saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as i64)
    }

    /// `ppoll` for `POLLIN` until `timeout_ns` passes (negative: forever).
    /// A signal handler's interruption resumes the wait for the time left:
    /// an EGL wait has no `EINTR` answer.
    pub fn wait(fd: i32, timeout_ns: i64) -> Result<(), i32> {
        let deadline = (timeout_ns >= 0).then(|| now_ns().saturating_add(timeout_ns));
        loop {
            let mut pfd = PollFd { fd, events: POLLIN, revents: 0 };
            let left = deadline.map(|d| d.saturating_sub(now_ns()).max(0));
            let ts = left.map(|ns| Timespec { tv_sec: ns / 1_000_000_000, tv_nsec: (ns % 1_000_000_000) as c_long });
            let ts_ptr = ts.as_ref().map_or(core::ptr::null(), |t| t as *const Timespec);
            let r = unsafe { ppoll(&mut pfd, 1, ts_ptr, core::ptr::null()) };
            if r < 0 {
                if errno() == EINTR {
                    continue;
                }
                return Err(-errno());
            }
            if r == 0 {
                return Err(-ETIME);
            }
            if pfd.revents & POLLNVAL != 0 {
                return Err(-EINVAL);
            }
            if pfd.revents & (POLLIN | POLLERR) != 0 {
                return Ok(());
            }
            // A hangup without POLLIN can never become readable, and any
            // other answer would only repeat: fail rather than spin (Task 5
            // review M3).
            if pfd.revents & POLLHUP != 0 {
                return Err(-EIO);
            }
            return Err(-EINVAL);
        }
    }

    /// Whether `fd` answers `SYNC_IOC_FILE_INFO`, as only a `sync_file`
    /// does (Mesa's import check).
    pub fn is_sync_file(fd: i32) -> bool {
        let mut info = [0u8; SYNC_FILE_INFO_BYTES];
        unsafe { ioctl(fd, SYNC_IOC_FILE_INFO as c_int, info.as_mut_ptr()) == 0 }
    }

    pub fn dup(fd: i32) -> Result<i32, i32> {
        let r = unsafe { fcntl(fd, F_DUPFD_CLOEXEC, 0) };
        if r < 0 { Err(-errno()) } else { Ok(r) }
    }

    pub fn close(fd: i32) {
        // The fd is the driver's own; there is nothing to do if it fails.
        unsafe { close_fd(fd) };
    }
}

/// Native builds have no kgpu: the driver runs there only over `FakeDevice`.
#[cfg(not(target_arch = "wasm32"))]
impl Device for KgpuDevice {
    fn context_create(&mut self) -> Result<u32, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn context_destroy(&mut self, _context: u32) -> Result<(), i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn submit(&mut self, _context: u32, _stream: &[u8], _buffers: &[Buffer]) -> Result<u64, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn wait(&mut self, _context: u32, _seqno: u64, _timeout_ns: i64) -> Result<(), i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn status(&mut self, _context: u32) -> Result<(i32, u32), i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn fence_export(&mut self, _context: u32, _seqno: u64) -> Result<i32, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn fd_wait(&mut self, _fd: i32, _timeout_ns: i64) -> Result<(), i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn fd_is_sync_file(&mut self, _fd: i32) -> bool {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn fd_dup(&mut self, _fd: i32) -> Result<i32, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn fd_close(&mut self, _fd: i32) {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn drm_open(&mut self) -> Result<i32, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn prime_to_handle(&mut self, _drm: i32, _prime_fd: i32) -> Result<u32, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn gem_close(&mut self, _drm: i32, _handle: u32) {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn bo_is_cpu(&mut self, _drm: i32, _handle: u32) -> bool {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn bo_check_format(&mut self, _drm: i32, _handle: u32, _fourcc: u32) -> Result<(), i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
    fn dmabuf_size(&mut self, _fd: i32) -> Result<u64, i32> {
        unimplemented!("kgpu exists only in a wasm32 Kandelo guest")
    }
}

#[cfg(any(test, feature = "fake"))]
pub use fake::{Call, FakeDevice, FakeGbmSurface, FakeOp, FakeWlWindow, is_probe};
#[cfg(test)]
pub use fake::DRIVER_LOCK_HELD;

#[cfg(any(test, feature = "fake"))]
mod fake {
    use super::{Buffer, Device};

    #[cfg(test)]
    std::thread_local! {
        /// Whether this thread holds the driver lock, as a test's `Gpu`
        /// sets it around its `locked` (Task 5 review I1).
        pub static DRIVER_LOCK_HELD: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }

    use alloc::collections::VecDeque;
    use alloc::vec::Vec;
    use kgpu_stream::Command;

    /// Which `Device` operation a scripted result answers.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FakeOp {
        ContextCreate,
        ContextDestroy,
        Submit,
        Wait,
        Status,
        FenceExport,
        FdWait,
        FdDup,
    }

    /// Whether a submission's commands are eglInitialize's device probe's
    /// (`egl::display::probe`), which tests of later work leave out.
    pub fn is_probe(commands: &[Command]) -> bool {
        matches!(commands, [] | [Command::RequireEs3Limits])
    }

    /// One recorded kgpu trip. A submit is recorded decoded, so tests
    /// assert on commands rather than bytes.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Call {
        ContextCreate,
        ContextDestroy { context: u32 },
        Submit { context: u32, stream_context: u32, commands: Vec<Command>, buffers: Vec<Buffer> },
        Wait { context: u32, seqno: u64, timeout_ns: i64 },
        Status { context: u32 },
        FenceExport { context: u32, seqno: u64 },
        FdWait { fd: i32, timeout_ns: i64 },
        FdDup { fd: i32 },
        FdClose { fd: i32 },
        DrmOpen,
        PrimeToHandle { drm: i32, prime_fd: i32 },
        GemClose { drm: i32, handle: u32 },
        BoIsCpu { drm: i32, handle: u32 },
        BoCheckFormat { drm: i32, handle: u32, fourcc: u32 },
        GbmDeviceMetadata { native: usize },
        GbmAcquireFd { native: usize, identity: u64 },
        GbmSurfaceMetadata { window: usize },
        GbmAcquire { window: usize },
        GbmPrepare { lease: usize },
        GbmFinish { lease: usize, accepted: bool },
        GbmReleasePending { live: usize },
        WlDisplayMetadata { native: usize },
        WlAcquire { window: usize },
        WlPrepare { lease: usize },
        /// `locked`: the driver lock was held (`DRIVER_LOCK_HELD`).
        WlPreparePresent { lease: usize, locked: bool },
        WlDispatchRelease { lease: usize },
        WlFinish { lease: usize, present: bool },
        /// `_wpk_wlegl_release_pending`, with the capsule's `live` lease
        /// at the call (0 once released).
        WlReleasePending { lease: usize },
        WlSurfaceHold { window: usize },
        /// `_wpk_wl_surface_release_pending`, with the capsule's hold (0
        /// once released).
        WlSurfaceRelease { hold: usize },
        WlDiscardInherited { hold: usize, callback: usize, queue: usize },
        WlDrain { locked: bool },
        WlFramesCreate { display: usize, window: usize },
        WlFrameRequest { callback: usize },
        WlFrameWait { callback: usize, locked: bool },
        WlFrameCancel { callback: usize },
        WlFramesDestroy,
    }

    /// A fake `gbm_surface` (`libc/glue/libgbm_stub.c`'s window ring): a
    /// fixed set of frame handles, the idle back the acquire gave, the
    /// front a finish made, the frame a prepare reserved, and the fronts
    /// the program holds locked.
    #[derive(Clone, Debug, Default)]
    pub struct FakeGbmSurface {
        pub width: u32,
        pub height: u32,
        pub format: u32,
        pub flags: u32,
        /// Slot handles; the acquire takes the first as the idle back.
        pub handles: Vec<u32>,
        pub owned: bool,
        pub back: Option<u32>,
        pub front: Option<u32>,
        pub pending: Option<u32>,
        pub locked: Vec<u32>,
    }

    impl FakeGbmSurface {
        /// `gbm_surface_lock_front_buffer`.
        pub fn lock_front(&mut self) -> Option<u32> {
            let front = self.front.take()?;
            self.locked.push(front);
            Some(front)
        }

        /// `gbm_surface_release_buffer`.
        pub fn release(&mut self, handle: u32) {
            self.locked.retain(|&h| h != handle);
        }
    }

    /// The fake libgbm: live devices (native pointer -> (fd, identity))
    /// and surfaces by native pointer. A lease is the surface's pointer,
    /// as libgbm's is.
    #[derive(Default)]
    pub struct FakeGbm {
        pub linked: bool,
        /// How many releases leave the ring retired but pending
        /// (`retired` set), as libgbm's `retire_surface_pending` does when
        /// it cannot finish yet; the next release completes it.
        pub stall_retirements: u32,
        /// The errno every window acquire fails with, as libgbm's does
        /// when it cannot allocate a GPU frame (a machine that is not a
        /// kgpu display machine).
        pub acquire_errno: Option<i32>,
        pub devices: alloc::collections::BTreeMap<usize, (i32, u64)>,
        pub surfaces: alloc::collections::BTreeMap<usize, FakeGbmSurface>,
        /// Live `gbm_bo`s; an export's `fd` names an `add_dmabuf` dma-buf.
        pub bos: alloc::collections::BTreeMap<usize, crate::egl::native::GbmBo>,
    }

    /// A dma-buf the fake knows: the BO it names, whether that BO has CPU
    /// storage, and whether its storage is RGB8 (`XRGB8888`, `XBGR8888`).
    #[derive(Clone, Copy, Debug)]
    pub struct FakeDmabuf {
        pub bo: u32,
        pub cpu: bool,
        pub rgb_only: bool,
        /// What `lseek(SEEK_END)` reports: 64x64 at 4 bytes a pixel unless
        /// a test changes it.
        pub size: u64,
    }

    /// A device that records every call and, unless a scripted error is
    /// queued for that operation, succeeds: contexts are numbered from 1
    /// and each submission gets the next sequence number, from 1.
    ///
    /// A submitted stream that does not decode is a driver defect, not a
    /// device answer, so the fake panics on it instead of returning an
    /// error the driver might handle.
    ///
    /// Like the real device, which reads a stream when the GPU worker
    /// drains it rather than at the submit, the fake treats a submitted
    /// stream as unread until a successful wait on its submission or a
    /// later one. At every submit and wait it checks that each such
    /// stream's memory still holds the bytes submitted, and panics if the
    /// driver changed one: the GPU would have read the changed bytes.
    #[derive(Default)]
    pub struct FakeDevice {
        log: Vec<Call>,
        /// For each `wait` and `fd_wait`, in order, whether the driver lock
        /// was held when it was made (`DRIVER_LOCK_HELD`).
        pub waits_under_lock: Vec<bool>,
        /// Descriptors that are open but not `sync_file`s.
        pub non_sync_fds: Vec<i32>,
        script: VecDeque<(FakeOp, i32)>,
        next_context: u32,
        next_seqno: u64,
        /// Unretired submissions' streams and READ buffers: (context,
        /// seqno, address, bytes).
        unread: Vec<(u32, u64, usize, Vec<u8>)>,
        /// The bytes each record reads from the READ buffers at its submit,
        /// in order (stream version 20: an upload's at its offset).
        reads: Vec<Vec<u8>>,
        /// The RGBA8 pixel a `ReadPixels` writes across its target when its
        /// submission retires (`fill_reads`); `None` writes nothing.
        read_fill: Option<[u8; 4]>,
        /// `ramp_reads`.
        read_ramp: bool,
        /// `pattern_reads`: pixel `i`'s RGBA8 value.
        read_pattern: Option<fn(usize) -> [u8; 4]>,
        /// Readbacks to write when their submission retires: (context,
        /// seqno, address, length).
        pending_reads: Vec<(u32, u64, usize, usize)>,
        /// Each executor buffer's store as the submitted streams leave it,
        /// by (context, buffer), so a `BufferRead` reads what the GPU
        /// would hold.
        stores: alloc::collections::BTreeMap<(u32, u32), Vec<u8>>,
        /// `BufferRead` results to write when their submission retires:
        /// (context, seqno, address, bytes).
        pending_writes: Vec<(u32, u64, usize, Vec<u8>)>,
        /// What each `QueryEnd` with a destination writes when its
        /// submission retires: 1 for a query some sample passed, 0 else.
        pub query_result: u32,
        /// What `status` answers for each context, (errno, reset); a
        /// context not listed is live: (0, KGPU_RESET_NONE).
        statuses: alloc::collections::BTreeMap<u32, (i32, u32)>,
        /// The fds an export or dup made and no close has closed yet.
        open_fds: Vec<i32>,
        /// The last fd number handed out; the first is 100.
        last_fd: i32,
        /// Each open PRIME fd's dma-buf (`add_dmabuf`).
        pub dmabufs: alloc::collections::BTreeMap<i32, FakeDmabuf>,
        /// The driver's DRM file's GEM handles: BO -> handle, as one Linux
        /// file names a BO by one handle.
        pub handles: alloc::collections::BTreeMap<u32, u32>,
        /// The fake libgbm (`Native`).
        pub gbm: FakeGbm,
        /// The fake libwayland-client and libwayland-egl (`WaylandNative`).
        pub wl: FakeWl,
    }

    /// A fake `wl_egl_window` (`libc/glue/libwayland-egl.c`): its current
    /// allocation (fd, idle back, front slots), the fronts the compositor
    /// holds until it releases them, the front a prepare reserved, and
    /// whether a frame is active, which refuses a resize.
    #[derive(Clone, Debug, Default)]
    pub struct FakeWlWindow {
        pub width: u32,
        pub height: u32,
        pub fd: i32,
        pub back: u32,
        pub slots: Vec<u32>,
        /// Fronts attached and committed, not yet released, oldest first.
        pub busy: Vec<u32>,
        pub pending: Option<u32>,
        pub active: bool,
        pub refs: u32,
        /// Every commit: (front, width, height).
        pub commits: Vec<(u32, u32, u32)>,
        /// A dispatch releases the oldest busy front, as the compositor's
        /// `wl_buffer.release` would; false: it fails instead.
        pub releases_on_dispatch: bool,
        /// A front the next prepare_present returns from another
        /// allocation (fd, handle), as after a resize the driver missed.
        pub stray: Option<(i32, u32)>,
        /// How many of the next presenting finishes fail without a commit,
        /// as `_wpk_wlegl_finish(lease, 1)` returns 0 when locking or
        /// wrapping the front, or the present itself, fails.
        pub fail_presents: u32,
        /// A resize another thread makes between the driver's two
        /// reservation halves: the next prepare_present resizes the window
        /// to this size first (a retarget), then reserves a front of the
        /// new allocation.
        pub resize_at_prepare: Option<(u32, u32)>,
        /// `wl_surface` holds the driver has (`_wpk_wl_surface_acquire`).
        pub holds: u32,
    }

    impl FakeWlWindow {
        /// A window of `width`x`height` with three front slots.
        pub fn new(width: u32, height: u32) -> Self {
            FakeWlWindow {
                width,
                height,
                fd: 50,
                back: 20,
                slots: alloc::vec![21, 22, 23],
                releases_on_dispatch: true,
                ..Self::default()
            }
        }

        /// `wl_egl_window_resize`: refused while a frame is active;
        /// otherwise a new allocation (new fd and handles), announced
        /// through `_wpk_egl_window_retarget`.
        pub fn resize(&mut self, native: usize, width: u32, height: u32) -> bool {
            if self.active || (width, height) == (self.width, self.height) {
                return false;
            }
            self.width = width;
            self.height = height;
            self.fd += 1;
            self.back += 10;
            self.slots = self.slots.iter().map(|h| h + 10).collect();
            crate::egl::native::wayland::_wpk_egl_window_retarget(native as *mut core::ffi::c_void) == 1
        }

        fn frame(&self, handle: u32) -> crate::egl::native::WlEglFrame {
            crate::egl::native::WlEglFrame {
                fd: self.fd,
                handle,
                width: self.width,
                height: self.height,
                ..crate::egl::native::WlEglFrame::EMPTY
            }
        }
    }

    /// The fake Wayland libraries: live displays (native -> identity) and
    /// windows by native pointer. A lease is the window's pointer, as
    /// libwayland-egl's is its window record.
    #[derive(Default)]
    pub struct FakeWl {
        pub linked: bool,
        pub displays: alloc::collections::BTreeMap<usize, u64>,
        pub windows: alloc::collections::BTreeMap<usize, FakeWlWindow>,
        /// Requested frame callbacks not yet waited for or cancelled.
        pub callbacks: Vec<usize>,
        next_callback: usize,
        /// How many times `wl_drain_deferred` asks for another pass.
        pub drain_again: u32,
    }

    impl FakeDevice {
        pub fn new() -> Self {
            Self::default()
        }

        /// A PRIME fd for a dma-buf of BO `bo`.
        pub fn add_dmabuf(&mut self, bo: u32, cpu: bool, rgb_only: bool) -> i32 {
            let fd = self.new_fd();
            self.dmabufs.insert(fd, FakeDmabuf { bo, cpu, rgb_only, size: 64 * 64 * 4 });
            fd
        }

        /// The BO behind GEM handle `handle` of the driver's DRM file.
        fn handle_bo(&self, handle: u32) -> Option<FakeDmabuf> {
            let bo = self.handles.iter().find(|(_, h)| **h == handle).map(|(bo, _)| *bo)?;
            self.dmabufs.values().find(|d| d.bo == bo).copied()
        }

        /// The next `op` call fails with `errno` (a negative errno).
        /// Scripted errors for one operation answer in the order queued.
        pub fn fail_next(&mut self, op: FakeOp, errno: i32) {
            assert!(errno < 0, "a kgpu error is a negative errno");
            self.script.push_back((op, errno));
        }

        /// The kernel's status of `context` from now on: lost with `errno`
        /// (negative) and `reset`, as the executor reported it.
        pub fn set_status(&mut self, context: u32, errno: i32, reset: u32) {
            self.statuses.insert(context, (errno, reset));
        }

        /// From now on, each `ReadPixels` writes `rgba` into every pixel of
        /// its target once a wait retires its submission, as the GPU would
        /// write what it read.
        pub fn fill_reads(&mut self, rgba: [u8; 4]) {
            self.read_fill = Some(rgba);
        }

        /// From now on a `ReadPixels` writes a ramp: pixel `i` of its
        /// target, in the order the executor returns them, is `(i, 0, 0,
        /// 255)`, so a test can tell which row lands where.
        pub fn ramp_reads(&mut self) {
            self.read_fill = Some([0, 0, 0, 255]);
            self.read_ramp = true;
        }

        /// From now on a `ReadPixels` writes `pattern(i)` into pixel `i`
        /// of its target, in the order the executor returns them: every
        /// component of every pixel can differ, so a conversion that
        /// mixes pixels or components shows.
        pub fn pattern_reads(&mut self, pattern: fn(usize) -> [u8; 4]) {
            self.read_fill = Some([0, 0, 0, 255]);
            self.read_pattern = Some(pattern);
        }

        /// How many of `context`'s streams and uploads the GPU has not read
        /// yet.
        pub fn unread_of(&self, context: u32) -> usize {
            self.unread.iter().filter(|&&(c, _, _, _)| c == context).count()
        }

        /// The bytes each submitted record reads from memory, as the GPU
        /// will read them, in submission and record order: an upload's
        /// source at its offset in the staging arena, a program's sources
        /// whole.
        pub fn reads(&self) -> &[Vec<u8>] {
            &self.reads
        }

        /// The `sync_file` fds exports and dups made that are still open.
        pub fn open_fds(&self) -> &[i32] {
            &self.open_fds
        }

        fn new_fd(&mut self) -> i32 {
            self.last_fd = self.last_fd.max(99) + 1;
            self.open_fds.push(self.last_fd);
            self.last_fd
        }

        /// How many kgpu trips the driver has made.
        pub fn calls(&self) -> usize {
            self.log.len()
        }

        pub fn log(&self) -> &[Call] {
            &self.log
        }

        /// Executor buffer `buffer`'s store as the submitted streams leave
        /// it, in whichever context holds it.
        pub fn exec_store(&self, buffer: u32) -> Option<&[u8]> {
            self.stores.iter().find(|((_, b), _)| *b == buffer).map(|(_, s)| &s[..])
        }

        /// Panics if the driver changed a stream the GPU has not read yet.
        fn check_unread(&self) {
            for (context, seqno, addr, bytes) in &self.unread {
                // SAFETY: a driver that keeps its contract keeps this memory
                // allocated and unchanged until the submission retires;
                // reading it is how the fake tests that contract.
                let now = unsafe { core::slice::from_raw_parts(*addr as *const u8, bytes.len()) };
                assert!(now == &bytes[..], "the driver changed context {context}'s stream or upload {seqno} before it retired");
            }
        }

        fn scripted(&mut self, op: FakeOp) -> Result<(), i32> {
            match self.script.iter().position(|&(o, _)| o == op) {
                Some(i) => Err(self.script.remove(i).unwrap().1),
                None => Ok(()),
            }
        }
    }

    impl crate::egl::native::WaylandNative for FakeDevice {
        fn wl_linked(&mut self) -> bool {
            self.wl.linked
        }

        fn wl_display_metadata(&mut self, native: usize) -> Option<u64> {
            self.log.push(Call::WlDisplayMetadata { native });
            self.wl.displays.get(&native).copied()
        }

        fn wlegl_acquire(
            &mut self,
            window: usize,
            display: usize,
            identity: u64,
        ) -> Result<(usize, crate::egl::native::WlEglFrame), i32> {
            self.log.push(Call::WlAcquire { window });
            if self.wl.displays.get(&display) != Some(&identity) {
                return Err(crate::egl::native::EINVAL);
            }
            let w = self.wl.windows.get_mut(&window).ok_or(crate::egl::native::EINVAL)?;
            if w.active {
                return Err(crate::egl::native::EBUSY);
            }
            w.active = true;
            w.refs += 1;
            Ok((window, w.frame(w.back)))
        }

        fn wlegl_prepare(&mut self, lease: usize) -> Result<crate::egl::native::WlEglFrame, i32> {
            self.log.push(Call::WlPrepare { lease });
            let w = self.wl.windows.get_mut(&lease).filter(|w| w.refs > 0 && !w.active);
            let w = w.ok_or(crate::egl::native::EINVAL)?;
            w.active = true;
            Ok(w.frame(w.back))
        }

        fn wlegl_prepare_present(&mut self, lease: usize) -> Result<crate::egl::native::WlEglFrame, i32> {
            let locked = DRIVER_LOCK_HELD.with(|held| held.get());
            self.log.push(Call::WlPreparePresent { lease, locked });
            let w = self.wl.windows.get_mut(&lease).filter(|w| w.refs > 0 && !w.active);
            let w = w.ok_or(crate::egl::native::EINVAL)?;
            if let Some((width, height)) = w.resize_at_prepare.take() {
                w.resize(lease, width, height);
            }
            if let Some((fd, handle)) = w.stray.take() {
                w.active = true;
                w.pending = Some(handle);
                return Ok(crate::egl::native::WlEglFrame { fd, ..w.frame(handle) });
            }
            loop {
                let free = w.slots.iter().copied().find(|h| !w.busy.contains(h));
                if let Some(free) = free {
                    w.active = true;
                    w.pending = Some(free);
                    return Ok(w.frame(free));
                }
                // Every front awaits wl_buffer.release: dispatch the
                // private queue.
                if !w.releases_on_dispatch || w.busy.is_empty() {
                    return Err(5);
                }
                w.busy.remove(0);
                self.log.push(Call::WlDispatchRelease { lease });
            }
        }

        fn wlegl_finish(&mut self, lease: usize, present: bool) -> bool {
            self.log.push(Call::WlFinish { lease, present });
            let Some(w) = self.wl.windows.get_mut(&lease).filter(|w| w.active) else { return false };
            w.active = false;
            if present && w.fail_presents > 0 {
                w.fail_presents -= 1;
                w.pending = None;
                return false;
            }
            match (w.pending.take(), present) {
                (Some(front), true) => {
                    w.busy.push(front);
                    w.commits.push((front, w.width, w.height));
                    true
                }
                (None, true) => false,
                (_, false) => true,
            }
        }

        fn wlegl_release_pending(&mut self, capsule: *mut crate::egl::native::WlEglRetirement) -> i32 {
            // SAFETY: the driver passes a leaked node's capsule.
            let c = unsafe { &mut *capsule };
            let lease = c.live as usize;
            self.log.push(Call::WlReleasePending { lease });
            if lease == 0 {
                return 1;
            }
            // As libwayland-egl: the reference and `live` go together, and
            // a lease it does not hold, or one with no reference left, is
            // an error that changes nothing.
            match self.wl.windows.get_mut(&lease).filter(|w| w.refs > 0) {
                Some(w) => {
                    w.refs -= 1;
                    c.live = core::ptr::null_mut();
                    1
                }
                None => crate::egl::native::WL_RETIRE_ERROR,
            }
        }

        fn wl_surface_hold(&mut self, window: usize) -> Result<usize, i32> {
            self.log.push(Call::WlSurfaceHold { window });
            let w = self.wl.windows.get_mut(&window).ok_or(crate::egl::native::EINVAL)?;
            w.holds += 1;
            Ok(window + 3)
        }

        fn wl_surface_release_pending(&mut self, capsule: *mut crate::egl::native::WlSurfaceRetirement) -> i32 {
            // SAFETY: the driver passes a leaked node's capsule.
            let c = unsafe { &mut *capsule };
            let hold = c.live as usize;
            self.log.push(Call::WlSurfaceRelease { hold });
            if hold == 0 {
                return 1;
            }
            match self.wl.windows.get_mut(&hold.wrapping_sub(3)).filter(|w| w.holds > 0) {
                Some(w) => {
                    w.holds -= 1;
                    c.live = core::ptr::null_mut();
                    1
                }
                None => crate::egl::native::WL_RETIRE_ERROR,
            }
        }

        fn wl_discard_inherited(&mut self, hold: usize, callback: usize, queue: usize) {
            self.log.push(Call::WlDiscardInherited { hold, callback, queue });
            self.wl.callbacks.retain(|&c| c != callback);
        }

        fn wl_drain_deferred(&mut self) -> bool {
            self.log.push(Call::WlDrain { locked: DRIVER_LOCK_HELD.with(|held| held.get()) });
            if self.wl.drain_again > 0 {
                self.wl.drain_again -= 1;
                return true;
            }
            false
        }

        fn wl_frames_create(&mut self, display: usize, window: usize) -> Result<crate::egl::native::WlFrames, i32> {
            self.log.push(Call::WlFramesCreate { display, window });
            Ok(crate::egl::native::WlFrames { display, queue: window + 1, surface: window + 2 })
        }

        fn wl_frame_request(&mut self, _frames: &crate::egl::native::WlFrames) -> Result<usize, i32> {
            self.wl.next_callback += 1;
            let callback = self.wl.next_callback;
            self.wl.callbacks.push(callback);
            self.log.push(Call::WlFrameRequest { callback });
            Ok(callback)
        }

        fn wl_frame_wait(&mut self, _frames: &crate::egl::native::WlFrames, callback: usize) -> Result<(), i32> {
            let locked = DRIVER_LOCK_HELD.with(|held| held.get());
            self.log.push(Call::WlFrameWait { callback, locked });
            let known = self.wl.callbacks.iter().position(|&c| c == callback).ok_or(crate::egl::native::EINVAL)?;
            self.wl.callbacks.remove(known);
            Ok(())
        }

        fn wl_frame_cancel(&mut self, callback: usize) {
            self.log.push(Call::WlFrameCancel { callback });
            self.wl.callbacks.retain(|&c| c != callback);
        }

        fn wl_frames_destroy(&mut self, _frames: crate::egl::native::WlFrames) {
            self.log.push(Call::WlFramesDestroy);
        }
    }

    impl crate::egl::native::Native for FakeDevice {
        fn gbm_linked(&mut self) -> bool {
            self.gbm.linked
        }

        fn gbm_device_metadata(&mut self, native: usize) -> Option<(i32, u64)> {
            self.log.push(Call::GbmDeviceMetadata { native });
            self.gbm.devices.get(&native).copied()
        }

        fn gbm_device_acquire_fd(&mut self, native: usize, identity: u64) -> Result<i32, i32> {
            self.log.push(Call::GbmAcquireFd { native, identity });
            match self.gbm.devices.get(&native) {
                Some(&(_, id)) if id == identity => Ok(self.new_fd()),
                _ => Err(crate::egl::native::EINVAL),
            }
        }

        fn gbm_surface_metadata(&mut self, window: usize) -> Option<crate::egl::native::SurfaceMetadata> {
            self.log.push(Call::GbmSurfaceMetadata { window });
            let s = self.gbm.surfaces.get(&window)?;
            Some(crate::egl::native::SurfaceMetadata { width: s.width, height: s.height, format: s.format, flags: s.flags })
        }

        fn gbm_bo_export(&mut self, bo: usize) -> Result<crate::egl::native::GbmBo, i32> {
            self.gbm.bos.get(&bo).copied().ok_or(crate::egl::native::EINVAL)
        }

        fn gbm_window_acquire(&mut self, window: usize) -> Result<(usize, crate::egl::native::GbmFrame), i32> {
            self.log.push(Call::GbmAcquire { window });
            if let Some(errno) = self.gbm.acquire_errno {
                return Err(errno);
            }
            let s = self.gbm.surfaces.get_mut(&window).ok_or(crate::egl::native::EINVAL)?;
            if s.owned {
                return Err(crate::egl::native::EBUSY);
            }
            let back = *s.handles.first().ok_or(crate::egl::native::EBUSY)?;
            s.owned = true;
            s.back = Some(back);
            Ok((window, fake_frame(s, back)))
        }

        fn gbm_window_prepare(&mut self, lease: usize) -> Result<crate::egl::native::GbmFrame, i32> {
            self.log.push(Call::GbmPrepare { lease });
            let s = self.gbm.surfaces.get_mut(&lease).filter(|s| s.owned && s.pending.is_none());
            let s = s.ok_or(crate::egl::native::EINVAL)?;
            let free = s
                .handles
                .iter()
                .copied()
                .find(|h| Some(*h) != s.back && Some(*h) != s.front && !s.locked.contains(h))
                .ok_or(crate::egl::native::EBUSY)?;
            s.pending = Some(free);
            Ok(fake_frame(s, free))
        }

        fn gbm_window_finish(&mut self, lease: usize, accepted: bool) {
            self.log.push(Call::GbmFinish { lease, accepted });
            if let Some(s) = self.gbm.surfaces.get_mut(&lease).filter(|s| s.owned)
                && let Some(pending) = s.pending.take()
                && accepted
            {
                s.front = Some(pending);
            }
        }

        fn gbm_window_release_pending(&mut self, capsule: *mut crate::egl::native::GbmRetirement) {
            // SAFETY: the driver passes a node of its leaked capsule list.
            let c = unsafe { &mut *capsule };
            let live = c.live as usize;
            self.log.push(Call::GbmReleasePending { live });
            if live == 0 {
                // A retry of a pending retirement.
                if self.gbm.stall_retirements == 0 {
                    c.retired = core::ptr::null_mut();
                } else {
                    self.gbm.stall_retirements -= 1;
                }
                return;
            }
            if self.gbm.stall_retirements > 0 {
                self.gbm.stall_retirements -= 1;
                c.retired = c.live;
            }
            if let Some(s) = self.gbm.surfaces.get_mut(&live) {
                s.owned = false;
                s.back = None;
                s.front = None;
                s.pending = None;
            }
            c.live = core::ptr::null_mut();
        }
    }

    /// The frame libgbm describes for slot `handle` of `s`: the device fd
    /// is 3 in every fake.
    fn fake_frame(s: &FakeGbmSurface, handle: u32) -> crate::egl::native::GbmFrame {
        crate::egl::native::GbmFrame {
            fd: 3,
            handle,
            width: s.width,
            height: s.height,
            format: s.format,
            pitch: s.width * 4,
            ..crate::egl::native::GbmFrame::EMPTY
        }
    }

    impl Device for FakeDevice {
        fn context_create(&mut self) -> Result<u32, i32> {
            self.log.push(Call::ContextCreate);
            self.scripted(FakeOp::ContextCreate)?;
            self.next_context += 1;
            Ok(self.next_context)
        }

        fn context_destroy(&mut self, context: u32) -> Result<(), i32> {
            self.log.push(Call::ContextDestroy { context });
            self.scripted(FakeOp::ContextDestroy)?;
            // A destroyed context's unread streams stay unread and keep
            // being checked: the GPU worker may still copy one after the
            // destroy, so a driver that destroyed before its work retired
            // must still keep them unchanged (Ruling S13 makes it wait).
            Ok(())
        }

        fn submit(&mut self, context: u32, stream: &[u8], buffers: &[Buffer]) -> Result<u64, i32> {
            let decoded = kgpu_stream::decode(stream)
                .unwrap_or_else(|e| panic!("the driver submitted an undecodable stream: {e:?}"));
            let stream_context = decoded.context;
            let commands = decoded
                .records
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_else(|e| panic!("the driver submitted a malformed record: {e:?}"));
            self.log.push(Call::Submit { context, stream_context, commands, buffers: buffers.to_vec() });
            self.check_unread();
            self.scripted(FakeOp::Submit)?;
            self.next_seqno += 1;
            if self.read_fill.is_some() {
                for c in commands_of(&self.log) {
                    if let Command::ReadPixels { buffer, .. } = c {
                        let b = buffers[buffer as usize];
                        self.pending_reads.push((context, self.next_seqno, b.addr as usize, b.len as usize));
                    }
                }
            }
            self.model_stores(context, buffers);
            self.unread.push((context, self.next_seqno, stream.as_ptr() as usize, stream.to_vec()));
            // A BO entry names device storage, not memory (ruling G9).
            let bo = wasm_posix_shared::kgpu::KGPU_ACCESS_BO;
            for b in buffers.iter().filter(|b| b.access & super::KGPU_ACCESS_READ != 0 && b.access & bo == 0) {
                // SAFETY: the driver hands the kernel only live ranges it
                // owns; the fake reads them as the GPU would.
                let bytes = unsafe { core::slice::from_raw_parts(b.addr as usize as *const u8, b.len as usize) }.to_vec();
                self.unread.push((context, self.next_seqno, b.addr as usize, bytes));
            }
            for (src, offset, len) in commands_of(&self.log).iter().flat_map(read_sources) {
                let b = buffers[src as usize];
                assert!(b.access & super::KGPU_ACCESS_READ != 0 && b.access & bo == 0, "a source is a READ memory entry");
                let len = len.unwrap_or(b.len);
                assert!(u64::from(offset) + u64::from(len) <= u64::from(b.len), "a source past its entry's end");
                // SAFETY: as above, inside the entry (checked).
                let bytes = unsafe {
                    core::slice::from_raw_parts((b.addr as usize + offset as usize) as *const u8, len as usize)
                };
                self.reads.push(bytes.to_vec());
            }
            Ok(self.next_seqno)
        }

        fn wait(&mut self, context: u32, seqno: u64, timeout_ns: i64) -> Result<(), i32> {
            self.log.push(Call::Wait { context, seqno, timeout_ns });
            #[cfg(test)]
            self.waits_under_lock.push(DRIVER_LOCK_HELD.with(|held| held.get()));
            self.check_unread();
            if let Err(errno) = self.scripted(FakeOp::Wait) {
                // -EIO: the renderer lost the context, and the kernel has
                // retired all of its work; the GPU reads none of it now.
                if errno == -5 {
                    self.unread.retain(|&(c, _, _, _)| c != context);
                }
                return Err(errno);
            }
            self.unread.retain(|&(c, s, _, _)| c != context || s > seqno);
            for (_, _, addr, bytes) in self.pending_writes.iter().filter(|&&(c, s, _, _)| c == context && s <= seqno) {
                // SAFETY: a readback target stays allocated and writable
                // until its submission retires, which this wait reports.
                unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), *addr as *mut u8, bytes.len()) };
            }
            self.pending_writes.retain(|&(c, s, _, _)| c != context || s > seqno);
            if let Some(rgba) = self.read_fill {
                for &(_, _, addr, len) in self.pending_reads.iter().filter(|&&(c, s, _, _)| c == context && s <= seqno) {
                    // SAFETY: a readback target stays allocated and
                    // writable until its submission retires, which this
                    // wait reports.
                    let dst = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) };
                    for (i, px) in dst.chunks_exact_mut(4).enumerate() {
                        px.copy_from_slice(&rgba);
                        if self.read_ramp {
                            px[0] = i as u8;
                        }
                        if let Some(pattern) = self.read_pattern {
                            px.copy_from_slice(&pattern(i));
                        }
                    }
                }
                self.pending_reads.retain(|&(c, s, _, _)| c != context || s > seqno);
            }
            Ok(())
        }

        fn status(&mut self, context: u32) -> Result<(i32, u32), i32> {
            self.status_of(context)
        }

        fn fence_export(&mut self, context: u32, seqno: u64) -> Result<i32, i32> {
            self.export_of(context, seqno)
        }

        /// Ready unless a scripted error (such as `-ETIME`) answers it.
        fn fd_wait(&mut self, fd: i32, timeout_ns: i64) -> Result<(), i32> {
            self.log.push(Call::FdWait { fd, timeout_ns });
            #[cfg(test)]
            self.waits_under_lock.push(DRIVER_LOCK_HELD.with(|held| held.get()));
            self.scripted(FakeOp::FdWait)
        }

        fn fd_is_sync_file(&mut self, fd: i32) -> bool {
            !self.non_sync_fds.contains(&fd)
        }

        fn fd_dup(&mut self, fd: i32) -> Result<i32, i32> {
            self.log.push(Call::FdDup { fd });
            self.scripted(FakeOp::FdDup)?;
            Ok(self.new_fd())
        }

        fn drm_open(&mut self) -> Result<i32, i32> {
            self.log.push(Call::DrmOpen);
            Ok(self.new_fd())
        }

        fn prime_to_handle(&mut self, drm: i32, prime_fd: i32) -> Result<u32, i32> {
            self.log.push(Call::PrimeToHandle { drm, prime_fd });
            let Some(d) = self.dmabufs.get(&prime_fd).copied() else { return Err(-9) };
            let next = self.handles.len() as u32 + 1;
            Ok(*self.handles.entry(d.bo).or_insert(next))
        }

        fn gem_close(&mut self, drm: i32, handle: u32) {
            self.log.push(Call::GemClose { drm, handle });
            self.handles.retain(|_, h| *h != handle);
        }

        fn bo_is_cpu(&mut self, drm: i32, handle: u32) -> bool {
            self.log.push(Call::BoIsCpu { drm, handle });
            self.handle_bo(handle).is_some_and(|d| d.cpu)
        }

        fn bo_check_format(&mut self, drm: i32, handle: u32, fourcc: u32) -> Result<(), i32> {
            self.log.push(Call::BoCheckFormat { drm, handle, fourcc });
            let d = self.handle_bo(handle).ok_or(-2)?;
            match wasm_posix_shared::kgpu::kgpu_bo_rgb_only(fourcc) {
                _ if d.cpu => Ok(()),
                Some(rgb) if rgb == d.rgb_only => Ok(()),
                _ => Err(-22),
            }
        }

        fn dmabuf_size(&mut self, fd: i32) -> Result<u64, i32> {
            self.dmabufs.get(&fd).map(|d| d.size).ok_or(-9)
        }

        fn fd_close(&mut self, fd: i32) {
            self.log.push(Call::FdClose { fd });
            self.open_fds.retain(|&open| open != fd);
        }
    }

    impl FakeDevice {
        fn status_of(&mut self, context: u32) -> Result<(i32, u32), i32> {
            self.log.push(Call::Status { context });
            self.scripted(FakeOp::Status)?;
            Ok(self.statuses.get(&context).copied().unwrap_or((0, super::KGPU_RESET_NONE)))
        }

        fn export_of(&mut self, context: u32, seqno: u64) -> Result<i32, i32> {
            self.log.push(Call::FenceExport { context, seqno });
            self.scripted(FakeOp::FenceExport)?;
            Ok(self.new_fd())
        }

        /// Applies the last logged submit's buffer records to `stores`, as
        /// the executor would run them, and queues each `BufferRead`'s
        /// result for its retirement.
        fn model_stores(&mut self, context: u32, buffers: &[Buffer]) {
            // SAFETY: the driver hands the kernel only live ranges it owns.
            // The `len` bytes at `offset` of entry `i` (stream version 20),
            // which the entry must hold, as the executor checks.
            let entry = |i: u32, offset: u32, len: u32| unsafe {
                let b = buffers[i as usize];
                assert!(offset as u64 + len as u64 <= b.len as u64, "a source past its entry's end");
                core::slice::from_raw_parts((b.addr as usize + offset as usize) as *const u8, len as usize).to_vec()
            };
            for c in commands_of(&self.log) {
                match c {
                    Command::BufferData { buffer, size, src, src_offset, .. } => {
                        let store = if src == kgpu_stream::buf::NO_SOURCE {
                            alloc::vec![0; size as usize]
                        } else {
                            entry(src, src_offset, size)
                        };
                        self.stores.insert((context, buffer), store);
                    }
                    Command::BufferSubData { buffer, offset, size, src, src_offset } => {
                        let at = offset as usize;
                        let store = self.stores.get_mut(&(context, buffer)).expect("a store the driver specified");
                        store[at..at + size as usize].copy_from_slice(&entry(src, src_offset, size));
                    }
                    Command::BufferDestroy { buffer } => {
                        self.stores.remove(&(context, buffer));
                    }
                    Command::BufferCopy { read, write, read_offset, write_offset, size } => {
                        let source = &self.stores[&(context, read)];
                        let bytes = source[read_offset as usize..][..size as usize].to_vec();
                        let store = self.stores.get_mut(&(context, write)).expect("a store the driver specified");
                        store[write_offset as usize..][..size as usize].copy_from_slice(&bytes);
                    }
                    // The read's pixels, as `fill_reads` makes them, in row
                    // order: RGBA8 bytes, or their values over 255 as floats.
                    Command::ReadPixelsToBuffer(r) => {
                        let Some(rgba) = self.read_fill else { continue };
                        let float = r.type_ == kgpu_stream::tex::FLOAT;
                        let unit = if float { 16 } else { 4 };
                        let store = self.stores.get_mut(&(context, r.buffer)).expect("a store the driver specified");
                        for j in 0..r.h as usize {
                            let row = if r.flip { r.h as usize - 1 - j } else { j };
                            let at = r.offset as usize + row * r.stride as usize;
                            for i in 0..r.w as usize {
                                let mut px = rgba;
                                if self.read_ramp {
                                    px[0] = (j * r.w as usize + i) as u8;
                                }
                                if let Some(pattern) = self.read_pattern {
                                    px = pattern(j * r.w as usize + i);
                                }
                                let dst = &mut store[at + i * unit..][..unit];
                                if float {
                                    for (d, v) in dst.chunks_exact_mut(4).zip(px) {
                                        d.copy_from_slice(&(f32::from(v) / 255.0).to_le_bytes());
                                    }
                                } else {
                                    dst.copy_from_slice(&px);
                                }
                            }
                        }
                    }
                    // A capture writes its ranges, each point's bytes 0xA0
                    // plus the point's index, so a test sees which landed.
                    Command::FeedbackDraw(f) => {
                        for (i, r) in f.ranges[..f.points()].iter().enumerate() {
                            let store =
                                self.stores.get_mut(&(context, r.buffer)).expect("a store the driver specified");
                            store[r.offset as usize..][..r.size as usize].fill(0xA0 + i as u8);
                        }
                    }
                    Command::BufferRead { buffer, offset, size, dst } => {
                        let store = self.stores.get(&(context, buffer)).map_or(&[][..], |s| &s[..]);
                        let bytes = store[offset as usize..(offset + size) as usize].to_vec();
                        let addr = buffers[dst as usize].addr as usize;
                        self.pending_writes.push((context, self.next_seqno, addr, bytes));
                    }
                    Command::QueryEnd { dst, .. } if dst != kgpu_stream::query::NO_RESULT => {
                        let b = buffers[dst as usize];
                        assert!(b.len >= kgpu_stream::query::RESULT_BYTES, "a query result entry too small");
                        let bytes = self.query_result.to_le_bytes().to_vec();
                        self.pending_writes.push((context, self.next_seqno, b.addr as usize, bytes));
                    }
                    _ => {}
                }
            }
        }
    }

    /// The memory a record reads: (entry, offset, length, or the whole
    /// entry for `None`) each.
    fn read_sources(c: &Command) -> Vec<(u32, u32, Option<u32>)> {
        use kgpu_stream::{buf, tex, uni};
        let tight = |w, h, f, t| tex::tight_bytes(w, h, f, t).map(|n| n as u32);
        let es3_tight = |w, h, d, f, t| tex::es3_tight_bytes(w, h, d, f, t).map(|n| n as u32);
        match *c {
            Command::BufferData { src, size, src_offset, .. } if src != buf::NO_SOURCE => vec![(src, src_offset, Some(size))],
            Command::BufferSubData { src, size, src_offset, .. } => vec![(src, src_offset, Some(size))],
            Command::TextureImage(t) if t.buffer != tex::NO_BUFFER => {
                vec![(t.buffer, t.buffer_offset, tight(t.width, t.height, t.format, t.type_))]
            }
            Command::TextureSubImage(t) => vec![(t.buffer, t.buffer_offset, tight(t.width, t.height, t.format, t.type_))],
            Command::TexImage(t) if t.buffer != tex::NO_BUFFER => {
                vec![(t.buffer, t.buffer_offset, es3_tight(t.width, t.height, t.depth, t.format, t.type_))]
            }
            Command::TexSubImage(t) => {
                vec![(t.buffer, t.buffer_offset, es3_tight(t.width, t.height, t.depth, t.format, t.type_))]
            }
            Command::UniformData(u) if u.src != uni::INLINE => {
                vec![(u.src, u.src_offset, uni::values(u.type_, u.count).map(|n| 4 * n))]
            }
            Command::ProgramCreate(p) => vec![(p.vertex, 0, None), (p.fragment, 0, None), (p.interface, 0, None)],
            _ => Vec::new(),
        }
    }

    /// The commands of the last logged submit.
    fn commands_of(log: &[Call]) -> Vec<Command> {
        match log.last() {
            Some(Call::Submit { commands, .. }) => commands.clone(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kgpu_stream::{Command, Encoder};

    const EIO: i32 = 5;

    #[test]
    fn the_fake_records_and_decodes_every_trip() {
        let mut device = FakeDevice::new();
        let context = device.context_create().unwrap();
        assert_eq!(context, 1);
        let mut bytes = [0u8; 128];
        let mut encoder = Encoder::new(&mut bytes, context);
        encoder.clear_color(0.0, 0.5, 1.0, 1.0).unwrap();
        encoder.clear(kgpu_stream::CLEAR_COLOR_BIT).unwrap();
        let len = encoder.finish().unwrap();
        let pixels = Buffer::memory(0x1000, 64, KGPU_ACCESS_WRITE);
        assert_eq!(device.submit(context, &bytes[..len], &[pixels]), Ok(1));
        assert_eq!(device.wait(context, 1, -1), Ok(()));
        assert_eq!(device.context_destroy(context), Ok(()));
        assert_eq!(device.calls(), 4);
        assert_eq!(device.log()[1], Call::Submit {
            context,
            stream_context: context,
            commands: vec![
                Command::ClearColor { r: 0.0, g: 0.5, b: 1.0, a: 1.0 },
                Command::Clear { mask: kgpu_stream::CLEAR_COLOR_BIT },
            ],
            buffers: vec![pixels],
        });
        assert_eq!(device.log()[2], Call::Wait { context, seqno: 1, timeout_ns: -1 });
    }

    #[test]
    fn a_scripted_error_answers_one_call_of_its_operation() {
        let mut device = FakeDevice::new();
        device.fail_next(FakeOp::Wait, -EIO);
        let context = device.context_create().unwrap();
        assert_eq!(device.wait(context, 1, 0), Err(-EIO));
        assert_eq!(device.wait(context, 1, 0), Ok(()));
        // A failed call is still a trip.
        assert_eq!(device.calls(), 3);
    }

    #[test]
    fn an_interrupted_call_is_reissued() {
        // Task 6 review I2: a submission parked on a foreign fence answers
        // -EINTR when a caught handler runs; the driver re-issues it.
        let mut answers = vec![Err(-4), Err(-4), Ok(7u64)];
        let mut calls = 0;
        assert_eq!(super::retry_interrupted(|| { calls += 1; answers.remove(0) }), Ok(7));
        assert_eq!(calls, 3);
        // Any other error is the call's answer.
        assert_eq!(super::retry_interrupted(|| Err::<u64, i32>(-5)), Err(-5));
    }

    #[test]
    fn an_interrupted_wait_is_reissued_for_the_time_left() {
        // Task 7 review M3: each re-issue waits only until the deadline,
        // and one interrupted after it answers -ETIME.
        let clock = core::cell::Cell::new(1_000i64);
        let mut asked = Vec::new();
        let result = super::wait_until_deadline(100, || clock.get(), |left| {
            asked.push(left);
            clock.set(clock.get() + 40);
            Err(-4)
        });
        assert_eq!(result, Err(-62));
        assert_eq!(asked, vec![100, 60, 20]);
        // A wait that completes answers its result; untimed waits re-issue
        // as before.
        let mut answers = vec![Err(-4), Ok(())];
        assert_eq!(super::wait_until_deadline(100, || 0, |_| answers.remove(0)), Ok(()));
        let mut asked = Vec::new();
        let mut answers = vec![Err(-4), Err(-4), Ok(())];
        assert_eq!(super::wait_until_deadline(-1, || 0, |t| { asked.push(t); answers.remove(0) }), Ok(()));
        assert_eq!(asked, vec![-1, -1, -1]);
    }

    #[test]
    #[should_panic(expected = "undecodable stream")]
    fn the_fake_refuses_an_undecodable_stream() {
        let _ = FakeDevice::new().submit(1, &[0u8; 16], &[]);
    }
}
