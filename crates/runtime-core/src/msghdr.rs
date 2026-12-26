//! Caller-native `struct msghdr`, `struct iovec` and `struct cmsghdr` access.
//!
//! `sendmsg`/`recvmsg` take one pointer that leads to three more. A
//! `struct msghdr` holds `msg_name`, an `msg_iov` array, and `msg_control`,
//! and it carries each of their sizes in its own fields — so no static syscall
//! argument descriptor can describe it. The argument is declared
//! `SyscallArgSize::KernelDereferenced` and the kernel walks the whole
//! structure itself, through [`crate::guest_ptr`].
//!
//! # Why the caller's width, never the kernel's
//!
//! One wasm32 kernel instance serves both wasm32 and wasm64 processes, so its
//! own compilation target is never authoritative for a caller structure. Two
//! places make that especially easy to get wrong, and both are why these
//! offsets are generated data rather than arithmetic on a pointer width:
//!
//! * musl keeps `msg_iovlen` (`int`) and `msg_controllen` (`socklen_t`)
//!   **32-bit on wasm64**, then adds four bytes of ABI padding after each.
//!   Reading either as a `size_t` would treat unrelated padding as the high
//!   half of a count and reject, or mis-size, a valid message.
//! * CMSG records align to four bytes on wasm32 and eight on wasm64, and the
//!   wasm64 `cmsghdr` has a four-byte pad after `cmsg_len`.
//!
//! # Copy once, then parse
//!
//! Every read below copies a bounded range out of the caller and parses the
//! copy. Caller memory is shared: re-reading a length after checking it is the
//! time-of-check/time-of-use hazard that lets a peer thread widen a buffer the
//! kernel already sized.

#[cfg(test)]
use alloc::vec::Vec;

use wasm_posix_shared::process_layout;
use wasm_posix_shared::socket::{SCM_RIGHTS, SCM_RIGHTS_FD_BYTES, SOL_SOCKET};
use wasm_posix_shared::{platform_limits, Errno};

use crate::guest_ptr;
use crate::process::HostIO;

/// The caller's `struct msghdr`, decoded from one copied snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeMsghdr {
    /// `msg_name`, the optional source/destination address.
    pub name_addr: u64,
    /// `msg_namelen`. Value-result for `recvmsg`.
    pub name_len: u32,
    /// `msg_iov`, the caller's scatter/gather table.
    pub iov_addr: u64,
    /// `msg_iovlen`.
    pub iov_count: u32,
    /// `msg_control`, the optional ancillary-data buffer.
    pub control_addr: u64,
    /// `msg_controllen`. Value-result for `recvmsg`.
    pub control_len: u32,
    /// `msg_flags`. Output-only; POSIX ignores whatever the caller left here.
    pub flags: u32,
}

/// One entry of the caller's `struct iovec` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeIovec {
    pub base: u64,
    pub len: usize,
}

/// One decoded ancillary-data record.
#[derive(Debug, PartialEq, Eq)]
pub struct NativeCmsg {
    pub level: u32,
    pub cmsg_type: u32,
    pub data: crate::IoBuffer<u8>,
}

pub struct ScmRightsOutput {
    pub addr: u64,
    pub capacity: u32,
    pub pointer_width: u8,
    pub fd_flags: u32,
}

pub struct PublishedScmRights {
    pub control_len: u32,
    pub truncated: bool,
    pub descriptors: crate::IoBuffer<i32>,
}

struct MsghdrLayout {
    size: usize,
    name: usize,
    name_len: usize,
    iov: usize,
    iov_len: usize,
    control: usize,
    control_len: usize,
    flags: usize,
}

fn msghdr_layout(pointer_width: u8) -> Result<MsghdrLayout, Errno> {
    use process_layout::msghdr as m;
    match pointer_width {
        4 => Ok(MsghdrLayout {
            size: m::WASM32_SIZE as usize,
            name: m::WASM32_NAME_OFFSET as usize,
            name_len: m::WASM32_NAMELEN_OFFSET as usize,
            iov: m::WASM32_IOV_OFFSET as usize,
            iov_len: m::WASM32_IOVLEN_OFFSET as usize,
            control: m::WASM32_CONTROL_OFFSET as usize,
            control_len: m::WASM32_CONTROLLEN_OFFSET as usize,
            flags: m::WASM32_FLAGS_OFFSET as usize,
        }),
        8 => Ok(MsghdrLayout {
            size: m::WASM64_SIZE as usize,
            name: m::WASM64_NAME_OFFSET as usize,
            name_len: m::WASM64_NAMELEN_OFFSET as usize,
            iov: m::WASM64_IOV_OFFSET as usize,
            iov_len: m::WASM64_IOVLEN_OFFSET as usize,
            control: m::WASM64_CONTROL_OFFSET as usize,
            control_len: m::WASM64_CONTROLLEN_OFFSET as usize,
            flags: m::WASM64_FLAGS_OFFSET as usize,
        }),
        _ => Err(Errno::EINVAL),
    }
}

struct CmsgLayout {
    header: usize,
    align: usize,
    len: usize,
    level: usize,
    cmsg_type: usize,
    data: usize,
}

fn cmsg_layout(pointer_width: u8) -> Result<CmsgLayout, Errno> {
    use process_layout::cmsghdr as c;
    match pointer_width {
        4 => Ok(CmsgLayout {
            header: c::WASM32_SIZE as usize,
            align: c::WASM32_ALIGN as usize,
            len: c::WASM32_LEN_OFFSET as usize,
            level: c::WASM32_LEVEL_OFFSET as usize,
            cmsg_type: c::WASM32_TYPE_OFFSET as usize,
            data: c::WASM32_DATA_OFFSET as usize,
        }),
        8 => Ok(CmsgLayout {
            header: c::WASM64_SIZE as usize,
            align: c::WASM64_ALIGN as usize,
            len: c::WASM64_LEN_OFFSET as usize,
            level: c::WASM64_LEVEL_OFFSET as usize,
            cmsg_type: c::WASM64_TYPE_OFFSET as usize,
            data: c::WASM64_DATA_OFFSET as usize,
        }),
        _ => Err(Errno::EINVAL),
    }
}

fn iovec_layout(pointer_width: u8) -> Result<(usize, usize, usize), Errno> {
    use process_layout::iovec as v;
    match pointer_width {
        4 => Ok((
            v::WASM32_SIZE as usize,
            v::WASM32_BASE_OFFSET as usize,
            v::WASM32_LEN_OFFSET as usize,
        )),
        8 => Ok((
            v::WASM64_SIZE as usize,
            v::WASM64_BASE_OFFSET as usize,
            v::WASM64_LEN_OFFSET as usize,
        )),
        _ => Err(Errno::EINVAL),
    }
}

fn align_up(value: usize, align: usize) -> Result<usize, Errno> {
    if align == 0 || !align.is_power_of_two() {
        return Err(Errno::EINVAL);
    }
    value
        .checked_add(align - 1)
        .map(|value| value & !(align - 1))
        .ok_or(Errno::EINVAL)
}

/// Byte size of the caller's `struct msghdr`.
pub fn msghdr_size(pointer_width: u8) -> Result<usize, Errno> {
    Ok(msghdr_layout(pointer_width)?.size)
}

/// Copy and decode the caller's `struct msghdr`.
pub fn read_msghdr(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    pointer_width: u8,
) -> Result<NativeMsghdr, Errno> {
    let layout = msghdr_layout(pointer_width)?;
    if addr == 0 {
        return Err(Errno::EFAULT);
    }
    let bytes = guest_ptr::read_guest_buffer(host, pid, addr, layout.size, layout.size)?;
    let iov_count = guest_ptr::u32_field(&bytes, layout.iov_len)?;
    // Linux rejects msg_iovlen above IOV_MAX with EMSGSIZE -- net/socket.c's
    // __copy_msghdr serves both sendmsg and recvmsg -- while readv/writev keep
    // POSIX's EINVAL for the same overflow (see `read_iovecs`).
    if iov_count as usize > platform_limits::IOV_MAX {
        return Err(Errno::EMSGSIZE);
    }
    Ok(NativeMsghdr {
        name_addr: guest_ptr::native_pointer(&bytes, layout.name, pointer_width)?,
        name_len: guest_ptr::u32_field(&bytes, layout.name_len)?,
        iov_addr: guest_ptr::native_pointer(&bytes, layout.iov, pointer_width)?,
        iov_count,
        control_addr: guest_ptr::native_pointer(&bytes, layout.control, pointer_width)?,
        control_len: guest_ptr::u32_field(&bytes, layout.control_len)?,
        flags: guest_ptr::u32_field(&bytes, layout.flags)?,
    })
}

/// Validate writable destinations before the queued carrier is consumed.
/// Header inputs/padding and unused name/control capacity are not outputs.
/// Counts come from the exact kernel queue, not caller-chosen physical bounds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_receive_outputs(host: &mut dyn HostIO, pid: i32, addr: u64,
    width: u8, header: &NativeMsghdr, entries: &[NativeIovec],
    shape: &crate::syscalls::RecvmsgOutputShape) -> Result<(), Errno> {
    let layout = msghdr_layout(width)?;
    let mut check = |address: u64, len: usize| {
        if len != 0 && host.proc_validate_range(pid, address, len, wasm_posix_shared::ProcessMemoryAccess::Write) < 0 {
            Err(Errno::EFAULT)
        } else { Ok(()) }
    };
    for entry in entries { check(entry.base, entry.len)?; }
    for offset in [layout.control_len, layout.flags] {
        check(addr.checked_add(offset as u64).ok_or(Errno::EFAULT)?, 4)?;
    }
    if header.name_addr != 0 {
        check(addr.checked_add(layout.name_len as u64).ok_or(Errno::EFAULT)?, 4)?;
        check(header.name_addr, shape.name_len.min(header.name_len as usize))?;
    }
    if header.control_addr != 0 {
        let credential_len = if shape.credentials {
            credential_control_span(width, header.control_len)?
        } else {
            0
        };
        let ipv6_len = ip_control_span(width, header.control_len - credential_len, &shape.ip)?;
        let remaining = header.control_len - credential_len - ipv6_len;
        let count = shape.rights.min(control_fd_capacity(width, remaining)?);
        let rights_len = if count != 0 {
            let bytes = count.checked_mul(SCM_RIGHTS_FD_BYTES).ok_or(Errno::EOVERFLOW)?;
            control_space(width, bytes)?.min(remaining as usize)
        } else {
            0
        };
        check(header.control_addr, (credential_len + ipv6_len) as usize + rights_len)?;
    }
    Ok(())
}

