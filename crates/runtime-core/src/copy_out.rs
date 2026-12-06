//! Kernel copy-outs into grouped images.
//!
//! Fork aliases a grouped image's private frames into kernel custody and
//! marks them copy-on-write (PTE bit 2). The guest and the process Worker
//! break an alias before they store into it. The kernel copies syscall
//! results into guest memory through [`HostIO::proc_write_bytes`] from inside
//! a kernel entry, which the host may not re-enter, so the kernel must break
//! first, itself. Otherwise a `waitpid` status, a `read` buffer or a
//! `getrandom` result landing in a page the process has not touched since
//! fork would fail with `EFAULT`.
//!
//! The break needs the [`MemoryGroups`] that live inside the
//! `ProcessTable`, while the syscall code that writes holds `&mut Process`
//! borrowed from the same table and only a `&mut dyn HostIO`. The kernel
//! frame that borrows the caller splits the table instead
//! (`ProcessTable::current_process_locks_and_copy_out` and its peers), which
//! yields a [`CopyOut`] beside the process borrow. [`CopyOut::host`] wraps the
//! frame's host in a [`CopyOutHost`] whose `proc_write_bytes` breaks the
//! written range for the bound task before it forwards the write. Every
//! other method forwards unchanged, so no syscall signature changes and a
//! write the syscall discovers deep inside it (an iovec, a DRM ioctl's array
//! pointer) is covered exactly.
//!
//! Only a process whose image can hold a copy-on-write page pays for this.
//! [`CopyOut::host`] decides once per frame, with one lookup, and otherwise
//! hands back the frame's own host: an ungrouped process, or a grouped one
//! whose group has nothing in copy-on-write custody, copies out exactly as
//! it did before copy-on-write existed. The answer cannot go stale inside the
//! frame. The frame holds `&mut MemoryGroups` for as long as the host lives,
//! so no fork can alias a frame and no image can appear meanwhile, and the
//! wrapper's own breaks only release shares.
//!
//! A write to a pid other than the bound one is not broken. No current
//! copy-out writes into another process.
//!
//! Because the break runs at write time, a refused break (`ENOMEM`, no free
//! frame) arrives after the syscall has consumed its input (pipe bytes,
//! epoll events, a child event, a System V message), as an `EFAULT` on a bad
//! pointer already does.

use wasm_posix_shared::{Errno, WasmStat, WasmStatfs};

use crate::memory_group::MemoryGroups;
use core::ops::{Deref, DerefMut};

use crate::process::{HostAppendOutcome, HostIO, Process};

/// The errno for a failed `proc_write_bytes`: `ENOMEM` when a copy-on-write
/// break found no free frame, `EIO` when it found the group's custody
/// corrupt (the break has already contained the image), otherwise `EFAULT`,
/// as every copy-out has always answered. The host answers only `EFAULT`
/// or `ENOMEM` itself.
pub fn copy_out_error(result: i32) -> Errno {
    if result == -(Errno::ENOMEM as i32) {
        Errno::ENOMEM
    } else if result == -(Errno::EIO as i32) {
        Errno::EIO
    } else {
        Errno::EFAULT
    }
}

/// The memory groups, lent by a `ProcessTable` split borrow to a frame that
/// copies results out to the process it borrows.
pub struct CopyOut<'a> {
    groups: &'a mut MemoryGroups,
}

impl<'a> CopyOut<'a> {
    pub(crate) fn new(groups: &'a mut MemoryGroups) -> Self {
        Self { groups }
    }

    /// A host whose copy-outs to `process` break copy-on-write first, or
    /// `host` itself when no copy-out in this frame can meet a
    /// copy-on-write page (see the module documentation).
    pub fn host<'b>(&'b mut self, host: &'b mut dyn HostIO, process: &Process) -> FrameHost<'b> {
        FrameHost::new(host, self.groups, process.pid, process.exec_generation)
    }
}

/// The host a kernel frame copies out through: the frame's own host, or a
/// [`CopyOutHost`] around it when the bound image can hold a copy-on-write
/// page. Both deref to `dyn HostIO`, so the frame passes `&mut host`
/// wherever it passed its host before.
pub struct FrameHost<'a>(FrameHostKind<'a>);

