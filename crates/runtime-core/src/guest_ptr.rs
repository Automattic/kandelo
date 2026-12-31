//! Reading and writing a caller's memory for kernel-dereferenced arguments.
//!
//! Most syscall pointer arguments are described well enough by
//! `wasm_posix_shared::host_abi::SyscallArgDesc` for the host to copy them into
//! the kernel's scratch channel before dispatch. Some are not: `msgctl`'s
//! buffer changes direction with `cmd`, `semctl`'s fourth argument is a
//! `union semun`, a `struct msghdr` points at three more caller buffers, and a
//! SysV `struct msgbuf` opens with a caller-width `long`. Those arguments are
//! declared `SyscallArgSize::KernelDereferenced`, and the host hands the kernel
//! the raw guest address instead of any bytes.
//!
//! # Why this is a module and not four open-coded call pairs
//!
//! Three rules bind every use of the cross-memory primitives, and each has a
//! way of being quietly dropped at an individual call site:
//!
//! 1. **Copy once, then parse.** The caller's memory is shared and another
//!    thread may write it at any moment. A field read twice can hold two
//!    different values, which is how a checked length becomes a stale one — the
//!    classic time-of-check/time-of-use hazard. Every read here returns an
//!    owned buffer so the parse cannot reach back into guest memory.
//! 2. **The guest never sizes a kernel allocation on its own.** Reaching the
//!    caller's memory directly removes the channel's fixed data capacity, and
//!    with it the incidental ceiling that used to bound these transfers. Every
//!    read therefore takes an explicit `limit` that its caller must justify
//!    from a kernel-held fact — a queue's `mq_msgsize`, a semaphore set's
//!    `nsems`, `MSGMAX`, `IOV_MAX`.
//! 3. **A failed cross-memory access is `EFAULT`, not a kernel fault.** An
//!    out-of-range guest address is an ordinary POSIX error the caller must
//!    observe as one.
//! 4. **Guest address zero is a policy, not a fact, and the syscall owns it.**
//!    Byte 0 of a guest's linear memory is an ordinary addressable byte:
//!    WebAssembly reserves nothing there, and `host/test/fixtures/
//!    wasi-hello.wat` places its `ciovec` at offset 0 on purpose. What makes
//!    zero special for a C caller is Kandelo's own SDK layout, which never
//!    puts an object there -- so for a musl-linked guest a null structure
//!    pointer really is a bug and `EFAULT` is right. Both are true at once, so
//!    the default [`read_guest_bytes`]/[`write_guest_bytes`] keep the C
//!    convention, and a syscall whose argument is a raw memory OFFSET rather
//!    than a C pointer -- `writev`'s iovec table and the buffers it names --
//!    uses the `_at_any_address` pair instead. This is what the
//!    `SyscallArgSize::KernelDereferenced` contract means by "null-pointer
//!    handling belongs to the kernel": the byte mover must not decide it.
//!
//! # Target liveness
//!
//! `HostIO::proc_read_bytes` and `HostIO::proc_write_bytes` are sound only for
//! the process the kernel is currently dispatching for, which is live by
//! construction: host dispatch is synchronous and the import must not re-enter
//! the kernel, so no `exec` or `exit` can interleave and rebind the pid's
//! memory. Every caller in this module passes the dispatching pid.

extern crate alloc;

use alloc::vec::Vec;

use wasm_posix_shared::Errno;

use crate::process::HostIO;

pub fn read_guest_buffer(
    host: &mut dyn HostIO, pid: i32, addr: u64, len: usize, limit: usize,
) -> Result<crate::IoBuffer<u8>, Errno> {
    if len > limit { return Err(Errno::EINVAL); }
    if len != 0 && addr == 0 { return Err(Errno::EFAULT); }
    read_guest_buffer_at_any_address(host, pid, addr, len, limit)
}

pub fn read_guest_buffer_at_any_address(
    host: &mut dyn HostIO, pid: i32, addr: u64, len: usize, limit: usize,
) -> Result<crate::IoBuffer<u8>, Errno> {
    let mut buffer = zeroed_io_staging(len, limit)?;
    read_guest_bytes_into_at_any_address(host, pid, addr, &mut buffer)?;
    Ok(buffer)
}

