// The old GL stack's requests after the Rust GPU switch.
//
// The ABI-56 program surface still records the old stack's ioctl
// contracts (`GLIO_*` and the `WPK_*` image and fence requests), because
// programs built against the C libEGL/libGLESv2 carry them. The kernel no
// longer serves them: every such request answers ENODEV with one kmsg
// line per process, on any computer, and touches nothing.
//
// Included into `syscalls::tests` (include!) so the same `MockHostIO`
// drives them.

use super::*;
use crate::dri::kgpu::DisplayGuard;
use wasm_posix_shared::dri::*;

/// Every old-stack request number the frozen ABI-56 records name. Written
/// out here, not taken from the kernel's own list, so the kernel's list is
/// checked against the records.
const OLD_GL_REQUESTS: [u32; 17] = [
    wasm_posix_shared::gl::GLIO_INIT,
    wasm_posix_shared::gl::GLIO_TERMINATE,
    wasm_posix_shared::gl::GLIO_CREATE_CONTEXT,
    wasm_posix_shared::gl::GLIO_DESTROY_CONTEXT,
    wasm_posix_shared::gl::GLIO_CREATE_SURFACE,
    wasm_posix_shared::gl::GLIO_DESTROY_SURFACE,
    wasm_posix_shared::gl::GLIO_MAKE_CURRENT,
    wasm_posix_shared::gl::GLIO_SUBMIT,
    wasm_posix_shared::gl::GLIO_PRESENT,
    wasm_posix_shared::gl::GLIO_QUERY,
    wasm_posix_shared::gl::GLIO_UPDATE_SURFACE,
    wasm_posix_shared::gl::GLIO_SUBMIT_QUERY,
    DRM_IOCTL_WPK_BIND_FOREIGN_TEXTURE,
    DRM_IOCTL_WPK_IMPORT_IMAGE,
    DRM_IOCTL_WPK_EXPORT_IMAGE,
    DRM_IOCTL_WPK_IMPORT_PLANAR_IMAGE,
    wasm_posix_shared::dri_sync::DRM_IOCTL_WPK_EXPORT_FENCE,
];

const REFUSAL: &str = "old-stack GL request refused: the Rust GPU switch removed it; \
                       relink against the SDK's libEGL/libGLESv2";

struct Locked {
    _registry: std::sync::MutexGuard<'static, ()>,
    _master: std::sync::MutexGuard<'static, ()>,
}

fn locked() -> Locked {
    let master = crate::dri::master::lock_for_test();
    crate::dri::kms::reset_for_test();
    let registry = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    crate::dri::bo::reset_registry();
    crate::kmsg::reset_test_ring();
    Locked { _registry: registry, _master: master }
}

/// A zeroed argument of the request's recorded wasm32 size.
fn argument(request: u32) -> Vec<u8> {
    let size = wasm_posix_shared::ioctl_contract::request_contract(request)
        .expect("an old-stack request keeps its frozen contract")
        .size_for_pointer_width(4)
        .unwrap_or(0);
    alloc::vec![0u8; size as usize]
}

fn refusals_logged(pid: u32) -> usize {
    let needle = alloc::format!("{REFUSAL} (pid {pid})");
    let needle = needle.as_bytes();
    crate::kmsg::with_ring(|ring| (ring.oldest_seq()..ring.head_seq())
        .filter(|&seq| ring.read_at(seq).is_ok_and(|r| r.text.windows(needle.len()).any(|w| w == needle)))
        .count())
}

/// What a refused request must leave as it was: the descriptor table,
/// each DRI description's GEM names and the BO registry's next id.
fn snapshot(proc: &Process) -> (Vec<i32>, Vec<Vec<(u32, u32)>>, crate::dri::BoId) {
    let fds: Vec<i32> = (0..64).filter(|&fd| proc.fd_table.get(fd).is_ok()).collect();
    let names = fds.iter().filter_map(|&fd| {
        let index = proc.fd_table.get(fd).ok()?.ofd_ref.0;
        let dri = proc.ofd_table.get(index)?.dri()?;
        let mut handles: Vec<(u32, u32)> = dri.gem.borrow().handles.iter().map(|(&h, &b)| (h, b)).collect();
        handles.sort();
        Some(handles)
    }).collect();
    (fds, names, crate::dri::bo::next_id_for_test())
}

fn refuse_every_request(display: bool) {
    let _l = locked();
    let _display = display.then(DisplayGuard::on);
    for (pid, node) in [(7u32, &b"/dev/dri/renderD128"[..]), (8, &b"/dev/dri/card0"[..])] {
        let mut proc = Process::new(pid);
        let mut host = MockHostIO::new();
        let fd = sys_open(&mut proc, &mut host, node, O_RDWR, 0).unwrap();
        for request in OLD_GL_REQUESTS {
            let mut buf = argument(request);
            assert_eq!(sys_ioctl(&mut proc, &mut host, fd, request, &mut buf), Err(Errno::ENODEV),
                "request {request:#x} on {} (display computer: {display})",
                core::str::from_utf8(node).unwrap());
        }
        assert_eq!(refusals_logged(pid), 1, "one kmsg line for pid {pid}");
    }
}

#[test]
fn old_gl_requests_answer_enodev() {
    refuse_every_request(false);
    refuse_every_request(true);
}

#[test]
fn old_gl_answer_changes_no_state() {
    let _l = locked();
    let mut proc = Process::new(9);
    let mut host = MockHostIO::new();
    let fd = sys_open(&mut proc, &mut host, b"/dev/dri/card0", O_RDWR, 0).unwrap();
    // A live buffer the refused requests could name.
    let dumb = kms_ioctl(&mut proc, &mut host, fd, DRM_IOCTL_MODE_CREATE_DUMB,
        WpkDrmModeCreateDumb { width: 16, height: 16, bpp: 32, ..Default::default() }).unwrap();
    let before = snapshot(&proc);
    for request in OLD_GL_REQUESTS {
        let mut buf = argument(request);
        // Name the live buffer wherever the argument's first word is a
        // handle, so a request that reached its handler would see it.
        if buf.len() >= 4 {
            buf[..4].copy_from_slice(&dumb.handle.to_le_bytes());
        }
        assert_eq!(sys_ioctl(&mut proc, &mut host, fd, request, &mut buf), Err(Errno::ENODEV),
            "request {request:#x}");
        assert_eq!(snapshot(&proc), before, "request {request:#x} changed DRI, BO or fd state");
    }
}