enum FrameHostKind<'a> {
    Plain(&'a mut dyn HostIO),
    Breaking(CopyOutHost<'a>),
}

impl<'a> FrameHost<'a> {
    pub(crate) fn new(host: &'a mut dyn HostIO, groups: &'a mut MemoryGroups, pid: u32,
        generation: u64,
    ) -> Self {
        if groups.kernel_copy_out_may_break(pid, generation) {
            Self(FrameHostKind::Breaking(CopyOutHost::new(host, groups, pid, generation)))
        } else {
            Self(FrameHostKind::Plain(host))
        }
    }
}

impl FrameHost<'_> {
    /// Whether this frame's copy-outs break copy-on-write first.
    #[cfg(test)]
    pub(crate) fn breaks_copy_on_write(&self) -> bool {
        matches!(self.0, FrameHostKind::Breaking(_))
    }
}

impl<'a> Deref for FrameHost<'a> {
    type Target = dyn HostIO + 'a;
    fn deref(&self) -> &Self::Target {
        match &self.0 {
            FrameHostKind::Plain(host) => &**host,
            FrameHostKind::Breaking(host) => host,
        }
    }
}

impl<'a> DerefMut for FrameHost<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match &mut self.0 {
            FrameHostKind::Plain(host) => &mut **host,
            FrameHostKind::Breaking(host) => host,
        }
    }
}

/// A [`HostIO`] that breaks copy-on-write over every range it copies out to
/// one task's grouped image before the host writes it. See the module
/// documentation.
pub struct CopyOutHost<'a> {
    host: &'a mut dyn HostIO,
    groups: &'a mut MemoryGroups,
    pid: u32,
    generation: u64,
}

impl<'a> CopyOutHost<'a> {
    pub(crate) fn new(host: &'a mut dyn HostIO, groups: &'a mut MemoryGroups, pid: u32,
        generation: u64,
    ) -> Self {
        Self { host, groups, pid, generation }
    }
}