pub fn read_guest_bytes_into_at_any_address(
    host: &mut dyn HostIO, pid: i32, addr: u64, buffer: &mut [u8],
) -> Result<(), Errno> {
    if !buffer.is_empty() && host.proc_read_bytes(pid, addr, buffer) < 0 { return Err(Errno::EFAULT); }
    Ok(())
}

/// Reads a caller's memory a page at a time, for arguments whose length is
/// not known before they are read.
///
/// WHY whole pages: a string may end just before memory the caller does not
/// have, so nothing past the page that holds its end may be read. Each byte
/// used comes from one read of its page unless the reader goes back to it.
pub struct GuestWindow {
    page: crate::IoBuffer<u8>,
    start: Option<u64>,
}

impl GuestWindow {
    /// Divides every page size a guest address space can have.
    const PAGE: usize = 4096;

    pub fn new() -> Result<Self, Errno> {
        Ok(Self { page: crate::IoBuffer::try_filled(Self::PAGE, 0)?, start: None })
    }

    /// The bytes from `addr` to the end of its page.
    fn rest_of_page(&mut self, host: &mut dyn HostIO, pid: i32, addr: u64) -> Result<&[u8], Errno> {
        let offset = (addr % Self::PAGE as u64) as usize;
        let start = addr - offset as u64;
        if self.start != Some(start) {
            self.start = None;
            read_guest_bytes_into_at_any_address(host, pid, start, &mut self.page)?;
            self.start = Some(start);
        }
        Ok(&self.page[offset..])
    }

    pub fn read(
        &mut self, host: &mut dyn HostIO, pid: i32, mut addr: u64, mut out: &mut [u8],
    ) -> Result<(), Errno> {
        while !out.is_empty() {
            let bytes = self.rest_of_page(host, pid, addr)?;
            let count = bytes.len().min(out.len());
            let (now, later) = out.split_at_mut(count);
            now.copy_from_slice(&bytes[..count]);
            out = later;
            addr = addr.checked_add(count as u64).ok_or(Errno::EFAULT)?;
        }
        Ok(())
    }

    /// The string at `addr` without its NUL, or `None` if the first `limit`
    /// bytes hold no NUL.
    pub fn c_string(
        &mut self, host: &mut dyn HostIO, pid: i32, mut addr: u64, limit: usize,
    ) -> Result<Option<Vec<u8>>, Errno> {
        let mut string = Vec::new();
        while string.len() < limit {
            let bytes = self.rest_of_page(host, pid, addr)?;
            let bytes = &bytes[..bytes.len().min(limit - string.len())];
            let end = bytes.iter().position(|&byte| byte == 0);
            let bytes = &bytes[..end.unwrap_or(bytes.len())];
            string.try_reserve(bytes.len()).map_err(|_| Errno::ENOMEM)?;
            string.extend_from_slice(bytes);
            if end.is_some() {
                return Ok(Some(string));
            }
            addr = addr.checked_add(bytes.len() as u64).ok_or(Errno::EFAULT)?;
        }
        Ok(None)
    }
}

pub fn zeroed_io_staging(len: usize, limit: usize) -> Result<crate::IoBuffer<u8>, Errno> {
    if len > limit { return Err(Errno::EINVAL); }
    let mut buffer = crate::IoBuffer::try_with_capacity(len)?;
    buffer.resize(len, 0);
    Ok(buffer)
}

/// Copy `len` bytes out of the process at `pid`, starting at guest address
/// `addr`.
///
/// `limit` is the largest transfer the caller has proven from kernel-held
/// state. A `len` above it is `EINVAL`: the request is not merely too big for
/// this call, it exceeds what the operation can ever mean.
pub fn read_guest_bytes(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    len: usize,
    limit: usize,
) -> Result<crate::IoBuffer<u8>, Errno> {
    read_guest_buffer(host, pid, addr, len, limit)
}

