//! The old GL stack's requests, refused since the Rust GPU switch.
//!
//! Programs built against the C libEGL/libGLESv2 that the SDK shipped
//! before the switch drive GL through Kandelo-private DRM requests: the
//! `GLIO_*` session requests and the `WPK_*` image and fence requests. The
//! frozen ABI-56 records still describe them (`wasm_posix_shared::gl` and
//! the ioctl contracts), because such programs carry them. The kernel no
//! longer serves them: GL now runs through the kgpu driver, `kandelo-gl`,
//! which the SDK links as `-lEGL -lGLESv2`.
//!
//! WHY a refusal and not a removal: an unknown request would answer
//! `ENOSYS` or `EINVAL` depending on how far it got. `ENODEV` says the GL
//! device the program asked for is absent, which is what libEGL already
//! reports as an initialization failure, and it is the answer a kgpu
//! display computer gave old-stack contexts before the switch. One kmsg line
//! per process names the reason and the remedy.

use crate::process::HostIO;
use wasm_posix_shared::Errno;

/// Whether `request` is one of the old stack's requests.
pub(crate) fn is_old_gl_request(request: u32) -> bool {
    use wasm_posix_shared::dri::*;
    use wasm_posix_shared::gl;
    (gl::GLIO_INIT..=gl::GLIO_SUBMIT_QUERY).contains(&request)
        || matches!(
            request,
            DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE
                | DRM_IOCTL_WPK_IMPORT_IMAGE
                | DRM_IOCTL_WPK_EXPORT_IMAGE
                | DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE
                | wasm_posix_shared::dri_sync::DRM_IOCTL_WPK_EXPORT_FENCE
        )
}

/// The answer to an old-stack request from process `pid`: `ENODEV`, with
/// one kmsg line the first time that process asks. Nothing else changes.
pub(crate) fn refuse_old_gl(host: &mut dyn HostIO, pid: u32) -> Errno {
    if crate::dri::kgpu::note_old_gl_refused(pid) {
        crate::kmsg::klog(
            host,
            crate::kmsg::KlogSite::HostCapabilityUnavailable,
            format_args!(
                "old-stack GL request refused: the Rust GPU switch removed it; \
                 relink against the SDK's libEGL/libGLESv2 (pid {pid})"
            ),
        );
    }
    Errno::ENODEV
}