// Every method forwards to the wrapped host except `proc_write_bytes`. The
// `forwards_every_host_method` test below fails when HostIO gains a method
// this impl does not forward: a defaulted method left out here would
// silently answer its default instead of reaching the host.
impl HostIO for CopyOutHost<'_> {
    fn proc_write_bytes(&mut self, pid: i32, addr: u64, src: &[u8]) -> i32 {
        if pid as u32 == self.pid && !src.is_empty() {
            let broken = self.groups.break_kernel_copy_out(self.pid, self.generation, addr,
                src.len() as u64, &mut *self.host);
            if let Err(error) = broken {
                return -(error as i32);
            }
        }
        self.host.proc_write_bytes(pid, addr, src)
    }

    fn host_openat(&mut self, dir: i64, name: &[u8], flags: u32, mode: u32) -> Result<i64, Errno> { self.host.host_openat(dir, name, flags, mode) }
    fn host_close(&mut self, handle: i64) -> Result<(), Errno> { self.host.host_close(handle) }
    fn host_read(&mut self, handle: i64, buf: &mut [u8]) -> Result<usize, Errno> { self.host.host_read(handle, buf) }
    fn host_write(&mut self, handle: i64, buf: &[u8]) -> Result<usize, Errno> { self.host.host_write(handle, buf) }
    fn host_append(&mut self, handle: i64, buf: &[u8], limit: Option<u64>) -> Result<HostAppendOutcome, Errno> { self.host.host_append(handle, buf, limit) }
    fn host_pread(&mut self, handle: i64, buf: &mut [u8], offset: i64) -> Result<usize, Errno> { self.host.host_pread(handle, buf, offset) }
    fn fetch_deferred(&mut self, uri: &[u8], buf: &mut [u8], offset: u64, size: u64) -> Result<usize, Errno> { self.host.fetch_deferred(uri, buf, offset, size) }
    fn discard_deferred(&mut self, uri: &[u8]) { self.host.discard_deferred(uri) }
    fn exchange_source_read(&mut self, source: u64, offset: u64, buf: &mut [u8]) -> Result<usize, Errno> { self.host.exchange_source_read(source, offset, buf) }
    fn group_memory_create(&mut self, resource: u64, initial: u32, maximum: u32) -> Result<(), Errno> { self.host.group_memory_create(resource, initial, maximum) }
    fn group_memory_drop(&mut self, resource: u64) -> Result<(), Errno> { self.host.group_memory_drop(resource) }
    fn group_memory_pages(&self, resource: u64) -> Result<u32, Errno> { self.host.group_memory_pages(resource) }
    fn group_memory_grow(&mut self, resource: u64, additional: u32) -> Result<u32, Errno> { self.host.group_memory_grow(resource, additional) }
    fn group_memory_read(&self, resource: u64, address: u32, output: &mut [u8]) -> Result<(), Errno> { self.host.group_memory_read(resource, address, output) }
    fn group_memory_write(&mut self, resource: u64, address: u32, input: &[u8]) -> Result<(), Errno> { self.host.group_memory_write(resource, address, input) }
    fn group_memory_fill(&mut self, resource: u64, address: u32, length: u32, byte: u8) -> Result<(), Errno> { self.host.group_memory_fill(resource, address, length, byte) }
    fn group_memory_copy(&mut self, resource: u64, destination: u32, source: u32, length: u32) -> Result<(), Errno> { self.host.group_memory_copy(resource, destination, source, length) }
    fn group_memory_atomic_load(&self, resource: u64, address: u32) -> Result<u32, Errno> { self.host.group_memory_atomic_load(resource, address) }
    fn group_memory_next_nonzero(&self, resource: u64, address: u32, words: u32) -> Result<u64, Errno> { self.host.group_memory_next_nonzero(resource, address, words) }
    fn group_memory_atomic_store(&mut self, resource: u64, address: u32, value: u32) -> Result<(), Errno> { self.host.group_memory_atomic_store(resource, address, value) }
    fn group_memory_atomic_compare_exchange(&mut self, resource: u64, address: u32, expected: u32, value: u32) -> Result<u32, Errno> { self.host.group_memory_atomic_compare_exchange(resource, address, expected, value) }
    fn group_memory_atomic_notify(&mut self, resource: u64, address: u32, count: u32) -> Result<u32, Errno> { self.host.group_memory_atomic_notify(resource, address, count) }
    fn image_read(&mut self, buf: &mut [u8], offset: u64) -> Result<usize, Errno> { self.host.image_read(buf, offset) }
    fn host_pwrite(&mut self, handle: i64, buf: &[u8], offset: i64) -> Result<usize, Errno> { self.host.host_pwrite(handle, buf, offset) }
    fn host_seek(&mut self, handle: i64, offset: i64, whence: u32) -> Result<i64, Errno> { self.host.host_seek(handle, offset, whence) }
    fn host_fstat(&mut self, handle: i64) -> Result<WasmStat, Errno> { self.host.host_fstat(handle) }
    fn host_fstatat(&mut self, dir: i64, name: &[u8], flags: u32) -> Result<WasmStat, Errno> { self.host.host_fstatat(dir, name, flags) }
    fn host_fstatfs(&mut self, handle: i64) -> Result<WasmStatfs, Errno> { self.host.host_fstatfs(handle) }
    fn host_fpathconf(&mut self, handle: i64, name: i32) -> Result<Option<i64>, Errno> { self.host.host_fpathconf(handle, name) }
    fn host_mkdirat(&mut self, dir: i64, name: &[u8], mode: u32) -> Result<(), Errno> { self.host.host_mkdirat(dir, name, mode) }
    fn host_unlinkat(&mut self, dir: i64, name: &[u8], flags: u32) -> Result<(), Errno> { self.host.host_unlinkat(dir, name, flags) }
    fn host_renameat(&mut self, old_dir: i64, old_name: &[u8], new_dir: i64, new_name: &[u8]) -> Result<(), Errno> { self.host.host_renameat(old_dir, old_name, new_dir, new_name) }
    fn host_linkat(&mut self, old_dir: i64, old_name: &[u8], new_dir: i64, new_name: &[u8], flags: u32) -> Result<(), Errno> { self.host.host_linkat(old_dir, old_name, new_dir, new_name, flags) }
    fn host_symlinkat(&mut self, target: &[u8], dir: i64, name: &[u8]) -> Result<(), Errno> { self.host.host_symlinkat(target, dir, name) }
    fn host_readlinkat(&mut self, dir: i64, name: &[u8], buf: &mut [u8]) -> Result<usize, Errno> { self.host.host_readlinkat(dir, name, buf) }
    fn host_fchmodat(&mut self, dir: i64, name: &[u8], mode: u32) -> Result<(), Errno> { self.host.host_fchmodat(dir, name, mode) }
    fn host_fchownat(&mut self, dir: i64, name: &[u8], uid: u32, gid: u32, flags: u32) -> Result<(), Errno> { self.host.host_fchownat(dir, name, uid, gid, flags) }
    fn host_readdir(&mut self, handle: i64, name_buf: &mut [u8]) -> Result<Option<(u64, u32, usize)>, Errno> { self.host.host_readdir(handle, name_buf) }
    fn host_clock_gettime(&mut self, clock_id: u32) -> Result<(i64, i64), Errno> { self.host.host_clock_gettime(clock_id) }
    fn host_ftruncate(&mut self, handle: i64, length: i64) -> Result<(), Errno> { self.host.host_ftruncate(handle, length) }
    fn host_fsync(&mut self, handle: i64) -> Result<(), Errno> { self.host.host_fsync(handle) }
    fn host_fchmod(&mut self, handle: i64, mode: u32) -> Result<(), Errno> { self.host.host_fchmod(handle, mode) }
    fn host_fchown(&mut self, handle: i64, uid: u32, gid: u32) -> Result<(), Errno> { self.host.host_fchown(handle, uid, gid) }
    fn host_set_alarm(&mut self, seconds: u32) -> Result<(), Errno> { self.host.host_set_alarm(seconds) }
    fn host_set_posix_timer(&mut self, timer_id: i32, signo: i32, value_ms: i64, interval_ms: i64) -> Result<(), Errno> { self.host.host_set_posix_timer(timer_id, signo, value_ms, interval_ms) }
    fn host_getrandom(&mut self, buf: &mut [u8]) -> Result<usize, Errno> { self.host.host_getrandom(buf) }
    fn host_utimensat(&mut self, dir: i64, name: &[u8], atime_sec: i64, atime_nsec: i64, mtime_sec: i64, mtime_nsec: i64, flags: u32) -> Result<(), Errno> { self.host.host_utimensat(dir, name, atime_sec, atime_nsec, mtime_sec, mtime_nsec, flags) }
    fn host_net_connect(&mut self, handle: i32, addr: &[u8], port: u16, peer: crate::socket::PeerCred) -> Result<(), Errno> { self.host.host_net_connect(handle, addr, port, peer) }
    fn host_net_connect_from(&mut self, handle: i32, addr: &[u8], port: u16, source: [u8; 4], source_port: u16, peer: crate::socket::PeerCred) -> Result<(), Errno> { self.host.host_net_connect_from(handle, addr, port, source, source_port, peer) }
    fn host_net_connect_status(&mut self, handle: i32) -> Result<(), Errno> { self.host.host_net_connect_status(handle) }
    fn host_net_send(&mut self, handle: i32, data: &[u8], flags: u32) -> Result<usize, Errno> { self.host.host_net_send(handle, data, flags) }
    fn host_net_recv(&mut self, handle: i32, len: u32, flags: u32, buf: &mut [u8]) -> Result<usize, Errno> { self.host.host_net_recv(handle, len, flags, buf) }
    fn host_net_readiness(&mut self, handle: i32) -> Result<u32, Errno> { self.host.host_net_readiness(handle) }
    fn host_net_readiness_generation(&mut self, handle: i32, direction: u32) -> Option<u64> { self.host.host_net_readiness_generation(handle, direction) }
    fn host_net_local_endpoint(&mut self, handle: i32) -> Result<([u8; 4], u16), Errno> { self.host.host_net_local_endpoint(handle) }
    fn host_net_shutdown(&mut self, handle: i32, how: u32) -> Result<(), Errno> { self.host.host_net_shutdown(handle, how) }
    fn host_net_close(&mut self, handle: i32) -> Result<(), Errno> { self.host.host_net_close(handle) }
    fn host_net_listen(&mut self, fd: i32, port: u16, addr: &[u8; 4]) -> Result<(), Errno> { self.host.host_net_listen(fd, port, addr) }
    fn host_udp_source_address(&mut self, dst: &[u8; 4]) -> Result<[u8; 4], Errno> { self.host.host_udp_source_address(dst) }
    fn host_udp_bind(&mut self, handle: i32, addr: &[u8; 4], port: u16) -> Result<(), Errno> { self.host.host_udp_bind(handle, addr, port) }
    fn host_udp_unbind(&mut self, handle: i32) -> Result<(), Errno> { self.host.host_udp_unbind(handle) }
    fn host_udp_send(&mut self, src_addr: &[u8; 4], src_port: u16, dst_addr: &[u8; 4], dst_port: u16, data: &[u8]) -> Result<usize, Errno> { self.host.host_udp_send(src_addr, src_port, dst_addr, dst_port, data) }
    fn host_getaddrinfo(&mut self, name: &[u8], result: &mut [u8]) -> Result<usize, Errno> { self.host.host_getaddrinfo(name, result) }
    fn host_network_interface(&mut self) -> Option<crate::netif::InterfaceConfig> { self.host.host_network_interface() }
    fn bind_framebuffer(&mut self, pid: i32, addr: usize, len: usize, w: u32, h: u32, stride: u32, fmt: u32) { self.host.bind_framebuffer(pid, addr, len, w, h, stride, fmt) }
    fn unbind_framebuffer(&mut self, pid: i32) { self.host.unbind_framebuffer(pid) }
    fn fb_write(&mut self, pid: i32, offset: usize, bytes: &[u8]) { self.host.fb_write(pid, offset, bytes) }
    fn gbm_bo_create(&mut self, pid: i32, bo_id: u32, size: u64, width: u32, height: u32, stride: u32) -> i32 { self.host.gbm_bo_create(pid, bo_id, size, width, height, stride) }
    fn gbm_gpu_bo_create(&mut self, pid: i32, bo_id: u32, width: u32, height: u32, format: u32, usage: u32) -> i32 { self.host.gbm_gpu_bo_create(pid, bo_id, width, height, format, usage) }
    fn gbm_bo_destroy(&mut self, pid: i32, bo_id: u32) -> i32 { self.host.gbm_bo_destroy(pid, bo_id) }
    fn gbm_bo_bind(&mut self, pid: i32, bo_id: u32, addr: usize, len: usize, bo_offset: u64) -> i32 { self.host.gbm_bo_bind(pid, bo_id, addr, len, bo_offset) }
    fn gbm_bo_bind_group(&mut self, pid: i32, bo_id: u32, addr: usize, len: usize, bo_offset: u64, object: &crate::memory::GroupSharedMapping) -> i32 { self.host.gbm_bo_bind_group(pid, bo_id, addr, len, bo_offset, object) }
    fn gbm_bo_unbind(&mut self, pid: i32, bo_id: u32, addr: usize, len: usize) -> i32 { self.host.gbm_bo_unbind(pid, bo_id, addr, len) }
    fn gl_bind(&mut self, pid: i32, addr: usize, len: usize, session_id: u32, display_file_id: u64) { self.host.gl_bind(pid, addr, len, session_id, display_file_id) }
    fn gl_unbind(&mut self, pid: i32, session_id: u32) -> i32 { self.host.gl_unbind(pid, session_id) }
    fn gl_create_context(&mut self, pid: i32, ctx_id: u32, attrs: &[u8], session_id: u32) -> i32 { self.host.gl_create_context(pid, ctx_id, attrs, session_id) }
    fn gl_destroy_context(&mut self, pid: i32, ctx_id: u32) { self.host.gl_destroy_context(pid, ctx_id) }
    fn gl_create_surface(&mut self, pid: i32, surface_id: u32, attrs: &mut [u8], session_id: u32) -> i32 { self.host.gl_create_surface(pid, surface_id, attrs, session_id) }
    fn gl_update_surface(&mut self, pid: i32, surface_id: u32, attrs: &[u8], session_id: u32) -> i32 { self.host.gl_update_surface(pid, surface_id, attrs, session_id) }
    fn gl_destroy_surface(&mut self, pid: i32, surface_id: u32, session_id: u32) { self.host.gl_destroy_surface(pid, surface_id, session_id) }
    fn gl_make_current(&mut self, pid: i32, ctx_id: u32, draw_surface_id: u32, read_surface_id: u32, session_id: u32) -> i32 { self.host.gl_make_current(pid, ctx_id, draw_surface_id, read_surface_id, session_id) }
    fn gl_submit(&mut self, pid: i32, offset: usize, length: usize, session_id: u32) -> i32 { self.host.gl_submit(pid, offset, length, session_id) }
    fn gl_present(&mut self, pid: i32, session_id: u32) -> i32 { self.host.gl_present(pid, session_id) }
    fn gl_query(&mut self, pid: i32, op: u32, input: &[u8], out: &mut [u8], session_id: u32) -> i32 { self.host.gl_query(pid, op, input, out, session_id) }
    fn gl_bind_foreign_texture(&mut self, pid: i32, ctx_id: u32, bo_id: u32, gl_target: u32) -> i32 { self.host.gl_bind_foreign_texture(pid, ctx_id, bo_id, gl_target) }
    fn gl_import_image(&mut self, pid: i32, ctx_id: u32, bo_id: u32, width: u32, height: u32, format: u32, pitch: u32, offset: u32) -> i32 { self.host.gl_import_image(pid, ctx_id, bo_id, width, height, format, pitch, offset) }
    fn gl_import_planar_image(&mut self, pid: i32, ctx_id: u32, record: &[u8]) -> i32 { self.host.gl_import_planar_image(pid, ctx_id, record) }
    fn gl_export_image(&mut self, pid: i32, ctx_id: u32, bo_id: u32, attrs: &mut [u8]) -> i32 { self.host.gl_export_image(pid, ctx_id, bo_id, attrs) }
    fn kms_set_master(&mut self, pid: i32, file_id: u64, lease_id: u64) { self.host.kms_set_master(pid, file_id, lease_id) }
    fn kms_drop_master(&mut self, pid: i32, file_id: u64, lease_id: u64) -> i32 { self.host.kms_drop_master(pid, file_id, lease_id) }
    fn proc_read_bytes(&mut self, pid: i32, addr: u64, dst: &mut [u8]) -> i32 { self.host.proc_read_bytes(pid, addr, dst) }
    fn proc_read_bytes_owned(&mut self, pid: u32, addr: u64, len: usize) -> Result<crate::IoBuffer<u8>, Errno> { self.host.proc_read_bytes_owned(pid, addr, len) }
    fn proc_validate_range(&mut self, pid: i32, addr: u64, len: usize, access: wasm_posix_shared::ProcessMemoryAccess) -> i32 { self.host.proc_validate_range(pid, addr, len, access) }
    fn kms_mode_info(&mut self, connector_id: u32) -> wasm_posix_shared::dri::WpkDrmModeModeinfo { self.host.kms_mode_info(connector_id) }
    fn kms_connector_mm(&mut self, connector_id: u32) -> (u32, u32) { self.host.kms_connector_mm(connector_id) }
    fn kms_addfb(&mut self, pid: i32, fb_id: u32, bo_id: u32, width: u32, height: u32, pixel_format: u32, pitch: u32, offset: u32) -> i32 { self.host.kms_addfb(pid, fb_id, bo_id, width, height, pixel_format, pitch, offset) }
    fn kms_rmfb(&mut self, pid: i32, fb_id: u32) -> i32 { self.host.kms_rmfb(pid, fb_id) }
    fn kms_set_fb(&mut self, pid: i32, crtc_id: u32, fb_id: u32, viewport: [u32; 4]) { self.host.kms_set_fb(pid, crtc_id, fb_id, viewport) }
    fn kms_set_gamma(&mut self, crtc_id: u32, lut: Option<&[u16]>) { self.host.kms_set_gamma(crtc_id, lut) }
    fn kms_cursor_supported(&mut self) -> bool { self.host.kms_cursor_supported() }
    fn kms_cursor(&mut self, pid: i32, crtc_id: u32, flags: u32, bo_id: u32, width: u32, height: u32, x: i32, y: i32, hot_x: i32, hot_y: i32, fb_id: u32) { self.host.kms_cursor(pid, crtc_id, flags, bo_id, width, height, x, y, hot_x, hot_y, fb_id) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn copy_out_errors_name_no_memory_and_corruption_and_otherwise_a_fault() {
        use super::copy_out_error;
        use wasm_posix_shared::Errno;
        assert_eq!(copy_out_error(-(Errno::ENOMEM as i32)), Errno::ENOMEM);
        assert_eq!(copy_out_error(-(Errno::EIO as i32)), Errno::EIO);
        assert_eq!(copy_out_error(-(Errno::EFAULT as i32)), Errno::EFAULT);
        assert_eq!(copy_out_error(-1), Errno::EFAULT);
    }

    /// The names of the methods a trait or impl block declares, from the
    /// block that starts with `header` in `source`.
    fn methods(source: &str, header: &str) -> alloc::vec::Vec<alloc::string::String> {
        let start = source.find(header).expect("block header") + header.len();
        let end = start + source[start..].find("\n}\n").expect("block end");
        let mut names: alloc::vec::Vec<alloc::string::String> = source[start..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split("fn ").skip(1))
            .filter_map(|rest| rest.split(['(', '<']).next())
            .map(alloc::string::String::from)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn forwards_every_host_method() {
        let trait_methods = methods(include_str!("process.rs"), "pub trait HostIO {");
        let forwarded = methods(include_str!("copy_out.rs"), "impl HostIO for CopyOutHost<'_> {");
        assert!(trait_methods.iter().any(|name| name == "proc_write_bytes") && trait_methods.len() > 90);
        assert_eq!(forwarded, trait_methods);
    }
}