/// [`read_guest_bytes`] without the null-pointer convention, for an argument
/// that is a raw memory offset rather than a C pointer. See rule 4 above.
pub fn read_guest_bytes_at_any_address(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    len: usize,
    limit: usize,
) -> Result<crate::IoBuffer<u8>, Errno> {
    read_guest_buffer_at_any_address(host, pid, addr, len, limit)
}

/// Allocate a zeroed staging buffer of `len` bytes for a copy-back.
pub fn zeroed_staging(len: usize, limit: usize) -> Result<crate::IoBuffer<u8>, Errno> {
    zeroed_io_staging(len, limit)
}

/// Copy `bytes` into the process at `pid`, starting at guest address `addr`.
pub fn write_guest_bytes(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    bytes: &[u8],
) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Ok(());
    }
    if addr == 0 {
        return Err(Errno::EFAULT);
    }
    write_guest_bytes_at_any_address(host, pid, addr, bytes)
}

/// [`write_guest_bytes`] without the null-pointer convention, for an argument
/// that is a raw memory offset rather than a C pointer. See rule 4 above.
pub fn write_guest_bytes_at_any_address(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    bytes: &[u8],
) -> Result<(), Errno> {
    if bytes.is_empty() {
        return Ok(());
    }
    access(host.proc_write_bytes(pid, addr, bytes))
}

/// What the program hears when `code`, the answer of a [`HostIO`] call that
/// checks or writes its memory, is an error. `ENOMEM`: the program may write
/// there, but its page is shared until written (`memory_group`), and there is
/// no memory for its own copy.
pub fn access(code: i32) -> Result<(), Errno> {
    const NO_MEMORY: i32 = -(Errno::ENOMEM as i32);
    match code {
        0.. => Ok(()),
        NO_MEMORY => Err(Errno::ENOMEM),
        _ => Err(Errno::EFAULT),
    }
}

/// Fail as a write of `len` bytes to `addr` would.
///
/// WHY before the call does anything: what it takes from a pipe, a queue or a
/// child cannot be put back once the write fails.
pub fn check_writable(host: &mut dyn HostIO, pid: i32, addr: u64, len: usize) -> Result<(), Errno> {
    if len == 0 {
        return Ok(());
    }
    access(host.proc_validate_range(pid, addr, len, wasm_posix_shared::ProcessMemoryAccess::Write))
}

/// Read a caller-native pointer — four bytes on wasm32, eight on wasm64 — out
/// of an already-copied structure at `offset`.
///
/// Returning `EFAULT` for a short buffer keeps a truncated caller structure
/// indistinguishable from an unreadable one, which is what the caller sees
/// either way.
pub fn native_pointer(bytes: &[u8], offset: usize, pointer_width: u8) -> Result<u64, Errno> {
    match pointer_width {
        4 => {
            let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
            let field = bytes.get(offset..end).ok_or(Errno::EFAULT)?;
            Ok(u64::from(u32::from_le_bytes([
                field[0], field[1], field[2], field[3],
            ])))
        }
        8 => {
            let end = offset.checked_add(8).ok_or(Errno::EFAULT)?;
            let field = bytes.get(offset..end).ok_or(Errno::EFAULT)?;
            Ok(u64::from_le_bytes([
                field[0], field[1], field[2], field[3], field[4], field[5], field[6], field[7],
            ]))
        }
        _ => Err(Errno::EINVAL),
    }
}

/// Write a caller-native pointer at `offset`.
pub fn write_native_pointer(
    bytes: &mut [u8],
    offset: usize,
    pointer_width: u8,
    value: u64,
) -> Result<(), Errno> {
    match pointer_width {
        4 => {
            let narrowed = u32::try_from(value).map_err(|_| Errno::EOVERFLOW)?;
            let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
            let field = bytes.get_mut(offset..end).ok_or(Errno::EFAULT)?;
            field.copy_from_slice(&narrowed.to_le_bytes());
            Ok(())
        }
        8 => {
            let end = offset.checked_add(8).ok_or(Errno::EFAULT)?;
            let field = bytes.get_mut(offset..end).ok_or(Errno::EFAULT)?;
            field.copy_from_slice(&value.to_le_bytes());
            Ok(())
        }
        _ => Err(Errno::EINVAL),
    }
}