/// Publish `recvmsg`'s value-result fields back into the caller's `msghdr`.
///
/// Only the three fields the kernel owns are written, each on its own, rather
/// than the whole structure: re-publishing `msg_iov`, `msg_iovlen` or the two
/// buffer pointers would overwrite caller-owned bytes with a snapshot taken
/// before the call.
///
/// `name_len` is written only when the caller supplied a non-null `msg_name`.
/// POSIX makes `msg_namelen` value-result on presence, not capacity, so a
/// non-null zero-capacity pointer still receives the complete length — that is
/// how a caller learns its address buffer was too small.
pub fn write_msghdr_results(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    pointer_width: u8,
    name_len: Option<u32>,
    control_len: u32,
    flags: u32,
) -> Result<(), Errno> {
    let layout = msghdr_layout(pointer_width)?;
    let mut field = [0u8; 4];
    if let Some(name_len) = name_len {
        field.copy_from_slice(&name_len.to_le_bytes());
        guest_ptr::write_guest_bytes(host, pid, addr + layout.name_len as u64, &field)?;
    }
    field.copy_from_slice(&control_len.to_le_bytes());
    guest_ptr::write_guest_bytes(host, pid, addr + layout.control_len as u64, &field)?;
    field.copy_from_slice(&flags.to_le_bytes());
    guest_ptr::write_guest_bytes(host, pid, addr + layout.flags as u64, &field)
}

/// Copy and decode the caller's `struct iovec` table.
///
/// A count above `IOV_MAX` is EINVAL, as POSIX requires, and it is checked
/// before the table is read so an absurd count cannot size a kernel
/// allocation.
/// Widen a caller's `int iovcnt` for [`read_iovecs`].
///
/// POSIX requires EINVAL for a negative count, and this conversion preserves
/// that without a separate check: every negative `i32` widens to a value far
/// above `IOV_MAX`, which [`read_iovecs`] already rejects. Naming the
/// conversion keeps that reasoning attached to it instead of leaving a bare
/// cast at each dispatch arm.
pub fn caller_iovec_count(iovcnt: i32) -> u32 {
    iovcnt as u32
}

pub fn read_iovecs(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    count: u32,
    pointer_width: u8,
) -> Result<crate::IoBuffer<NativeIovec>, Errno> {
    let count = count as usize;
    if count > platform_limits::IOV_MAX {
        return Err(Errno::EINVAL);
    }
    let mut entries = crate::IoBuffer::new();
    if count == 0 {
        return Ok(entries);
    }
    let (entry_size, base_offset, len_offset) = iovec_layout(pointer_width)?;
    let table_bytes = count.checked_mul(entry_size).ok_or(Errno::EINVAL)?;
    // The table is a raw memory offset, not a C pointer: a wasm guest may
    // legitimately place it at address 0. See `guest_ptr`'s rule 4.
    let table =
        guest_ptr::read_guest_buffer_at_any_address(host, pid, addr, table_bytes, table_bytes)?;
    entries.try_reserve_exact(count).map_err(|_| Errno::ENOMEM)?;
    let mut total: usize = 0;
    for index in 0..count {
        let offset = index * entry_size;
        let len = guest_ptr::native_pointer(&table, offset + len_offset, pointer_width)?;
        let len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
        // POSIX ignores `iov_base` when `iov_len` is zero, so a wasm64 caller
        // may leave anything at all there without naming a byte.
        let base = if len == 0 {
            0
        } else {
            guest_ptr::native_pointer(&table, offset + base_offset, pointer_width)?
        };
        total = total.checked_add(len).ok_or(Errno::EINVAL)?;
        if total > platform_limits::MAX_REPORTABLE_TRANSFER_BYTES {
            // The aggregate length of a scatter/gather transfer must be
            // representable as a return value; POSIX says EINVAL.
            return Err(Errno::EINVAL);
        }
        entries.push(NativeIovec { base, len });
    }
    Ok(entries)
}

/// Total bytes an iovec table addresses.
pub fn iovec_total(entries: &[NativeIovec]) -> Result<usize, Errno> {
    let mut total: usize = 0;
    for entry in entries {
        total = total.checked_add(entry.len).ok_or(Errno::EINVAL)?;
    }
    Ok(total)
}

/// Gather every iovec's bytes into one contiguous kernel-owned buffer.
pub fn gather(
    host: &mut dyn HostIO,
    pid: i32,
    entries: &[NativeIovec],
) -> Result<crate::IoBuffer<u8>, Errno> {
    gather_prefix(host, pid, entries, iovec_total(entries)?)
}

/// Gather a single transfer's admitted prefix without allocating for the tail.
pub(crate) fn gather_prefix(
    host: &mut dyn HostIO,
    pid: i32,
    entries: &[NativeIovec],
    length: usize,
) -> Result<crate::IoBuffer<u8>, Errno> {
    let mut out =
        guest_ptr::zeroed_io_staging(length, platform_limits::MAX_REPORTABLE_TRANSFER_BYTES)?;
    gather_range_into(host, pid, entries, 0, &mut out)?;
    Ok(out)
}