/// Read a caller-native `long`/`ssize_t`-width signed integer at `offset`.
pub fn native_long(bytes: &[u8], offset: usize, pointer_width: u8) -> Result<i64, Errno> {
    match pointer_width {
        4 => {
            let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
            let field = bytes.get(offset..end).ok_or(Errno::EFAULT)?;
            Ok(i64::from(i32::from_le_bytes([
                field[0], field[1], field[2], field[3],
            ])))
        }
        8 => {
            let end = offset.checked_add(8).ok_or(Errno::EFAULT)?;
            let field = bytes.get(offset..end).ok_or(Errno::EFAULT)?;
            Ok(i64::from_le_bytes([
                field[0], field[1], field[2], field[3], field[4], field[5], field[6], field[7],
            ]))
        }
        _ => Err(Errno::EINVAL),
    }
}

/// Write a caller-native `long` at `offset`.
///
/// A value that does not fit a wasm32 `long` is `EOVERFLOW` rather than a
/// silent truncation: the caller would otherwise read a different number from
/// the one the kernel holds.
pub fn write_native_long(
    bytes: &mut [u8],
    offset: usize,
    pointer_width: u8,
    value: i64,
) -> Result<(), Errno> {
    match pointer_width {
        4 => {
            let narrowed = i32::try_from(value).map_err(|_| Errno::EOVERFLOW)?;
            let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
            let field = bytes.get_mut(offset..end).ok_or(Errno::EFAULT)?;
            field.copy_from_slice(&narrowed.to_le_bytes());
            Ok(())
        }
        8 => {
            let end = offset.checked_add(8).ok_or(Errno::EFAULT)?;
            let field = bytes.get_mut(offset..end).ok_or(Errno::EFAULT)?;
            field.copy_from_slice(&value.to_le_bytes());
            Ok(())
        }
        _ => Err(Errno::EINVAL),
    }
}

/// Read a 32-bit field at `offset` from an already-copied structure.
pub fn u32_field(bytes: &[u8], offset: usize) -> Result<u32, Errno> {
    let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
    let field = bytes.get(offset..end).ok_or(Errno::EFAULT)?;
    Ok(u32::from_le_bytes([field[0], field[1], field[2], field[3]]))
}

/// Write a 32-bit field at `offset` of a structure staged for copy-back.
pub fn write_u32_field(bytes: &mut [u8], offset: usize, value: u32) -> Result<(), Errno> {
    let end = offset.checked_add(4).ok_or(Errno::EFAULT)?;
    let field = bytes.get_mut(offset..end).ok_or(Errno::EFAULT)?;
    field.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::GuestMemoryHost;
    use alloc::vec;

    #[test]
    fn legacy_guest_staging_retains_credit_and_refuses_before_copy() {
        let mut guest = GuestMemoryHost::new(0x1000, 16);
        guest.poke(0x1000, b"bytes");
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert_eq!(read_guest_bytes(&mut guest, 1, 0x1000, 5, 16), Err(Errno::ENOMEM));
            assert_eq!(zeroed_staging(5, 16), Err(Errno::ENOMEM));
            assert!(read_guest_bytes(&mut guest, 1, 0, 0, 16).unwrap().is_empty());
        }
        let bytes = read_guest_bytes(&mut guest, 1, 0x1000, 5, 16).unwrap();
        assert_eq!(bytes, b"bytes");
        assert!(crate::io_buffer::IO_MEMORY.usage().0 > baseline);
        drop(bytes);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn a_length_above_the_proven_limit_is_rejected_before_any_allocation() {
        let mut guest = GuestMemoryHost::new(0x1000, 64);
        assert_eq!(
            read_guest_bytes(&mut guest, 1, 0x1000, 65, 64).unwrap_err(),
            Errno::EINVAL
        );
        assert_eq!(zeroed_staging(65, 64).unwrap_err(), Errno::EINVAL);
    }

    #[test]
    fn a_zero_length_read_never_touches_the_pointer() {
        let mut guest = GuestMemoryHost::new(0x1000, 64);
        // POSIX has zero-length transfers whose pointer is never dereferenced;
        // a null one must not become EFAULT.
        assert!(read_guest_bytes(&mut guest, 1, 0, 0, 64).unwrap().is_empty());
        assert!(write_guest_bytes(&mut guest, 1, 0, &[]).is_ok());
    }

    #[test]
    fn an_out_of_range_guest_address_is_efault_not_a_kernel_fault() {
        let mut guest = GuestMemoryHost::new(0x1000, 64);
        assert_eq!(
            read_guest_bytes(&mut guest, 1, 0x2000, 8, 64).unwrap_err(),
            Errno::EFAULT
        );
        assert_eq!(
            write_guest_bytes(&mut guest, 1, 0x2000, &[1, 2, 3]).unwrap_err(),
            Errno::EFAULT
        );
    }

    #[test]
    fn a_null_pointer_with_a_positive_length_is_efault() {
        let mut guest = GuestMemoryHost::new(0x1000, 64);
        assert_eq!(
            read_guest_bytes(&mut guest, 1, 0, 4, 64).unwrap_err(),
            Errno::EFAULT
        );
    }

    #[test]
    fn a_round_trip_returns_the_bytes_that_were_written() {
        let mut guest = GuestMemoryHost::new(0x1000, 64);
        write_guest_bytes(&mut guest, 1, 0x1004, &[9, 8, 7, 6]).unwrap();
        assert_eq!(
            read_guest_bytes(&mut guest, 1, 0x1004, 4, 64).unwrap(),
            vec![9, 8, 7, 6]
        );
    }

    #[test]
    fn native_fields_follow_the_callers_width_not_the_kernels() {
        let bytes = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        assert_eq!(native_pointer(&bytes, 0, 4).unwrap(), 0x0403_0201);
        assert_eq!(native_pointer(&bytes, 0, 8).unwrap(), 0x0807_0605_0403_0201);
        assert_eq!(native_long(&(-2i64).to_le_bytes(), 0, 8).unwrap(), -2);
        assert_eq!(native_long(&(-2i32).to_le_bytes(), 0, 4).unwrap(), -2);
    }

    #[test]
    fn a_short_structure_reads_as_efault_rather_than_a_panic() {
        let bytes = [0u8; 3];
        assert_eq!(native_pointer(&bytes, 0, 4).unwrap_err(), Errno::EFAULT);
        assert_eq!(native_long(&bytes, 0, 4).unwrap_err(), Errno::EFAULT);
        assert_eq!(u32_field(&bytes, 0).unwrap_err(), Errno::EFAULT);
    }

    #[test]
    fn a_long_that_does_not_fit_the_callers_width_is_eoverflow() {
        let mut out = [0u8; 8];
        assert_eq!(
            write_native_long(&mut out, 0, 4, i64::from(i32::MAX) + 1).unwrap_err(),
            Errno::EOVERFLOW
        );
        write_native_long(&mut out, 0, 8, i64::from(i32::MAX) + 1).unwrap();
        assert_eq!(native_long(&out, 0, 8).unwrap(), i64::from(i32::MAX) + 1);
    }

    #[test]
    fn an_unsupported_pointer_width_is_einval_everywhere() {
        let bytes = [0u8; 8];
        let mut out = [0u8; 8];
        assert_eq!(native_pointer(&bytes, 0, 2).unwrap_err(), Errno::EINVAL);
        assert_eq!(native_long(&bytes, 0, 2).unwrap_err(), Errno::EINVAL);
        assert_eq!(
            write_native_long(&mut out, 0, 2, 0).unwrap_err(),
            Errno::EINVAL
        );
        assert_eq!(
            write_native_pointer(&mut out, 0, 2, 0).unwrap_err(),
            Errno::EINVAL
        );
    }
}