/// Fill `out` from the caller's table, starting `skip` bytes into the
/// concatenation of its buffers.
///
/// A transfer that moves in bounded steps gathers each step into the same
/// staging buffer; `skip` is the number of bytes earlier steps moved.
pub(crate) fn gather_range_into(
    host: &mut dyn HostIO,
    pid: i32,
    entries: &[NativeIovec],
    mut skip: usize,
    out: &mut [u8],
) -> Result<(), Errno> {
    let length = out.len();
    let mut cursor = 0;
    for entry in entries {
        if cursor == length {
            break;
        }
        if skip >= entry.len {
            skip -= entry.len;
            continue;
        }
        let base = entry.base.checked_add(skip as u64).ok_or(Errno::EFAULT)?;
        let take = (entry.len - skip).min(length - cursor);
        skip = 0;
        guest_ptr::read_guest_bytes_into_at_any_address(
            host, pid, base, &mut out[cursor..cursor + take],
        )?;
        cursor += take;
    }
    if cursor != length {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

/// Scatter `data` across the caller's iovecs, stopping when it runs out.
///
/// Returns the number of bytes written, which equals `data.len()` whenever the
/// table has room — the caller has already bounded the transfer by
/// [`iovec_total`].
pub fn scatter(
    host: &mut dyn HostIO,
    pid: i32,
    entries: &[NativeIovec],
    data: &[u8],
) -> Result<usize, Errno> {
    scatter_at(host, pid, entries, 0, data)
}

/// [`scatter`] starting `skip` bytes into the concatenation of the caller's
/// buffers, for the later steps of a transfer that moves in bounded steps.
pub(crate) fn scatter_at(
    host: &mut dyn HostIO,
    pid: i32,
    entries: &[NativeIovec],
    mut skip: usize,
    data: &[u8],
) -> Result<usize, Errno> {
    let mut written = 0usize;
    for entry in entries {
        if written >= data.len() {
            break;
        }
        if skip >= entry.len {
            skip -= entry.len;
            continue;
        }
        let base = entry.base.checked_add(skip as u64).ok_or(Errno::EFAULT)?;
        let take = (entry.len - skip).min(data.len() - written);
        skip = 0;
        guest_ptr::write_guest_bytes_at_any_address(
            host, pid, base, &data[written..written + take],
        )?;
        written += take;
    }
    Ok(written)
}

/// Copy and decode the caller's ancillary-data buffer.
///
/// A malformed record is EINVAL rather than a silent truncation: a caller that
/// meant to pass descriptors must not be told the message was sent without
/// them.
pub fn read_control(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    control_len: u32,
    pointer_width: u8,
) -> Result<crate::IoBuffer<NativeCmsg>, Errno> {
    let mut records = crate::IoBuffer::new();
    let control_len = control_len as usize;
    if control_len == 0 || addr == 0 {
        return Ok(records);
    }
    let layout = cmsg_layout(pointer_width)?;
    // The guest never sizes a kernel allocation on its own: `msg_controllen`
    // is a caller-chosen u32, so it is bounded by the operation's own limit
    // rather than by whichever allocation happens to fail first.
    let bytes = guest_ptr::read_guest_buffer(
        host,
        pid,
        addr,
        control_len,
        platform_limits::SOCKET_CONTROL_MAX_BYTES,
    )?;

    let mut offset = 0usize;
    while offset + layout.header <= control_len {
        let cmsg_len = guest_ptr::native_pointer(&bytes, offset + layout.len, pointer_width)?;
        let cmsg_len = usize::try_from(cmsg_len).map_err(|_| Errno::EINVAL)?;
        if cmsg_len < layout.data {
            return Err(Errno::EINVAL);
        }
        let end = offset.checked_add(cmsg_len).ok_or(Errno::EINVAL)?;
        if end > control_len {
            return Err(Errno::EINVAL);
        }
        let level = guest_ptr::u32_field(&bytes, offset + layout.level)?;
        let cmsg_type = guest_ptr::u32_field(&bytes, offset + layout.cmsg_type)?;
        let data = &bytes[offset + layout.data..end];
        if level == SOL_SOCKET
            && cmsg_type == SCM_RIGHTS
            && data.len() % SCM_RIGHTS_FD_BYTES != 0
        {
            // A partial descriptor is not a descriptor. Refusing here keeps a
            // truncated `SCM_RIGHTS` payload from installing a fd built out of
            // fewer than four bytes.
            return Err(Errno::EINVAL);
        }
        records.try_reserve(1)?;
        let owned = crate::IoBuffer::copy_from(data)?;
        records.push(NativeCmsg {
            level,
            cmsg_type,
            data: owned,
        });
        offset = align_up(end, layout.align)?;
    }
    Ok(records)
}

/// Decode an optional IPv4 `IP_PKTINFO` control from the caller-native
/// ancillary records, as Linux reads `struct in_pktinfo` on `sendmsg`.
///
/// `ipi_addr` is ignored on send, as on Linux. Other `IPPROTO_IP` records
/// are left alone, as before.
pub fn ipv4_datagram_send_control(
    records: &[NativeCmsg],
) -> Result<Option<crate::socket::Ipv4DatagramSendControl>, Errno> {
    use wasm_posix_shared::socket::{IPPROTO_IP, IP_PKTINFO};

    let mut control = None;
    for record in records
        .iter()
        .filter(|record| record.level == IPPROTO_IP && record.cmsg_type == IP_PKTINFO)
    {
        let bytes = record.data.get(..12).ok_or(Errno::EINVAL)?;
        let source: [u8; 4] = bytes[4..8].try_into().unwrap();
        control = Some(crate::socket::Ipv4DatagramSendControl {
            source: (source != [0; 4]).then_some(source),
            interface: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        });
    }
    Ok(control)
}

/// Decode optional IPv6 controls from the caller-native ancillary records.
pub fn ipv6_datagram_send_control(
    records: &[NativeCmsg],
) -> Result<Option<crate::socket::Ipv6DatagramSendControl>, Errno> {
    use wasm_posix_shared::socket::{IPPROTO_IPV6, IPV6_PKTINFO, IPV6_TCLASS};

    let mut control = None;
    for record in records.iter().filter(|record| record.level == IPPROTO_IPV6) {
        let options = control.get_or_insert_with(crate::socket::Ipv6DatagramSendControl::default);
        match record.cmsg_type {
            IPV6_PKTINFO => {
                let bytes = record.data.get(..20).ok_or(Errno::EINVAL)?;
                let address: [u8; 16] = bytes[..16].try_into().unwrap();
                options.source = (address != [0; 16]).then_some(address);
                options.interface = u32::from_le_bytes(bytes[16..].try_into().unwrap());
            }
            IPV6_TCLASS => {
                let bytes = record.data.as_slice().try_into().map_err(|_| Errno::EINVAL)?;
                options.traffic_class = match i32::from_le_bytes(bytes) {
                    -1 => None,
                    value => Some(u8::try_from(value).map_err(|_| Errno::EINVAL)?),
                };
            }
            _ => return Err(Errno::EINVAL),
        }
    }
    Ok(control)
}

/// Byte size one record occupies in a caller-native control buffer.
pub fn control_space(pointer_width: u8, data_len: usize) -> Result<usize, Errno> {
    let layout = cmsg_layout(pointer_width)?;
    let record = layout.data.checked_add(data_len).ok_or(Errno::EINVAL)?;
    align_up(record, layout.align)
}

/// How many `SCM_RIGHTS` descriptors a caller's control buffer can hold.
///
/// This is what bounds fd installation: descriptors that will not fit must
/// never become receiver OFDs, because the caller would have no way to close
/// them. The count is derived from the CALLER-native header size, so a wasm64
/// receiver is not credited with the extra room a wasm32 header would leave.
pub fn control_fd_capacity(pointer_width: u8, control_len: u32) -> Result<usize, Errno> {
    let layout = cmsg_layout(pointer_width)?;
    let control_len = control_len as usize;
    if control_len < layout.data + SCM_RIGHTS_FD_BYTES {
        return Ok(0);
    }
    Ok((control_len - layout.data) / SCM_RIGHTS_FD_BYTES)
}

const SCM_CREDENTIAL_BYTES: usize = 3 * core::mem::size_of::<u32>();

/// Even a partial control record needs room for its complete header.
fn fixed_control_span(pointer_width: u8, capacity: u32, data_len: usize) -> Result<u32, Errno> {
    let header_len = cmsg_layout(pointer_width)?.data;
    if (capacity as usize) < header_len {
        return Ok(0);
    }
    Ok(capacity.min(control_space(pointer_width, data_len)? as u32))
}

fn credential_control_span(pointer_width: u8, capacity: u32) -> Result<u32, Errno> {
    fixed_control_span(pointer_width, capacity, SCM_CREDENTIAL_BYTES)
}

fn ip_control_records(control: &crate::syscalls::IpReceiveControl) -> impl Iterator<Item = (u32, u32, &[u8])> {
    use wasm_posix_shared::socket::{IPPROTO_IP, IPPROTO_IPV6, IP_PKTINFO, IPV6_PKTINFO, IPV6_TCLASS};

    [
        (IPPROTO_IP, IP_PKTINFO, control.ipv4_packet_info.as_ref().map(|bytes| bytes.as_slice())),
        (IPPROTO_IPV6, IPV6_PKTINFO, control.packet_info.as_ref().map(|bytes| bytes.as_slice())),
        (IPPROTO_IPV6, IPV6_TCLASS, control.traffic_class.as_ref().map(|bytes| bytes.as_slice())),
    ]
    .into_iter()
    .filter_map(|(level, kind, data)| data.map(|bytes| (level, kind, bytes)))
}

fn ip_control_span(
    pointer_width: u8,
    capacity: u32,
    control: &crate::syscalls::IpReceiveControl,
) -> Result<u32, Errno> {
    let mut span = 0;
    for (_, _, data) in ip_control_records(control) {
        span += fixed_control_span(pointer_width, capacity - span, data.len())?;
    }
    Ok(span)
}

fn write_fixed_control(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    capacity: u32,
    pointer_width: u8,
    level: u32,
    kind: u32,
    data: &[u8],
) -> Result<(u32, bool), Errno> {
    let layout = cmsg_layout(pointer_width)?;
    let record_len = layout.data + data.len();
    let published = if addr == 0 { 0 } else {
        fixed_control_span(pointer_width, capacity, data.len())?
    };
    let truncated = (published as usize) < record_len;
    if published != 0 {
        const MAX_SPACE: usize = process_layout::cmsghdr::WASM64_SIZE as usize + 20 + 7;
        let mut bytes = [0; MAX_SPACE];
        let reported_len = record_len.min(published as usize);
        guest_ptr::write_native_long(&mut bytes, layout.len, pointer_width, reported_len as i64)?;
        guest_ptr::write_u32_field(&mut bytes, layout.level, level)?;
        guest_ptr::write_u32_field(&mut bytes, layout.cmsg_type, kind)?;
        bytes[layout.data..record_len].copy_from_slice(data);
        guest_ptr::write_guest_bytes(host, pid, addr, &bytes[..published as usize])?;
    }
    Ok((published, truncated))
}

/// Serialize kernel-supplied credentials before any SCM_RIGHTS record.
pub(crate) fn write_scm_credentials(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    capacity: u32,
    pointer_width: u8,
    credentials: [u32; 3],
) -> Result<(u32, bool), Errno> {
    let mut data = [0; SCM_CREDENTIAL_BYTES];
    for (field, value) in data.chunks_exact_mut(4).zip(credentials) {
        field.copy_from_slice(&value.to_le_bytes());
    }
    write_fixed_control(
        host, pid, addr, capacity, pointer_width, SOL_SOCKET,
        wasm_posix_shared::socket::SCM_CREDENTIALS, &data,
    )
}

pub(crate) fn write_ip_control(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    capacity: u32,
    pointer_width: u8,
    control: &crate::syscalls::IpReceiveControl,
) -> Result<(u32, bool), Errno> {
    let mut span = 0;
    let mut truncated = false;
    for (level, kind, data) in ip_control_records(control) {
        let next = addr.checked_add(u64::from(span)).ok_or(Errno::EFAULT)?;
        let (count, partial) = write_fixed_control(
            host, pid, next, capacity - span, pointer_width, level, kind, data,
        )?;
        span += count;
        truncated |= partial;
    }
    Ok((span, truncated))
}

/// Serialize one `SCM_RIGHTS` record into the caller's control buffer.
///
/// Returns the `msg_controllen` the caller should observe: the record's
/// aligned span, never more than the buffer it supplied.
pub fn write_scm_rights(
    host: &mut dyn HostIO,
    pid: i32,
    addr: u64,
    control_len: u32,
    pointer_width: u8,
    fds: &[i32],
) -> Result<u32, Errno> {
    if fds.is_empty() {
        return Ok(0);
    }
    let layout = cmsg_layout(pointer_width)?;
    let data_len = fds
        .len()
        .checked_mul(SCM_RIGHTS_FD_BYTES)
        .ok_or(Errno::EOVERFLOW)?;
    let record_len = layout.data.checked_add(data_len).ok_or(Errno::EOVERFLOW)?;
    let span = align_up(record_len, layout.align)?;
    let control_len = control_len as usize;
    if record_len > control_len {
        // The caller's capacity was checked before any descriptor was
        // installed, so reaching this is a kernel accounting error rather
        // than a caller mistake.
        return Err(Errno::EIO);
    }
    let published = span.min(control_len);
    addr.checked_add(published as u64).ok_or(Errno::EFAULT)?;
    let mut header = [0u8; process_layout::cmsghdr::WASM64_SIZE as usize];
    guest_ptr::write_native_long(&mut header, layout.len, pointer_width, record_len as i64)?;
    guest_ptr::write_u32_field(&mut header, layout.level, SOL_SOCKET)?;
    guest_ptr::write_u32_field(&mut header, layout.cmsg_type, SCM_RIGHTS)?;
    let mut buffer = [0u8; 4096];
    let mut written = 0;
    while written < published {
        let take = buffer.len().min(published - written);
        buffer[..take].fill(0);
        if written == 0 { buffer[..layout.data].copy_from_slice(&header[..layout.data]); }
        let mut offset = written.max(layout.data);
        let data_end = (written + take).min(record_len);
        while offset < data_end {
            let index = (offset - layout.data) / SCM_RIGHTS_FD_BYTES;
            let local = offset - written;
            buffer[local..local + SCM_RIGHTS_FD_BYTES].copy_from_slice(&fds[index].to_le_bytes());
            offset += SCM_RIGHTS_FD_BYTES;
        }
        guest_ptr::write_guest_bytes(host, pid, addr + written as u64, &buffer[..take])?;
        written += take;
    }
    u32::try_from(published).map_err(|_| Errno::EOVERFLOW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::GuestMemoryHost;
    use alloc::vec;

    const BASE: u64 = 0x1_0000;

    #[test]
    fn caller_iovec_counts_reject_negative_and_oversized_tables() {
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        // A negative `int iovcnt` must be EINVAL, and must not alias a legal
        // table size through the widening the dispatch arms perform.
        for count in [-1i32, i32::MIN, -1024] {
            assert_eq!(
                read_iovecs(&mut guest, 1, BASE, caller_iovec_count(count), 4),
                Err(Errno::EINVAL),
                "iovcnt {count} widened into a legal table size",
            );
        }
        assert_eq!(
            read_iovecs(
                &mut guest,
                1,
                BASE,
                caller_iovec_count(
                    i32::try_from(platform_limits::IOV_MAX + 1).unwrap()
                ),
                4,
            ),
            Err(Errno::EINVAL),
        );
        // POSIX ignores the table pointer entirely when the count is zero, so
        // a null table with no entries is a legal request for zero bytes.
        assert_eq!(
            read_iovecs(&mut guest, 1, 0, caller_iovec_count(0), 4),
            Ok(crate::IoBuffer::new()),
        );
    }

    fn write_msghdr(
        guest: &mut GuestMemoryHost,
        addr: u64,
        pointer_width: u8,
        hdr: NativeMsghdr,
    ) {
        let layout = msghdr_layout(pointer_width).unwrap();
        let mut bytes = vec![0u8; layout.size];
        guest_ptr::write_native_pointer(&mut bytes, layout.name, pointer_width, hdr.name_addr)
            .unwrap();
        guest_ptr::write_u32_field(&mut bytes, layout.name_len, hdr.name_len).unwrap();
        guest_ptr::write_native_pointer(&mut bytes, layout.iov, pointer_width, hdr.iov_addr)
            .unwrap();
        guest_ptr::write_u32_field(&mut bytes, layout.iov_len, hdr.iov_count).unwrap();
        guest_ptr::write_native_pointer(
            &mut bytes,
            layout.control,
            pointer_width,
            hdr.control_addr,
        )
        .unwrap();
        guest_ptr::write_u32_field(&mut bytes, layout.control_len, hdr.control_len).unwrap();
        guest_ptr::write_u32_field(&mut bytes, layout.flags, hdr.flags).unwrap();
        guest.poke(addr, &bytes);
    }

    fn write_iovecs(
        guest: &mut GuestMemoryHost,
        addr: u64,
        pointer_width: u8,
        entries: &[NativeIovec],
    ) {
        let (size, base_offset, len_offset) = iovec_layout(pointer_width).unwrap();
        let mut table = vec![0u8; size * entries.len()];
        for (index, entry) in entries.iter().enumerate() {
            let at = index * size;
            guest_ptr::write_native_pointer(&mut table, at + base_offset, pointer_width, entry.base)
                .unwrap();
            guest_ptr::write_native_pointer(
                &mut table,
                at + len_offset,
                pointer_width,
                entry.len as u64,
            )
            .unwrap();
        }
        guest.poke(addr, &table);
    }

    #[test]
    fn ipv6_loopback_recvmsg_returns_destination_and_traffic_class() {
        use crate::{guest_recvmsg::GuestRecvmsg, lock::AdvisoryLockManager, process::Process, syscalls};
        use wasm_posix_shared::socket::{
            AF_INET6, IPPROTO_IPV6, IPV6_PKTINFO, IPV6_RECVPKTINFO, IPV6_RECVTCLASS,
            IPV6_TCLASS, SOCK_DGRAM,
        };

        for width in [4, 8] {
            let mut proc = Process::new(81_220 + u32::from(width));
            proc.pointer_width = width;
            let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096);
            let mut locks = AdvisoryLockManager::new();
            let receiver = syscalls::sys_socket(&mut proc, &mut host, AF_INET6, SOCK_DGRAM, 0).unwrap();
            let sender = syscalls::sys_socket(&mut proc, &mut host, AF_INET6, SOCK_DGRAM, 0).unwrap();

            let mut destination = [0; 28];
            destination[..2].copy_from_slice(&(AF_INET6 as u16).to_le_bytes());
            destination[23] = 1;
            syscalls::sys_bind(&mut proc, &mut host, receiver, &destination).unwrap();
            assert_eq!(syscalls::sys_getsockname(&proc, receiver, &mut destination), Ok(28));
            syscalls::sys_setsockopt(&mut proc, receiver, IPPROTO_IPV6, IPV6_RECVPKTINFO, 1).unwrap();
            syscalls::sys_setsockopt(&mut proc, receiver, IPPROTO_IPV6, IPV6_RECVTCLASS, 1).unwrap();
            syscalls::sys_setsockopt(&mut proc, sender, IPPROTO_IPV6, IPV6_TCLASS, 40).unwrap();
            assert_eq!(syscalls::sys_sendto(&mut proc, &mut host, sender, b"udp6", 0, &destination), Ok(4));

            let control = BASE + 512;
            let pktinfo_space = control_space(width, 20).unwrap();
            let tclass_space = control_space(width, 4).unwrap();
            write_iovecs(&mut host, BASE + 128, width, &[NativeIovec { base: BASE + 256, len: 4 }]);
            write_msghdr(&mut host, BASE, width, NativeMsghdr {
                name_addr: 0, name_len: 0, iov_addr: BASE + 128, iov_count: 1,
                control_addr: control, control_len: (pktinfo_space + tclass_space) as u32, flags: 0,
            });
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(4));
            let header = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            let records = read_control(&mut host, tid as i32, control, header.control_len, width).unwrap();
            syscalls::sys_close(&mut proc, &mut host, sender).unwrap();
            syscalls::sys_close(&mut proc, &mut host, receiver).unwrap();

            assert_eq!(header.control_len as usize, pktinfo_space + tclass_space);
            assert_eq!(records.len(), 2);
            assert_eq!((records[0].level, records[0].cmsg_type), (IPPROTO_IPV6, IPV6_PKTINFO));
            assert_eq!(&records[0].data[..16], &destination[8..24]);
            assert_eq!(&records[0].data[16..], &1u32.to_le_bytes());
            assert_eq!((records[1].level, records[1].cmsg_type), (IPPROTO_IPV6, IPV6_TCLASS));
            assert_eq!(&records[1].data[..], &40i32.to_le_bytes());
        }
    }

    #[test]
    fn ipv4_recvmsg_returns_packet_info_when_enabled() {
        use crate::{guest_recvmsg::GuestRecvmsg, lock::AdvisoryLockManager, process::Process, syscalls};
        use wasm_posix_shared::socket::{AF_INET, IPPROTO_IP, IP_PKTINFO, MSG_CTRUNC, SOCK_DGRAM};

        for width in [4, 8] {
            let mut proc = Process::new(81_240 + u32::from(width));
            proc.pointer_width = width;
            let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096);
            let mut locks = AdvisoryLockManager::new();
            let receiver = syscalls::sys_socket(&mut proc, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
            let sender = syscalls::sys_socket(&mut proc, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();

            // Bound to INADDR_ANY, so only the control message names 127.0.0.1.
            let mut destination = [0; 16];
            destination[..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
            syscalls::sys_bind(&mut proc, &mut host, receiver, &destination).unwrap();
            assert_eq!(syscalls::sys_getsockname(&proc, receiver, &mut destination), Ok(16));
            destination[4..8].copy_from_slice(&[127, 0, 0, 1]);

            let pktinfo_space = control_space(width, 12).unwrap();
            let control = BASE + 512;
            let mut receive = |proc: &mut Process, host: &mut GuestMemoryHost, control_len: u32| {
                assert_eq!(syscalls::sys_sendto(proc, host, sender, b"udp4", 0, &destination), Ok(4));
                write_iovecs(host, BASE + 128, width, &[NativeIovec { base: BASE + 256, len: 4 }]);
                write_msghdr(host, BASE, width, NativeMsghdr {
                    name_addr: 0, name_len: 0, iov_addr: BASE + 128, iov_count: 1,
                    control_addr: control, control_len, flags: 0,
                });
                let received = GuestRecvmsg::receive(proc, host, &mut locks, tid, receiver, BASE, 0).unwrap();
                assert_eq!(received.publish(proc, host, &mut locks), Ok(4));
                let header = read_msghdr(host, tid as i32, BASE, width).unwrap();
                let records = read_control(host, tid as i32, control, header.control_len, width).unwrap();
                (header, records)
            };

            // Off by default, as on Linux.
            let (header, records) = receive(&mut proc, &mut host, pktinfo_space as u32);
            assert_eq!((header.control_len, records.len()), (0, 0));

            syscalls::sys_setsockopt(&mut proc, receiver, IPPROTO_IP, IP_PKTINFO, 1).unwrap();
            let (header, records) = receive(&mut proc, &mut host, pktinfo_space as u32);
            assert_eq!(header.control_len as usize, pktinfo_space);
            assert_eq!(header.flags & MSG_CTRUNC, 0);
            assert_eq!(records.len(), 1);
            assert_eq!((records[0].level, records[0].cmsg_type), (IPPROTO_IP, IP_PKTINFO));
            // ipi_ifindex 1 (lo), ipi_spec_dst and ipi_addr 127.0.0.1.
            assert_eq!(&records[0].data[..], &[1, 0, 0, 0, 127, 0, 0, 1, 127, 0, 0, 1]);

            // A buffer with room for the header only reports a truncated record.
            let header_only = cmsg_layout(width).unwrap().data as u32;
            let (header, _) = receive(&mut proc, &mut host, header_only);
            assert_eq!(header.control_len, header_only);
            assert_ne!(header.flags & MSG_CTRUNC, 0);

            syscalls::sys_close(&mut proc, &mut host, sender).unwrap();
            syscalls::sys_close(&mut proc, &mut host, receiver).unwrap();
        }
    }

    #[test]
    fn ipv4_sendmsg_control_reads_in_pktinfo() {
        use wasm_posix_shared::socket::{IPPROTO_IP, IP_PKTINFO, IP_TOS};

        let record = |kind, data: &[u8]| NativeCmsg {
            level: IPPROTO_IP, cmsg_type: kind, data: crate::IoBuffer::copy_from(data).unwrap(),
        };
        // ipi_ifindex 1, ipi_spec_dst 127.0.0.1; ipi_addr is ignored on send.
        let packet_info = [1, 0, 0, 0, 127, 0, 0, 1, 10, 0, 0, 1];
        let control = ipv4_datagram_send_control(&[record(IP_PKTINFO, &packet_info)]).unwrap().unwrap();
        assert_eq!((control.source, control.interface), (Some([127, 0, 0, 1]), 1));

        let control = ipv4_datagram_send_control(&[record(IP_PKTINFO, &[0; 12])]).unwrap().unwrap();
        assert_eq!((control.source, control.interface), (None, 0));
        assert!(matches!(
            ipv4_datagram_send_control(&[record(IP_PKTINFO, &[0; 8])]),
            Err(Errno::EINVAL)
        ));
        // Other IPPROTO_IP records are left to the existing send path.
        assert!(ipv4_datagram_send_control(&[record(IP_TOS, &[0; 4])]).unwrap().is_none());
    }

    #[test]
    fn ipv6_sendmsg_control_preserves_packet_source_and_traffic_class() {
        use wasm_posix_shared::socket::{IPPROTO_IPV6, IPV6_PKTINFO, IPV6_TCLASS};

        let mut packet_info = [0; 20];
        packet_info[15] = 1;
        packet_info[16..].copy_from_slice(&1u32.to_le_bytes());
        let mut records = [
            NativeCmsg { level: IPPROTO_IPV6, cmsg_type: IPV6_PKTINFO,
                data: crate::IoBuffer::copy_from(&packet_info).unwrap() },
            NativeCmsg { level: IPPROTO_IPV6, cmsg_type: IPV6_TCLASS,
                data: crate::IoBuffer::copy_from(&40i32.to_le_bytes()).unwrap() },
        ];

        let control = ipv6_datagram_send_control(&records).unwrap().unwrap();
        assert_eq!(control.source, Some(packet_info[..16].try_into().unwrap()));
        assert_eq!(control.interface, 1);
        assert_eq!(control.traffic_class, Some(40));
        records[1].data = crate::IoBuffer::copy_from(&(-1i32).to_le_bytes()).unwrap();
        assert_eq!(ipv6_datagram_send_control(&records).unwrap().unwrap().traffic_class, None);
        records[1].data = crate::IoBuffer::copy_from(&256i32.to_le_bytes()).unwrap();
        assert!(matches!(ipv6_datagram_send_control(&records), Err(Errno::EINVAL)));
    }

    #[test]
    fn unix_datagram_recvmsg_carries_credentials_before_rights() {
        use crate::{guest_recvmsg::GuestRecvmsg, lock::AdvisoryLockManager, process::Process, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, MSG_CTRUNC, SCM_CREDENTIALS, SO_PASSCRED, SOCK_DGRAM};

        for width in [4, 8] {
            let mut proc = Process::new(81_168);
            proc.pointer_width = width;
            let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096);
            let mut locks = AdvisoryLockManager::new();
            let (sender, receiver) = syscalls::sys_socketpair(
                &mut proc, &mut host, AF_UNIX, SOCK_DGRAM, 0,
            ).unwrap();
            let control = BASE + 512;
            let credential_space = control_space(width, SCM_CREDENTIAL_BYTES).unwrap();
            let rights_space = control_space(width, SCM_RIGHTS_FD_BYTES).unwrap();
            let mut header = NativeMsghdr {
                name_addr: 0, name_len: 0, iov_addr: 0, iov_count: 0,
                control_addr: control, control_len: (credential_space + rights_space) as u32, flags: 0,
            };

            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"", 0, None, vec![]).unwrap();
            syscalls::sys_setsockopt(&mut proc, receiver, SOL_SOCKET, SO_PASSCRED, 1).unwrap();
            write_msghdr(&mut host, BASE, width, header);
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0));
            let output = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            let records = read_control(&mut host, tid as i32, control, output.control_len, width).unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].cmsg_type, SCM_CREDENTIALS);
            assert_eq!(&records[0].data[..], &[0u32, 65_534, 65_534].map(u32::to_le_bytes).concat());

            let original = syscalls::sys_memfd_create(&mut proc, b"credentials-and-rights", 0).unwrap();
            let rights = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap();
            proc.setresgid(5_001, 5_002, 0).unwrap();
            proc.setresuid(4_001, 4_002, 0).unwrap();
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"", 0, None, vec![rights]).unwrap();
            proc.setresuid(0, 0, 0).unwrap();
            proc.setresgid(0, 0, 0).unwrap();
            write_msghdr(&mut host, BASE, width, header);

            // Reject a fault in the second record before dequeuing the datagram
            // or installing any of its descriptors.
            let fault = control + credential_space as u64;
            host.write_fault = Some(fault..fault + 1);
            let before = host.memory.clone();
            assert_eq!(
                GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).err(),
                Some(Errno::EFAULT),
            );
            assert_eq!(host.memory, before);
            host.write_fault = None;

            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0));
            let output = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            assert_eq!(output.control_len, header.control_len);
            assert_eq!(output.flags, 0);
            let records = read_control(&mut host, tid as i32, control, output.control_len, width).unwrap();
            assert_eq!(records.iter().map(|r| r.cmsg_type).collect::<alloc::vec::Vec<_>>(), [SCM_CREDENTIALS, SCM_RIGHTS]);
            assert_eq!(&records[0].data[..], &[tid, 4_001, 5_001].map(u32::to_le_bytes).concat());
            let transferred = i32::from_le_bytes(records[1].data[..].try_into().unwrap());

            let rights = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap();
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"", 0, None, vec![rights]).unwrap();
            header.control_len = (cmsg_layout(width).unwrap().data + 4) as u32;
            write_msghdr(&mut host, BASE, width, header);
            let count = proc.fd_table.iter().count();
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0));
            let output = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            assert_eq!(output.control_len, header.control_len);
            assert_eq!(output.flags, MSG_CTRUNC);
            let records = read_control(&mut host, tid as i32, control, output.control_len, width).unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].cmsg_type, SCM_CREDENTIALS);
            assert_eq!(&records[0].data[..], &tid.to_le_bytes());
            assert_eq!(proc.fd_table.iter().count(), count);

            for fd in [sender, receiver, original, transferred] {
                syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap();
            }
        }
    }

    #[test]
    fn recvmsg_output_faults_preserve_queued_bytes_and_descriptor_ownership() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM, SOCK_STREAM, MSG_CMSG_CLOEXEC, MSG_DONTWAIT};
        for width in [4, 8] { for kind in [SOCK_DGRAM, SOCK_STREAM] { for fault in 0..4 {
            let mut proc = Process::new(81_160); proc.pointer_width = width;
            let tid = proc.pid; let mut host = GuestMemoryHost::new(BASE, 4096); host.memory.fill(0xa5);
            let mut locks = AdvisoryLockManager::new();
            let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, kind, 0).unwrap();
            let original = syscalls::sys_memfd_create(&mut proc, b"receive-output-fault", 0).unwrap();
            syscalls::sys_write(&mut proc, &mut host, original, b"retained").unwrap();
            let snapshot = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap(); let id = snapshot.ofd_id;
            assert_eq!(syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"data", 0, None, vec![snapshot]), Ok(4));
            syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, original).unwrap();
            let layout = msghdr_layout(width).unwrap(); let payload = BASE + 512; let control = BASE + 768; let name = BASE + 896;
            let header = NativeMsghdr { name_addr: name, name_len: 2, iov_addr: BASE + 128, iov_count: 2,
                control_addr: control, control_len: control_space(width, 4).unwrap() as u32, flags: 0 };
            write_msghdr(&mut host, BASE, width, header);
            write_iovecs(&mut host, header.iov_addr, width, &[NativeIovec { base: payload, len: 2 }, NativeIovec { base: payload + 2, len: 2 }]);
            let before = host.memory.clone(); let descriptors = proc.fd_table.iter().count();
            let address = match fault { 0 => payload + 2, 1 => control, 2 => BASE + layout.flags as u64, _ => BASE + layout.name_len as u64 };
            host.write_fault = Some(address..address + 1);
            let result = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, MSG_DONTWAIT)
                .and_then(|received| received.publish(&mut proc, &mut host, &mut locks));
            assert_eq!(result, Err(Errno::EFAULT));
            assert!(host.memory == before, "output modified before refusal at width {width}, kind {kind}, fault {fault}");
            assert_eq!(proc.fd_table.iter().count(), descriptors);
            assert!(crate::ofd::has_in_flight_ofd(id));
            host.write_fault = None;
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, MSG_DONTWAIT | MSG_CMSG_CLOEXEC).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(4));
            assert_eq!(host.peek(payload, 4), b"data");
            let output = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            let records = read_control(&mut host, tid as i32, control, output.control_len, width).unwrap();
            let fd = i32::from_le_bytes(records[0].data[..4].try_into().unwrap());
            assert_ne!(proc.fd_table.get(fd).unwrap().fd_flags & wasm_posix_shared::fd_flags::FD_CLOEXEC, 0);
            let mut bytes = [0; 8]; assert_eq!(syscalls::sys_pread(&mut proc, &mut host, fd, &mut bytes, 0), Ok(8)); assert_eq!(&bytes, b"retained");
            for fd in [sender, receiver, fd] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
        } } }
    }

    #[test]
    fn recvmsg_ignores_unused_capacity_and_readonly_header_inputs() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};
        for width in [4, 8] { for unused in 0..3 {
            let mut proc = Process::new(81_161); proc.pointer_width = width; let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096); let mut locks = AdvisoryLockManager::new();
            let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let original = syscalls::sys_memfd_create(&mut proc, b"bounded-control", 0).unwrap();
            let snapshot = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap();
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"", 0, None, vec![snapshot]).unwrap();
            let name = BASE + 4000; let control = BASE + 4096 - control_space(width, 4).unwrap() as u64;
            let header = NativeMsghdr { name_addr: name, name_len: u32::MAX, iov_addr: if width == 4 { u32::MAX as u64 } else { u64::MAX }, iov_count: 0,
                control_addr: control, control_len: u32::MAX, flags: 0 };
            write_msghdr(&mut host, BASE, width, header);
            let layout = msghdr_layout(width).unwrap();
            host.write_fault = Some(match unused { 0 => BASE + layout.iov as u64..BASE + layout.iov as u64 + width as u64,
                1 => name..control, _ => control + control_space(width, 4).unwrap() as u64..u64::MAX });
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0));
            let output = read_msghdr(&mut host, tid as i32, BASE, width).unwrap();
            assert_eq!(output.name_len, 0); assert_eq!(output.control_len as usize, control_space(width, 4).unwrap());
            let records = read_control(&mut host, tid as i32, control, output.control_len, width).unwrap();
            let received = i32::from_le_bytes(records[0].data[..4].try_into().unwrap());
            for fd in [sender, receiver, original, received] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
        } }
    }

    #[test]
    fn recvmsg_checks_exact_socket_before_guest_metadata_and_keeps_retry_after_fd_reuse() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls, blocked_retry::BlockingRetryOperation};
        use wasm_posix_shared::socket::{AF_UNIX, AF_NETLINK, SOCK_DGRAM};
        for width in [4, 8] {
            let mut proc = Process::new(81_162); proc.pointer_width = width; let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096); let mut locks = AdvisoryLockManager::new();
            let file = syscalls::sys_memfd_create(&mut proc, b"not-a-socket", 0).unwrap();
            assert_eq!(GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, -1, u64::MAX, 0).err(), Some(Errno::EBADF));
            assert_eq!(GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, file, u64::MAX, 0).err(), Some(Errno::ENOTSOCK));
            let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let header = NativeMsghdr { name_addr: 0, name_len: 0, iov_addr: BASE + 128, iov_count: 1, control_addr: 0, control_len: 0, flags: 0 };
            write_msghdr(&mut host, BASE, width, header); write_iovecs(&mut host, header.iov_addr, width, &[NativeIovec { base: BASE + 512, len: 4 }]);
            let before = host.memory.clone();
            assert_eq!(GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).err(), Some(Errno::EAGAIN));
            assert_eq!(host.memory, before);
            let token = proc.blocked_retries.token_for(tid, BlockingRetryOperation::Recvmsg).unwrap();
            syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, receiver).unwrap();
            let replacement = syscalls::sys_socket(&mut proc, &mut host, AF_NETLINK, SOCK_DGRAM, crate::netlink::NETLINK_KOBJECT_UEVENT).unwrap();
            assert_eq!(replacement, receiver);
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"kept", 0, None, vec![]).unwrap();
            proc.blocked_retries.activate(tid, token, BlockingRetryOperation::Recvmsg).unwrap();
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            proc.blocked_retries.clear_active();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(4));
            assert_eq!(host.peek(BASE + 512, 4), b"kept");
            syscalls::release_blocking_retry_binding(&mut proc, &mut locks, &mut host, tid, token).unwrap();
            for fd in [sender, receiver, file] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
        }
    }

    #[test]
    fn recvmsg_peek_and_zero_payload_keep_rights_and_owner_refuses_stale_image() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM, MSG_PEEK};
        for width in [4, 8] {
            let mut proc = Process::new(81_163); proc.pointer_width = width; let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096); let mut locks = AdvisoryLockManager::new();
            let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
            let original = syscalls::sys_memfd_create(&mut proc, b"peek-and-stale", 0).unwrap();
            let snapshot = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap(); let id = snapshot.ofd_id;
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"", 0, None, vec![snapshot]).unwrap();
            syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, original).unwrap();
            let header = NativeMsghdr { name_addr: 0, name_len: 0, iov_addr: if width == 4 { u32::MAX as u64 } else { u64::MAX }, iov_count: 0,
                control_addr: BASE + 512, control_len: control_space(width, 4).unwrap() as u32, flags: 0 };
            write_msghdr(&mut host, BASE, width, header);
            for _ in 0..2 {
                let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, MSG_PEEK).unwrap();
                assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0));
                let records = read_control(&mut host, tid as i32, header.control_addr, header.control_len, width).unwrap();
                let fd = i32::from_le_bytes(records[0].data[..4].try_into().unwrap());
                syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap();
                assert!(crate::ofd::has_in_flight_ofd(id));
            }
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            let before = host.memory.clone(); proc.exec_generation += 1;
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Err(Errno::ESRCH));
            assert_eq!(host.memory, before); assert!(!crate::ofd::has_in_flight_ofd(id));
            for fd in [sender, receiver] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
        }
    }

    #[test]
    fn recvmsg_staging_admission_refuses_before_removing_a_carrier() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_DGRAM};
        let mut proc = Process::new(81_164); let tid = proc.pid;
        let mut host = GuestMemoryHost::new(BASE, 131072); let mut locks = AdvisoryLockManager::new();
        let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_DGRAM, 0).unwrap();
        syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"kept", 0, None, vec![]).unwrap();
        let header = NativeMsghdr { name_addr: 0, name_len: 0, iov_addr: BASE + 128, iov_count: 1, control_addr: 0, control_len: 0, flags: 0 };
        write_msghdr(&mut host, BASE, 4, header); write_iovecs(&mut host, header.iov_addr, 4, &[NativeIovec { base: BASE + 4096, len: 65537 }]);
        let before = host.memory.clone(); let held = crate::io_buffer::IO_MEMORY.usage().0;
        { let _limit = crate::io_buffer::test_budget(held + 1024);
          assert_eq!(GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).err(), Some(Errno::ENOMEM)); }
        assert!(host.memory == before); assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
        assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(4)); assert_eq!(host.peek(BASE + 4096, 4), b"kept");
        for fd in [sender, receiver] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
    }

    #[test]
    fn recvmsg_zero_stream_capacity_does_not_consume_the_queued_rights() {
        use crate::{guest_recvmsg::GuestRecvmsg, process::Process, lock::AdvisoryLockManager, syscalls};
        use wasm_posix_shared::socket::{AF_UNIX, SOCK_STREAM};
        for width in [4, 8] {
            let mut proc = Process::new(81_165); proc.pointer_width = width; let tid = proc.pid;
            let mut host = GuestMemoryHost::new(BASE, 4096); let mut locks = AdvisoryLockManager::new();
            let (sender, receiver) = syscalls::sys_socketpair(&mut proc, &mut host, AF_UNIX, SOCK_STREAM, 0).unwrap();
            let original = syscalls::sys_memfd_create(&mut proc, b"zero-stream", 0).unwrap();
            let snapshot = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap(); let id = snapshot.ofd_id;
            syscalls::sys_sendmsg(&mut proc, &mut host, sender, b"x", 0, None, vec![snapshot]).unwrap();
            syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, original).unwrap();
            let mut header = NativeMsghdr { name_addr: 0, name_len: 0, iov_addr: 0, iov_count: 0,
                control_addr: if width == 4 { u32::MAX as u64 } else { u64::MAX }, control_len: 1, flags: 0 };
            write_msghdr(&mut host, BASE, width, header);
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(0)); assert!(crate::ofd::has_in_flight_ofd(id));
            header.iov_addr = BASE + 128; header.iov_count = 1; header.control_addr = BASE + 512; header.control_len = control_space(width, 4).unwrap() as u32;
            write_msghdr(&mut host, BASE, width, header); write_iovecs(&mut host, header.iov_addr, width, &[NativeIovec { base: BASE + 1024, len: 1 }]);
            let received = GuestRecvmsg::receive(&mut proc, &mut host, &mut locks, tid, receiver, BASE, 0).unwrap();
            assert_eq!(received.publish(&mut proc, &mut host, &mut locks), Ok(1)); assert_eq!(host.peek(BASE + 1024, 1), b"x");
            let records = read_control(&mut host, tid as i32, header.control_addr, header.control_len, width).unwrap();
            let fd = i32::from_le_bytes(records[0].data[..4].try_into().unwrap());
            for fd in [sender, receiver, fd] { syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut host, fd).unwrap(); }
        }
    }

    #[test]
    fn a_msghdr_decodes_identically_on_both_caller_widths() {
        for pointer_width in [4u8, 8u8] {
            let mut guest = GuestMemoryHost::new(BASE, 4096);
            let expected = NativeMsghdr {
                name_addr: BASE + 0x100,
                name_len: 16,
                iov_addr: BASE + 0x200,
                iov_count: 2,
                control_addr: BASE + 0x300,
                control_len: 24,
                flags: 0,
            };
            write_msghdr(&mut guest, BASE, pointer_width, expected);
            assert_eq!(
                read_msghdr(&mut guest, 1, BASE, pointer_width).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn iovlen_and_controllen_stay_32_bit_on_wasm64() {
        // musl keeps both fields `int`/`socklen_t` wide on wasm64 and pads
        // after them. Poisoning the padding must not change the decoded
        // counts: reading either as a size_t would fold the pad into the
        // high half.
        let pointer_width = 8u8;
        let layout = msghdr_layout(pointer_width).unwrap();
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let header = NativeMsghdr {
            name_addr: 0,
            name_len: 0,
            iov_addr: BASE + 0x200,
            iov_count: 3,
            control_addr: 0,
            control_len: 7,
            flags: 0,
        };
        write_msghdr(&mut guest, BASE, pointer_width, header);
        guest.poke(
            BASE + layout.iov_len as u64 + 4,
            &0xdead_beefu32.to_le_bytes(),
        );
        guest.poke(
            BASE + layout.control_len as u64 + 4,
            &0xfeed_faceu32.to_le_bytes(),
        );
        let decoded = read_msghdr(&mut guest, 1, BASE, pointer_width).unwrap();
        assert_eq!(decoded.iov_count, 3);
        assert_eq!(decoded.control_len, 7);
    }

    #[test]
    fn msg_iovlen_above_iov_max_is_emsgsize() {
        // Linux's __copy_msghdr rejects the array with EMSGSIZE for both
        // sendmsg and recvmsg; only the readv/writev family keeps POSIX's
        // EINVAL (see `read_iovecs`).
        for pointer_width in [4u8, 8u8] {
            let mut guest = GuestMemoryHost::new(BASE, 4096);
            let mut header = NativeMsghdr {
                name_addr: 0,
                name_len: 0,
                iov_addr: BASE + 0x200,
                iov_count: platform_limits::IOV_MAX as u32,
                control_addr: 0,
                control_len: 0,
                flags: 0,
            };
            write_msghdr(&mut guest, BASE, pointer_width, header);
            assert!(read_msghdr(&mut guest, 1, BASE, pointer_width).is_ok());
            header.iov_count = platform_limits::IOV_MAX as u32 + 1;
            write_msghdr(&mut guest, BASE, pointer_width, header);
            assert_eq!(
                read_msghdr(&mut guest, 1, BASE, pointer_width).unwrap_err(),
                Errno::EMSGSIZE,
            );
        }
    }

    #[test]
    fn gather_and_scatter_round_trip_across_multiple_buffers() {
        for pointer_width in [4u8, 8u8] {
            let mut guest = GuestMemoryHost::new(BASE, 8192);
            let entries = [
                NativeIovec {
                    base: BASE + 0x400,
                    len: 3,
                },
                // A zero-length entry is skipped entirely and its base is
                // never dereferenced.
                NativeIovec { base: 0, len: 0 },
                NativeIovec {
                    base: BASE + 0x500,
                    len: 2,
                },
            ];
            guest.poke(BASE + 0x400, &[1, 2, 3]);
            guest.poke(BASE + 0x500, &[4, 5]);
            write_iovecs(&mut guest, BASE + 0x200, pointer_width, &entries);

            let decoded =
                read_iovecs(&mut guest, 1, BASE + 0x200, 3, pointer_width).unwrap();
            assert_eq!(decoded, entries);
            assert_eq!(gather(&mut guest, 1, &decoded).unwrap(), vec![1, 2, 3, 4, 5]);

            assert_eq!(
                scatter(&mut guest, 1, &decoded, &[9, 8, 7, 6, 5]).unwrap(),
                5
            );
            assert_eq!(guest.peek(BASE + 0x400, 3), &[9, 8, 7]);
            assert_eq!(guest.peek(BASE + 0x500, 2), &[6, 5]);
        }
    }

    #[test]
    fn a_short_result_fills_only_the_leading_iovecs() {
        let mut guest = GuestMemoryHost::new(BASE, 8192);
        let entries = [
            NativeIovec {
                base: BASE + 0x400,
                len: 4,
            },
            NativeIovec {
                base: BASE + 0x500,
                len: 4,
            },
        ];
        guest.poke(BASE + 0x500, &[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(scatter(&mut guest, 1, &entries, &[1, 2]).unwrap(), 2);
        assert_eq!(guest.peek(BASE + 0x400, 2), &[1, 2]);
        // The untouched trailing buffer keeps the caller's bytes.
        assert_eq!(guest.peek(BASE + 0x500, 4), &[0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn an_iovec_count_above_iov_max_is_rejected_before_the_table_is_read() {
        let mut guest = GuestMemoryHost::new(BASE, 64);
        assert_eq!(
            read_iovecs(
                &mut guest,
                1,
                BASE,
                platform_limits::IOV_MAX as u32 + 1,
                4
            )
            .unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn control_records_follow_the_callers_alignment() {
        for (pointer_width, expected_span) in [(4u8, 16usize), (8u8, 24usize)] {
            // One SCM_RIGHTS record carrying one fd: header + 4 data bytes,
            // rounded up to the caller's CMSG alignment.
            assert_eq!(
                control_space(pointer_width, SCM_RIGHTS_FD_BYTES).unwrap(),
                expected_span
            );
        }
    }

    #[test]
    fn a_control_chain_decodes_every_record_on_both_widths() {
        for pointer_width in [4u8, 8u8] {
            let layout = cmsg_layout(pointer_width).unwrap();
            let mut guest = GuestMemoryHost::new(BASE, 8192);
            let first_data = [7i32, 9i32];
            let first_len = layout.data + first_data.len() * SCM_RIGHTS_FD_BYTES;
            let first_span = align_up(first_len, layout.align).unwrap();
            let second_data = [1u8, 2, 3];
            let second_len = layout.data + second_data.len();
            let total = first_span + align_up(second_len, layout.align).unwrap();

            let mut buffer = vec![0u8; total];
            guest_ptr::write_native_long(&mut buffer, layout.len, pointer_width, first_len as i64)
                .unwrap();
            guest_ptr::write_u32_field(&mut buffer, layout.level, SOL_SOCKET).unwrap();
            guest_ptr::write_u32_field(&mut buffer, layout.cmsg_type, SCM_RIGHTS).unwrap();
            for (index, fd) in first_data.iter().enumerate() {
                let at = layout.data + index * SCM_RIGHTS_FD_BYTES;
                buffer[at..at + 4].copy_from_slice(&fd.to_le_bytes());
            }
            guest_ptr::write_native_long(
                &mut buffer,
                first_span + layout.len,
                pointer_width,
                second_len as i64,
            )
            .unwrap();
            guest_ptr::write_u32_field(&mut buffer, first_span + layout.level, 41).unwrap();
            guest_ptr::write_u32_field(&mut buffer, first_span + layout.cmsg_type, 42).unwrap();
            buffer[first_span + layout.data..first_span + layout.data + 3]
                .copy_from_slice(&second_data);
            guest.poke(BASE, &buffer);

            let records =
                read_control(&mut guest, 1, BASE, total as u32, pointer_width).unwrap();
            assert_eq!(records.len(), 2);
            assert_eq!(records[0].level, SOL_SOCKET);
            assert_eq!(records[0].cmsg_type, SCM_RIGHTS);
            assert_eq!(records[0].data.len(), 8);
            assert_eq!(records[1].level, 41);
            assert_eq!(records[1].cmsg_type, 42);
            assert_eq!(records[1].data, vec![1, 2, 3]);
        }
    }

    #[test]
    fn a_control_length_above_the_operations_limit_is_rejected() {
        // `msg_controllen` is a caller-chosen u32. Without an explicit ceiling
        // the only thing standing between a 4 GiB claim and a 4 GiB kernel
        // allocation is whether that allocation happens to fail — which makes
        // the errno depend on unrelated memory pressure. Bound it by the
        // operation.
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        assert_eq!(
            read_control(
                &mut guest,
                1,
                BASE,
                platform_limits::SOCKET_CONTROL_MAX_BYTES as u32 + 1,
                4,
            )
            .unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn a_partial_scm_rights_payload_is_refused() {
        // Three bytes cannot be a descriptor. Accepting it would install one
        // built from a truncated value.
        let pointer_width = 4u8;
        let layout = cmsg_layout(pointer_width).unwrap();
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let record_len = layout.data + 3;
        let span = align_up(record_len, layout.align).unwrap();
        let mut buffer = vec![0u8; span];
        guest_ptr::write_native_long(&mut buffer, layout.len, pointer_width, record_len as i64)
            .unwrap();
        guest_ptr::write_u32_field(&mut buffer, layout.level, SOL_SOCKET).unwrap();
        guest_ptr::write_u32_field(&mut buffer, layout.cmsg_type, SCM_RIGHTS).unwrap();
        guest.poke(BASE, &buffer);
        assert_eq!(
            read_control(&mut guest, 1, BASE, span as u32, pointer_width).unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn a_cmsg_len_past_the_buffer_is_refused() {
        let pointer_width = 8u8;
        let layout = cmsg_layout(pointer_width).unwrap();
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let mut buffer = vec![0u8; layout.header];
        guest_ptr::write_native_long(&mut buffer, layout.len, pointer_width, 4096).unwrap();
        guest.poke(BASE, &buffer);
        assert_eq!(
            read_control(&mut guest, 1, BASE, layout.header as u32, pointer_width).unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn a_cmsg_len_below_the_header_is_refused() {
        let pointer_width = 4u8;
        let layout = cmsg_layout(pointer_width).unwrap();
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let mut buffer = vec![0u8; layout.header];
        guest_ptr::write_native_long(&mut buffer, layout.len, pointer_width, 1).unwrap();
        guest.poke(BASE, &buffer);
        assert_eq!(
            read_control(&mut guest, 1, BASE, layout.header as u32, pointer_width).unwrap_err(),
            Errno::EINVAL
        );
    }

    #[test]
    fn fd_capacity_uses_the_callers_header_size() {
        // 32 bytes holds five fds after a 12-byte wasm32 header, but only
        // four after a 16-byte wasm64 one. Crediting a wasm64 receiver with
        // the wasm32 count would install a descriptor it could never see.
        assert_eq!(control_fd_capacity(4, 32).unwrap(), 5);
        assert_eq!(control_fd_capacity(8, 32).unwrap(), 4);
        // Too small for a header plus one descriptor at all.
        assert_eq!(control_fd_capacity(4, 12).unwrap(), 0);
        assert_eq!(control_fd_capacity(8, 16).unwrap(), 0);
    }

    #[test]
    fn a_written_scm_rights_record_reads_back_as_itself() {
        for pointer_width in [4u8, 8u8] {
            let mut guest = GuestMemoryHost::new(BASE, 4096);
            let fds = [11i32, 12, 13];
            let capacity = control_space(pointer_width, fds.len() * SCM_RIGHTS_FD_BYTES).unwrap();
            let published = write_scm_rights(
                &mut guest,
                1,
                BASE,
                capacity as u32,
                pointer_width,
                &fds,
            )
            .unwrap();
            assert_eq!(published as usize, capacity);
            let records =
                read_control(&mut guest, 1, BASE, published, pointer_width).unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].level, SOL_SOCKET);
            assert_eq!(records[0].cmsg_type, SCM_RIGHTS);
            let decoded: Vec<i32> = records[0]
                .data
                .chunks_exact(4)
                .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            assert_eq!(decoded, fds);
        }
    }

    #[test]
    fn control_decode_admission_refusal_releases_partial_records_and_retries() {
        for width in [4u8, 8] {
            let span = control_space(width, SCM_RIGHTS_FD_BYTES).unwrap();
            let total = span * 2;
            let mut guest = GuestMemoryHost::new(BASE, 4096);
            write_scm_rights(&mut guest, 1, BASE, span as u32, width, &[3]).unwrap();
            write_scm_rights(&mut guest, 1, BASE + span as u64, span as u32, width, &[4]).unwrap();
            let original = guest.peek(BASE, total).to_vec();
            let baseline = crate::io_buffer::IO_MEMORY.usage().0;
            let snapshot = total * 2;
            let records = 8 * core::mem::size_of::<NativeCmsg>();
            for allowance in [0, snapshot, snapshot + records, snapshot + records + 8] {
                let _limit = crate::io_buffer::test_budget(baseline + allowance);
                assert!(matches!(read_control(&mut guest, 1, BASE, total as u32, width), Err(Errno::ENOMEM)));
                assert_eq!(guest.peek(BASE, total), original.as_slice());
                assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
            }
            let decoded = read_control(&mut guest, 1, BASE, total as u32, width).unwrap();
            assert_eq!(decoded.len(), 2);
            assert_eq!(decoded[0].data, 3i32.to_le_bytes());
            assert_eq!(decoded[1].data, 4i32.to_le_bytes());
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline + records + 16);
            drop(decoded);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
    }

    #[test]
    fn gather_uses_only_the_admitted_destination_and_releases_it_on_guest_fault() {
        let mut guest = GuestMemoryHost::new(BASE, 2048);
        guest.poke(BASE, &[1; 512]);
        guest.poke(BASE + 512, &[2; 512]);
        let mut entries = [NativeIovec { base: BASE, len: 512 }, NativeIovec { base: BASE + 512, len: 512 }];
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let _limit = crate::io_buffer::test_budget(baseline + 2048);
        let data = gather(&mut guest, 1, &entries).unwrap();
        assert_eq!(&data[..512], &[1; 512]);
        assert_eq!(&data[512..], &[2; 512]);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline + 2048);
        drop(data);
        entries[1].base = BASE + 2048;
        assert!(matches!(gather(&mut guest, 1, &entries), Err(Errno::EFAULT)));
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn streamed_control_output_crosses_chunk_boundaries_at_a_full_io_allowance() {
        for width in [4u8, 8] {
            let fds: Vec<i32> = (0..2051).collect();
            let span = control_space(width, fds.len() * SCM_RIGHTS_FD_BYTES).unwrap();
            let mut guest = GuestMemoryHost::new(BASE, span + 32);
            guest.memory.fill(0x55);
            {
                let baseline = crate::io_buffer::IO_MEMORY.usage().0;
                let _limit = crate::io_buffer::test_budget(baseline);
                assert_eq!(write_scm_rights(&mut guest, 1, BASE, (span + 32) as u32, width, &fds), Ok(span as u32));
                assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
            }
            let decoded = read_control(&mut guest, 1, BASE, span as u32, width).unwrap();
            assert_eq!(decoded.len(), 1);
            for (index, encoded) in decoded[0].data.chunks_exact(4).enumerate() {
                assert_eq!(encoded, (index as i32).to_le_bytes());
            }
            let record_len = cmsg_layout(width).unwrap().data + fds.len() * SCM_RIGHTS_FD_BYTES;
            assert!(guest.peek(BASE + record_len as u64, span - record_len).iter().all(|byte| *byte == 0));
            assert_eq!(guest.peek(BASE + span as u64, 32), &[0x55; 32]);
        }
    }

    #[test]
    fn received_rights_copyout_and_header_rollback_preserve_existing_process_locks() {
        use crate::lock::{AdvisoryLockType, LockOwner, LockRange};
        use crate::syscalls;
        use wasm_posix_shared::fd_flags::FD_CLOEXEC;
        for width in [4u8, 8] {
            for failure in 0..5 {
                let mut guest = GuestMemoryHost::new(BASE, 8192);
                let mut proc = crate::process::Process::new(81_100 + failure);
                let mut locks = crate::lock::AdvisoryLockManager::new();
                let original = syscalls::sys_memfd_create(&mut proc, b"copyout-owner", 0).unwrap();
                let original_ofd = proc.fd_table.get(original).unwrap().ofd_ref.0;
                let description = proc.ofd_table.get(original_ofd).unwrap();
                let ofd_id = description.ofd_id;
                let shared_refs = description.shared_state_ref_count();
                let mut lock = wasm_posix_shared::WasmFlock {
                    l_type: wasm_posix_shared::lock_type::F_WRLCK as i16,
                    l_whence: wasm_posix_shared::seek::SEEK_SET as i16, _pad1: 0,
                    l_start: 0, l_len: 0, l_pid: 0, _pad2: 0,
                };
                syscalls::sys_fcntl_lock(&mut proc, &mut locks, original,
                    wasm_posix_shared::fcntl_cmd::F_SETLK, &mut lock, &mut guest).unwrap();
                let file_id = proc.ofd_table.get(original_ofd).unwrap().file_id.unwrap();
                let range = LockRange::normalize(0, 0).unwrap();
                let contender = LockOwner::Process(proc.pid + 1);
                let conflict = locks.get_blocking_lock(file_id, contender, AdvisoryLockType::Write, range);
                assert!(conflict.is_some());
                let mut batch = crate::pipe::AncillaryFds::try_with_capacity(1).unwrap();
                let mut entry = syscalls::snapshot_scm_rights_fd(&proc, original).unwrap();
                entry.retain_reference().unwrap();
                batch.push(entry);
                let descriptors = proc.fd_table.iter().count();
                let ofds = proc.ofd_table.iter().count();
                let capacity = control_space(width, SCM_RIGHTS_FD_BYTES).unwrap() as u32;
                let addr = match failure { 1 => BASE + 8192, 3 => 0, _ => BASE };
                let held = crate::io_buffer::IO_MEMORY.usage().0;
                let _limit = (failure == 4).then(|| crate::io_buffer::test_budget(held));
                let result = syscalls::publish_scm_rights(&mut proc, &mut locks, &mut guest, batch,
                    ScmRightsOutput { addr, capacity, pointer_width: width, fd_flags: FD_CLOEXEC });
                if failure == 1 {
                    assert!(matches!(result, Err(Errno::EFAULT)));
                } else {
                    let publication = result.unwrap();
                    assert_eq!(publication.truncated, failure >= 3);
                    assert_eq!(publication.descriptors.len(), if failure >= 3 { 0 } else { 1 });
                    if failure < 3 {
                        assert_eq!(publication.control_len, capacity);
                        let received = publication.descriptors[0];
                        assert_eq!(proc.fd_table.get(received).unwrap().fd_flags & FD_CLOEXEC, FD_CLOEXEC);
                    } else {
                        assert_eq!(publication.control_len, 0);
                    }
                    if failure == 2 {
                        assert_eq!(write_msghdr_results(&mut guest, proc.pid as i32, BASE + 8192,
                            width, None, publication.control_len, 0), Err(Errno::EFAULT));
                    }
                    syscalls::rollback_scm_rights_fds(&mut proc, &mut locks, &mut guest, publication.descriptors);
                }
                assert_eq!(proc.fd_table.iter().count(), descriptors);
                assert_eq!(proc.ofd_table.iter().count(), ofds);
                assert_eq!(proc.ofd_table.reserved_count(), 0);
                assert_eq!(proc.ofd_table.get(original_ofd).unwrap().shared_state_ref_count(), shared_refs);
                assert!(!crate::ofd::has_in_flight_ofd(ofd_id));
                assert_eq!(locks.get_blocking_lock(file_id, contender, AdvisoryLockType::Write, range), conflict);
                syscalls::sys_close_with_locks(&mut proc, &mut locks, &mut guest, original).unwrap();
                assert!(locks.is_empty());
            }
        }
    }

    #[test]
    fn msghdr_results_touch_only_the_kernel_owned_fields() {
        let pointer_width = 4u8;
        let layout = msghdr_layout(pointer_width).unwrap();
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let header = NativeMsghdr {
            name_addr: BASE + 0x100,
            name_len: 128,
            iov_addr: BASE + 0x200,
            iov_count: 2,
            control_addr: BASE + 0x300,
            control_len: 64,
            flags: 0,
        };
        write_msghdr(&mut guest, BASE, pointer_width, header);
        write_msghdr_results(&mut guest, 1, BASE, pointer_width, Some(16), 32, 8).unwrap();
        let after = read_msghdr(&mut guest, 1, BASE, pointer_width).unwrap();
        assert_eq!(after.name_len, 16);
        assert_eq!(after.control_len, 32);
        assert_eq!(after.flags, 8);
        // The caller's own fields survive untouched.
        assert_eq!(after.name_addr, header.name_addr);
        assert_eq!(after.iov_addr, header.iov_addr);
        assert_eq!(after.iov_count, header.iov_count);
        assert_eq!(after.control_addr, header.control_addr);
        let _ = layout;
    }

    #[test]
    fn an_absent_msg_name_leaves_msg_namelen_alone() {
        // POSIX makes msg_namelen value-result on PRESENCE. A caller that
        // passed no address keeps whatever stale length it had.
        let pointer_width = 8u8;
        let mut guest = GuestMemoryHost::new(BASE, 4096);
        let header = NativeMsghdr {
            name_addr: 0,
            name_len: 99,
            iov_addr: BASE + 0x200,
            iov_count: 1,
            control_addr: 0,
            control_len: 0,
            flags: 0,
        };
        write_msghdr(&mut guest, BASE, pointer_width, header);
        write_msghdr_results(&mut guest, 1, BASE, pointer_width, None, 0, 0).unwrap();
        assert_eq!(
            read_msghdr(&mut guest, 1, BASE, pointer_width).unwrap().name_len,
            99
        );
    }
}
