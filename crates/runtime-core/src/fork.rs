//! Binary serialization/deserialization of Process state for fork.
//!
//! The binary format is little-endian and consists of:
//! - Header (12 bytes): magic, version, total_size
//! - Identity, complete credentials, secure-exec state, process group/session,
//!   umask, nice value, and session-leader state
//! - Signal state (variable): blocked mask + non-default handlers
//! - FD table (variable): max_fds, then each open fd entry
//! - OFD table (variable): each open file description
//! - Environment (variable): env var strings
//! - CWD (variable): current working directory bytes
//! - Rlimits (256 bytes): 16 pairs of u64
//! - Terminal: flags, control chars, window size, session and foreground pgrp
//! - Program break (4 bytes): current brk value
//! - Memory layout metadata (20 bytes): initial brk, max addr, brk limit,
//!   mmap base, reserved prefix
//! - Mmap mappings

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::vec::Vec;
use core::mem::size_of;
use wasm_posix_shared::Errno;
#[cfg(test)]
use wasm_posix_shared::fd_flags::FD_CLOEXEC;
use wasm_posix_shared::fd_flags::FD_CLOFORK;

use crate::credentials::{Credentials, NGROUPS_MAX};
use crate::fd::{FdEntry, FdTable, OpenFileDescRef};
use crate::io_buffer::IoBuffer;
use crate::lock::{FileId, KernelFileKind, OfdId};
use crate::memory::{MappedRegion, MemoryLayoutMetadata, MemoryManager};
use crate::ofd::{FileType, InheritedOfdRefs, OfdTable, OpenFileDesc, SharedOfdState};
use crate::process::{Process, ProcessState};
use crate::signal::{PerThreadSignalState, RtSigEntry, SignalAction, SignalHandler, SignalState};
use crate::socket::SocketTable;
use crate::terminal::{NCCS, TerminalState, WinSize};

const FORK_MAGIC: u32 = 0x464F524B; // "FORK"
#[cfg(test)]
const EXEC_MAGIC: u32 = 0x45584543; // "EXEC"
// This header version is also shared by the cfg(test) exec-state fixture.
// v15 preserves complete credentials plus the kernel-owned secure-exec marker.
// v16 carries each socket's SO_PEERCRED peer credentials and, then, the
// process's epoll instances. v17 adds the process's registered pointer
// width: a forked child runs on a copy of its parent's address space, so it
// inherits that address space's data model rather than having the host
// register it again. It no longer carries epoll instances: they are owned by
// the epoll open file description in `descriptor_backing::with_epolls`, so a
// fork child's inherited epoll descriptor reaches the parent's live instance
// (Linux semantics) instead of a copy. The state is produced and consumed by
// one kernel build, so the version guards against a mismatched kernel, not
// a persisted format.
// v18 also preserves the selected source of connected wildcard IPv4 UDP.
// v20 carries each card0 open file's DRM_CLIENT_CAP_UNIVERSAL_PLANES and
// DRM magic token, drops its framebuffer id counter (framebuffer ids are
// device-wide) and its framebuffers (the child shares the parent's table),
// and carries each AF_NETLINK socket's port id and groups.
// Production fork serialization still clears and omits pending directed
// signals; the exec-state fixture preserves them for replacement tests.
// v19 retains the KMS cursor BO across exec; fork children own no cursor.
// v21 combines the graphics state above with the image executable
// (`Process::exe`) inherited as an OFD; both branches independently used v20.
// v22 carries each socket's machine-wide endpoint identity and the identity
// plus owner of an AF_UNIX datagram association, so a child inherits a peer in
// another process as that exact endpoint instead of re-reading `peer_idx` as a
// slot in its own socket table, and an `exec` round trip does not silently
// re-identify a socket its peers are already associated with.
const FORK_VERSION: u32 = 23;

// Bounds for deserialization to prevent OOM from malformed buffers.
const MAX_FDS: u32 = 65536;
const MAX_OFDS: u32 = 65536;
const MAX_ENV_VARS: u32 = 65536;
const MAX_ARGV: u32 = 65536;
const MAX_PATH_LEN: usize = 1048576; // 1 MiB
const MAX_STRING_LEN: usize = 1048576; // 1 MiB
const MAX_SOCKET_SLOTS: usize = 65536;
const MAX_SOCKET_OPTIONS: usize = 4096;
const MAX_SOCKET_STRING_LEN: usize = 256;
const MAX_IPV4_MULTICAST_MEMBERSHIPS: usize = 4096;
const MAX_IPV4_MULTICAST_SOURCES: usize = 4096;
const MAX_DIRECTED_SIGNAL_QUEUE: u32 = 65536;
#[cfg(test)]
const INITIAL_EXEC_STATE_BUFFER_LEN: usize = 64 * 1024;
#[cfg(test)]
const MAX_EXEC_STATE_BUFFER_LEN: usize = 4 * 1024 * 1024;

// ── Writer helper ───────────────────────────────────────────────────────────

struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
    output_full: bool,
}

impl<'a> Writer<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        Writer { buf, pos: 0, output_full: false }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn require(&mut self, length: usize) -> Result<(), Errno> {
        if self.remaining() < length {
            self.output_full = true;
            return Err(Errno::ENOMEM);
        }
        Ok(())
    }

    fn write_u8(&mut self, v: u8) -> Result<(), Errno> {
        self.require(1)?;
        self.buf[self.pos] = v;
        self.pos += 1;
        Ok(())
    }

    fn write_i32(&mut self, v: i32) -> Result<(), Errno> {
        self.require(4)?;
        self.buf[self.pos..self.pos + 4].copy_from_slice(&v.to_le_bytes());
        self.pos += 4;
        Ok(())
    }

    fn write_u16(&mut self, v: u16) -> Result<(), Errno> {
        self.require(2)?;
        self.buf[self.pos..self.pos + 2].copy_from_slice(&v.to_le_bytes());
        self.pos += 2;
        Ok(())
    }

    fn write_u32(&mut self, v: u32) -> Result<(), Errno> {
        self.require(4)?;
        self.buf[self.pos..self.pos + 4].copy_from_slice(&v.to_le_bytes());
        self.pos += 4;
        Ok(())
    }

    fn write_u64(&mut self, v: u64) -> Result<(), Errno> {
        self.require(8)?;
        self.buf[self.pos..self.pos + 8].copy_from_slice(&v.to_le_bytes());
        self.pos += 8;
        Ok(())
    }

    fn write_i64(&mut self, v: i64) -> Result<(), Errno> {
        self.require(8)?;
        self.buf[self.pos..self.pos + 8].copy_from_slice(&v.to_le_bytes());
        self.pos += 8;
        Ok(())
    }

    fn write_bytes(&mut self, data: &[u8]) -> Result<(), Errno> {
        self.require(data.len())?;
        self.buf[self.pos..self.pos + data.len()].copy_from_slice(data);
        self.pos += data.len();
        Ok(())
    }

    /// Patch a u32 value at a previously written offset.
    fn patch_u32(&mut self, offset: usize, v: u32) {
        self.buf[offset..offset + 4].copy_from_slice(&v.to_le_bytes());
    }
}

// ── Reader helper ───────────────────────────────────────────────────────────

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self) -> Result<u8, Errno> {
        if self.remaining() < 1 {
            return Err(Errno::EINVAL);
        }
        let v = self.buf[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_i32(&mut self) -> Result<i32, Errno> {
        if self.remaining() < 4 {
            return Err(Errno::EINVAL);
        }
        let v = i32::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    fn read_u16(&mut self) -> Result<u16, Errno> {
        if self.remaining() < 2 {
            return Err(Errno::EINVAL);
        }
        let v = u16::from_le_bytes([self.buf[self.pos], self.buf[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }

    fn read_u32(&mut self) -> Result<u32, Errno> {
        if self.remaining() < 4 {
            return Err(Errno::EINVAL);
        }
        let v = u32::from_le_bytes([
            self.buf[self.pos],
            self.buf[self.pos + 1],
            self.buf[self.pos + 2],
            self.buf[self.pos + 3],
        ]);
        self.pos += 4;
        Ok(v)
    }

    fn read_u64(&mut self) -> Result<u64, Errno> {
        if self.remaining() < 8 {
            return Err(Errno::EINVAL);
        }
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(u64::from_le_bytes(bytes))
    }

    fn read_i64(&mut self) -> Result<i64, Errno> {
        if self.remaining() < 8 {
            return Err(Errno::EINVAL);
        }
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.buf[self.pos..self.pos + 8]);
        self.pos += 8;
        Ok(i64::from_le_bytes(bytes))
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], Errno> {
        if self.remaining() < len {
            return Err(Errno::EINVAL);
        }
        let data = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(data)
    }

    /// Read bytes with an upper bound check to prevent OOM from malformed data.
    fn read_bounded_bytes(&mut self, len: usize, max: usize) -> Result<&'a [u8], Errno> {
        if len > max {
            return Err(Errno::EINVAL);
        }
        self.read_bytes(len)
    }
}

fn write_directed_signal_state(
    w: &mut Writer<'_>,
    state: &PerThreadSignalState,
) -> Result<(), Errno> {
    w.write_u64(state.pending)?;
    let count = u32::try_from(state.rt_queue.len()).map_err(|_| Errno::E2BIG)?;
    if count > MAX_DIRECTED_SIGNAL_QUEUE {
        return Err(Errno::E2BIG);
    }
    w.write_u32(count)?;
    for entry in &state.rt_queue {
        w.write_u32(entry.signum)?;
        w.write_u64(entry.si_value_bits)?;
        w.write_i32(entry.si_code)?;
        w.write_u32(entry.sender_pid)?;
        w.write_u32(entry.sender_uid)?;
        w.write_i32(entry.timer_id.map(|id| id as i32).unwrap_or(-1))?;
    }
    Ok(())
}

fn read_directed_signal_state(r: &mut Reader<'_>) -> Result<PerThreadSignalState, Errno> {
    let pending = r.read_u64()?;
    let count = r.read_u32()?;
    if count > MAX_DIRECTED_SIGNAL_QUEUE {
        return Err(Errno::EINVAL);
    }
    let mut state = PerThreadSignalState::new();
    state.pending = pending;
    for _ in 0..count {
        let signum = r.read_u32()?;
        if signum == 0
            || signum >= wasm_posix_shared::signal::NSIG
            || pending & crate::signal::sig_bit(signum) == 0
        {
            return Err(Errno::EINVAL);
        }
        let si_value_bits = r.read_u64()?;
        let si_code = r.read_i32()?;
        let sender_pid = r.read_u32()?;
        let sender_uid = r.read_u32()?;
        let timer_id = match r.read_i32()? {
            -1 => None,
            id if id >= 0 => Some(id as u32),
            _ => return Err(Errno::EINVAL),
        };
        state.rt_queue.push_back(RtSigEntry {
            signum,
            si_value_bits,
            si_code,
            sender_pid,
            sender_uid,
            timer_id,
        });
    }
    Ok(state)
}

#[cfg(test)]
fn discard_serialized_exec_timer_notifications(state: &mut PerThreadSignalState) {
    let timer_signums: Vec<u32> = state
        .rt_queue
        .iter()
        .filter(|entry| entry.timer_id.is_some())
        .map(|entry| entry.signum)
        .collect();
    state.rt_queue.retain(|entry| entry.timer_id.is_none());
    for signum in timer_signums {
        if !state.rt_queue.iter().any(|entry| entry.signum == signum) {
            state.pending &= !crate::signal::sig_bit(signum);
        }
    }
}

fn write_bounded_len(w: &mut Writer<'_>, len: usize, max: usize) -> Result<(), Errno> {
    if len > max || len > u32::MAX as usize {
        return Err(Errno::EINVAL);
    }
    w.write_u32(len as u32)
}

fn read_bounded_count(r: &mut Reader<'_>, max: usize) -> Result<usize, Errno> {
    let count = r.read_u32()? as usize;
    if count > max {
        return Err(Errno::EINVAL);
    }
    Ok(count)
}

/// Write the kernel-owned facts that belong to the process image: its
/// credentials, its secure-startup marker, and the pointer width of its
/// address space.
///
/// `pointer_width` rides here because `fork` must hand the child the parent's
/// width -- a child inherits the address space, so it inherits the data model
/// -- and because the exec record carries process state across the image
/// transport that `exec` performs. Omitting it would leave a forked wasm64
/// child silently reading wasm32 structure layouts.
fn write_credentials_and_image_facts(w: &mut Writer<'_>, proc: &Process) -> Result<(), Errno> {
    let credentials = proc.credentials();
    if credentials.supplementary_groups.len() > NGROUPS_MAX {
        return Err(Errno::EINVAL);
    }
    w.write_u32(credentials.ruid)?;
    w.write_u32(credentials.euid)?;
    w.write_u32(credentials.suid)?;
    w.write_u32(credentials.rgid)?;
    w.write_u32(credentials.egid)?;
    w.write_u32(credentials.sgid)?;
    w.write_u32(credentials.supplementary_groups.len() as u32)?;
    for group in &credentials.supplementary_groups {
        w.write_u32(*group)?;
    }
    w.write_u32(u32::from(proc.secure_exec))?;
    w.write_u32(u32::from(proc.pointer_width))
}

fn read_credentials_and_image_facts(r: &mut Reader<'_>) -> Result<(Credentials, bool, u8), Errno> {
    let ruid = r.read_u32()?;
    let euid = r.read_u32()?;
    let suid = r.read_u32()?;
    let rgid = r.read_u32()?;
    let egid = r.read_u32()?;
    let sgid = r.read_u32()?;
    let group_count = r.read_u32()? as usize;
    if group_count > NGROUPS_MAX {
        return Err(Errno::EINVAL);
    }
    let group_bytes = group_count
        .checked_mul(size_of::<u32>())
        .ok_or(Errno::EINVAL)?;
    let remaining_required = group_bytes
        .checked_add(2 * size_of::<u32>())
        .ok_or(Errno::EINVAL)?;
    if r.remaining() < remaining_required {
        return Err(Errno::EINVAL);
    }
    let mut groups = [0u32; NGROUPS_MAX];
    for group in &mut groups[..group_count] {
        *group = r.read_u32()?;
    }
    let supplementary_groups = crate::credentials::SupplementaryGroups::copy_from(&groups[..group_count])?;
    let secure_exec = match r.read_u32()? {
        0 => false,
        1 => true,
        _ => return Err(Errno::EINVAL),
    };
    // Only the two data models this kernel serves are representable. A record
    // claiming any other width is malformed, not a width to be guessed at.
    let pointer_width = match r.read_u32()? {
        4 => 4u8,
        8 => 8u8,
        _ => return Err(Errno::EINVAL),
    };
    Ok((
        Credentials {
            ruid,
            euid,
            suid,
            rgid,
            egid,
            sgid,
            supplementary_groups,
        },
        secure_exec,
        pointer_width,
    ))
}

fn read_ipv4_addr(r: &mut Reader<'_>) -> Result<[u8; 4], Errno> {
    let mut addr = [0u8; 4];
    addr.copy_from_slice(r.read_bytes(4)?);
    Ok(addr)
}

fn write_ipv4_source_list(w: &mut Writer<'_>, sources: &[[u8; 4]]) -> Result<(), Errno> {
    write_bounded_len(w, sources.len(), MAX_IPV4_MULTICAST_SOURCES)?;
    for source in sources {
        w.write_bytes(source)?;
    }
    Ok(())
}

fn read_ipv4_source_list(r: &mut Reader<'_>) -> Result<crate::IoBuffer<[u8; 4]>, Errno> {
    let count = read_bounded_count(r, MAX_IPV4_MULTICAST_SOURCES)?;
    let encoded_len = count.checked_mul(4).ok_or(Errno::EINVAL)?;
    if r.remaining() < encoded_len {
        return Err(Errno::EINVAL);
    }
    let mut sources = crate::IoBuffer::try_with_capacity(count)?;
    for _ in 0..count {
        sources.push(read_ipv4_addr(r)?);
    }
    Ok(sources)
}

/// Write socket fields that are durable across fork but were added after the
/// original v4 socket block. Consume-once queues remain intentionally absent.
fn write_durable_socket_state(
    w: &mut Writer<'_>,
    sock: &crate::socket::SocketInfo,
) -> Result<(), Errno> {
    w.write_bytes(&sock.bind_addr6)?;
    w.write_bytes(&sock.peer_addr6)?;
    w.write_i32(sock.linger_onoff)?;
    w.write_i32(sock.linger_seconds)?;
    w.write_u64(sock.recv_timeout_us)?;
    w.write_u64(sock.send_timeout_us)?;

    match &sock.bind_device {
        Some(device) => {
            write_bounded_len(w, device.len(), MAX_SOCKET_STRING_LEN)?;
            w.write_bytes(device)?;
        }
        None => w.write_u32(u32::MAX)?,
    }

    write_bounded_len(w, sock.tcp_congestion.len(), MAX_SOCKET_STRING_LEN)?;
    w.write_bytes(&sock.tcp_congestion)?;

    write_bounded_len(
        w,
        sock.ipv4_multicast_memberships.len(),
        MAX_IPV4_MULTICAST_MEMBERSHIPS,
    )?;
    for membership in &sock.ipv4_multicast_memberships {
        w.write_bytes(&membership.group)?;
        w.write_bytes(&membership.interface_addr)?;
        w.write_u32(u32::from(membership.any_source))?;
        write_ipv4_source_list(w, &membership.blocked_sources)?;
        write_ipv4_source_list(w, &membership.included_sources)?;
    }

    // SO_PEERCRED belongs to the socket, not the process holding it: an
    // inherited connection still reports the peer it was made with.
    match sock.peer_cred {
        Some(cred) => {
            w.write_u32(1)?;
            w.write_u32(cred.pid)?;
            w.write_u32(cred.uid)?;
            w.write_u32(cred.gid)?;
        }
        None => w.write_u32(0)?,
    }
    // A selected source is nonzero; zero encodes no UDP association source.
    w.write_u32(sock.udp_source_addr.map(u32::from_be_bytes).unwrap_or(0))?;
    // The owner of an AF_UNIX datagram association. `u32::MAX` encodes "my own
    // process", which keeps a same-process association pointing at the child's
    // copied table rather than at the parent's socket.
    w.write_u32(sock.peer_owner_pid.unwrap_or(u32::MAX))?;
    // This socket's own identity, and the identity of the peer an AF_UNIX
    // datagram association names. Both must survive the round trip: peers hold
    // the former, and the latter is what refuses a different socket that later
    // occupies the peer's slot. Zero encodes "no association recorded".
    w.write_u64(sock.endpoint_id)?;
    w.write_u64(sock.peer_endpoint_id)?;
    Ok(())
}

fn read_durable_socket_state(
    r: &mut Reader<'_>,
    sock: &mut crate::socket::SocketInfo,
) -> Result<(), Errno> {
    sock.bind_addr6.copy_from_slice(r.read_bytes(16)?);
    sock.peer_addr6.copy_from_slice(r.read_bytes(16)?);
    sock.linger_onoff = r.read_i32()?;
    sock.linger_seconds = r.read_i32()?;
    sock.recv_timeout_us = r.read_u64()?;
    sock.send_timeout_us = r.read_u64()?;

    let bind_device_len = r.read_u32()?;
    sock.bind_device = if bind_device_len == u32::MAX {
        None
    } else {
        Some(crate::IoBuffer::copy_from(r.read_bounded_bytes(bind_device_len as usize, MAX_SOCKET_STRING_LEN)?)?)
    };

    let congestion_len = read_bounded_count(r, MAX_SOCKET_STRING_LEN)?;
    sock.tcp_congestion = crate::IoBuffer::copy_from(r.read_bounded_bytes(congestion_len, MAX_SOCKET_STRING_LEN)?)?;

    let membership_count = read_bounded_count(r, MAX_IPV4_MULTICAST_MEMBERSHIPS)?;
    // Each membership has at least 20 encoded bytes before any source entries.
    let minimum_len = membership_count.checked_mul(20).ok_or(Errno::EINVAL)?;
    if r.remaining() < minimum_len {
        return Err(Errno::EINVAL);
    }
    let mut memberships = crate::IoBuffer::try_with_capacity(membership_count)?;
    for _ in 0..membership_count {
        let group = read_ipv4_addr(r)?;
        let interface_addr = read_ipv4_addr(r)?;
        let any_source = match r.read_u32()? {
            0 => false,
            1 => true,
            _ => return Err(Errno::EINVAL),
        };
        let blocked_sources = read_ipv4_source_list(r)?;
        let included_sources = read_ipv4_source_list(r)?;
        memberships.push(crate::socket::Ipv4MulticastMembership {
            group,
            interface_addr,
            any_source,
            blocked_sources,
            included_sources,
        });
    }
    sock.ipv4_multicast_memberships = memberships;

    sock.peer_cred = match r.read_u32()? {
        0 => None,
        1 => Some(crate::socket::PeerCred {
            pid: r.read_u32()?,
            uid: r.read_u32()?,
            gid: r.read_u32()?,
        }),
        _ => return Err(Errno::EINVAL),
    };
    let source = r.read_u32()?;
    sock.udp_source_addr = if source == 0 { None } else { Some(source.to_be_bytes()) };
    let peer_owner_pid = r.read_u32()?;
    sock.peer_owner_pid = (peer_owner_pid != u32::MAX).then_some(peer_owner_pid);
    sock.endpoint_id = r.read_u64()?;
    sock.peer_endpoint_id = r.read_u64()?;
    Ok(())
}

// ── FileType encoding ───────────────────────────────────────────────────────

fn file_type_to_u32(ft: FileType) -> u32 {
    match ft {
        FileType::Regular => 0,
        FileType::Directory => 1,
        FileType::Pipe => 2,
        FileType::CharDevice => 3,
        FileType::Socket => 4,
        FileType::EventFd => 5,
        FileType::Epoll => 6,
        FileType::TimerFd => 7,
        FileType::SignalFd => 8,
        FileType::MemFd => 9,
        FileType::PtyMaster => 10,
        FileType::PtySlave => 11,
        FileType::PcmPlayback => 12,
    }
}

fn u32_to_file_type(v: u32) -> Result<FileType, Errno> {
    match v {
        0 => Ok(FileType::Regular),
        1 => Ok(FileType::Directory),
        2 => Ok(FileType::Pipe),
        3 => Ok(FileType::CharDevice),
        4 => Ok(FileType::Socket),
        5 => Ok(FileType::EventFd),
        6 => Ok(FileType::Epoll),
        7 => Ok(FileType::TimerFd),
        8 => Ok(FileType::SignalFd),
        9 => Ok(FileType::MemFd),
        10 => Ok(FileType::PtyMaster),
        11 => Ok(FileType::PtySlave),
        12 => Ok(FileType::PcmPlayback),
        _ => Err(Errno::EINVAL),
    }
}

// ── Advisory-lock identity encoding ───────────────────────────────────────

// Keep the optional FileId representation compact and explicit. These tags
// were introduced in FORK_VERSION 12 and must not be reinterpreted in place.
const FILE_ID_NONE: u8 = 0;
const FILE_ID_HOST: u8 = 1;
const FILE_ID_KERNEL_MEMFD: u8 = 2;
const FILE_ID_KERNEL_SYNTHETIC_REGULAR: u8 = 3;
const FILE_ID_KERNEL_PROCFS_REGULAR: u8 = 4;
const FILE_ID_KERNEL_SYSFS_REGULAR: u8 = 5;

fn write_file_id(w: &mut Writer<'_>, file_id: Option<FileId>) -> Result<(), Errno> {
    match file_id {
        None => w.write_u8(FILE_ID_NONE),
        Some(FileId::Host { dev, ino }) => {
            w.write_u8(FILE_ID_HOST)?;
            w.write_u64(dev)?;
            w.write_u64(ino)
        }
        Some(FileId::Kernel {
            kind: KernelFileKind::MemFd,
            object_id,
        }) => {
            w.write_u8(FILE_ID_KERNEL_MEMFD)?;
            w.write_u64(object_id)
        }
        Some(FileId::Kernel {
            kind: KernelFileKind::SyntheticRegular,
            object_id,
        }) => {
            w.write_u8(FILE_ID_KERNEL_SYNTHETIC_REGULAR)?;
            w.write_u64(object_id)
        }
        Some(FileId::Kernel {
            kind: KernelFileKind::ProcFsRegular,
            object_id,
        }) => {
            w.write_u8(FILE_ID_KERNEL_PROCFS_REGULAR)?;
            w.write_u64(object_id)
        }
        Some(FileId::Kernel {
            kind: KernelFileKind::SysFsRegular,
            object_id,
        }) => {
            w.write_u8(FILE_ID_KERNEL_SYSFS_REGULAR)?;
            w.write_u64(object_id)
        }
    }
}

fn read_file_id(r: &mut Reader<'_>) -> Result<Option<FileId>, Errno> {
    match r.read_u8()? {
        FILE_ID_NONE => Ok(None),
        FILE_ID_HOST => Ok(Some(FileId::Host {
            dev: r.read_u64()?,
            ino: r.read_u64()?,
        })),
        FILE_ID_KERNEL_MEMFD => Ok(Some(FileId::Kernel {
            kind: KernelFileKind::MemFd,
            object_id: r.read_u64()?,
        })),
        FILE_ID_KERNEL_SYNTHETIC_REGULAR => Ok(Some(FileId::Kernel {
            kind: KernelFileKind::SyntheticRegular,
            object_id: r.read_u64()?,
        })),
        FILE_ID_KERNEL_PROCFS_REGULAR => Ok(Some(FileId::Kernel {
            kind: KernelFileKind::ProcFsRegular,
            object_id: r.read_u64()?,
        })),
        FILE_ID_KERNEL_SYSFS_REGULAR => Ok(Some(FileId::Kernel {
            kind: KernelFileKind::SysFsRegular,
            object_id: r.read_u64()?,
        })),
        _ => Err(Errno::EINVAL),
    }
}

// ── DRI sidecar encoding ────────────────────────────────────────────────────
//
// Each OFD carries a one-byte variant tag (`DRI_TAG_*`) plus the bytes
// for the variant's payload. Bo refcount accounting moves entirely into
// the deserialize side: every bo id we restore on a handle or PrimeBo
// state gets an extra `with_registry(|r| r.incref(_))` so the child's
// eventual close-path decrefs are balanced. Framebuffers are not on the
// wire: the relink shares the parent's `SharedKmsFbs`, whose entries hold
// their own bo references.

const DRI_TAG_NONE: u8 = 0;
const DRI_TAG_RENDER_NODE: u8 = 1;
const DRI_TAG_CARD: u8 = 2;
const DRI_TAG_PRIME_BO: u8 = 3;
// sync_file and syncobj fds name reference-counted kernel objects that live
// as long as any description holds them, so the wire carries only the
// object's identity and deserialization shares the live object. Additive
// tags: no earlier stream contains them.
const DRI_TAG_SYNC_FILE: u8 = 4;
const DRI_TAG_SYNCOBJ: u8 = 5;
// A memory-group descriptor: the group's id and the rights, owner and mode
// the descriptor carries. Additive, as above.
const DRI_TAG_MEMGROUP: u8 = 6;

const INPUT_TAG_NONE: u8 = 0;
const INPUT_TAG_SOME: u8 = 1;

const PCM_DIR_PLAYBACK: u8 = 0;
const PCM_DIR_CAPTURE: u8 = 1;

fn write_dri_fd_state(w: &mut Writer<'_>, dri: &crate::ofd::DriFdState) -> Result<(), Errno> {
    let gem = dri.gem.borrow();
    w.write_u32(gem.handles.len() as u32)?;
    for (handle, bo_id) in &gem.handles {
        w.write_u32(*handle)?;
        w.write_u32(*bo_id)?;
    }
    w.write_u32(gem.next_handle)?;
    Ok(())
}

fn write_kms_fd_state(
    w: &mut Writer<'_>,
    kms: &crate::ofd::KmsFdState,
    preserve_master: bool,
) -> Result<(), Errno> {
    // Master is a singleton; only the exec path may preserve it
    // (the wasm image swaps but the process keeps its KMS lease).
    // Fork always writes 0 — the child must SET_MASTER itself.
    w.write_u8(if preserve_master && kms.holds_master {
        1
    } else {
        0
    })?;
    // Retired cursor slot: the cursor plane, and its BO reference, are
    // device state, so no DRM file carries one across fork or exec.
    w.write_u32(0)?;
    // One byte of client caps: bit 0 universal planes, bit 1 atomic.
    w.write_u8(u8::from(kms.universal_planes) | (u8::from(kms.atomic) << 1))?;
    w.write_u32(kms.magic)?;
    w.write_u32(kms.pending_flips.len() as u32)?;
    for flip in &kms.pending_flips {
        w.write_u32(flip.crtc_id)?;
        w.write_u32(flip.fb_id)?;
        w.write_u64(flip.user_data)?;
    }
    Ok(())
}

fn write_dri_state(
    w: &mut Writer<'_>,
    state: Option<&crate::ofd::DriOfdState>,
    preserve_master: bool,
) -> Result<(), Errno> {
    use crate::ofd::DriOfdState;
    match state {
        None => w.write_u8(DRI_TAG_NONE),
        Some(DriOfdState::RenderNode(d)) => {
            w.write_u8(DRI_TAG_RENDER_NODE)?;
            write_dri_fd_state(w, d)
        }
        Some(DriOfdState::Card { dri, kms }) => {
            w.write_u8(DRI_TAG_CARD)?;
            write_dri_fd_state(w, dri)?;
            write_kms_fd_state(w, &kms.borrow(), preserve_master)
        }
        Some(DriOfdState::PrimeBo(p)) => {
            w.write_u8(DRI_TAG_PRIME_BO)?;
            w.write_u32(p.bo_id)?;
            w.write_u64(p.cookie)
        }
        Some(DriOfdState::SyncFile(file)) => {
            w.write_u8(DRI_TAG_SYNC_FILE)?;
            w.write_u64(file.id())
        }
        Some(DriOfdState::Syncobj(obj)) => {
            w.write_u8(DRI_TAG_SYNCOBJ)?;
            w.write_u64(obj.id())
        }
        Some(DriOfdState::MemGroup(descriptor)) => {
            w.write_u8(DRI_TAG_MEMGROUP)?;
            for word in descriptor.fork_record() {
                w.write_u32(word)?;
            }
            Ok(())
        }
    }
}

/// Serialise the evdev sidecar across a fork/exec. The ring contents and
/// dropped latch are captured as a point-in-time snapshot so a standalone
/// deserialize (no live parent to relink from) still reconstructs a usable
/// ring. For a same-machine fork the child's ring is immediately re-shared
/// with the parent's live handle by
/// [`crate::ofd::OfdTable::link_shared_states_from`] — the snapshot is
/// then discarded, exactly as the serialized file offset is. Linux backs
/// a forked `struct file` with one shared `struct evdev_client`, so
/// parent and child observe a single ring.
fn write_input_state(
    w: &mut Writer<'_>,
    state: Option<&crate::ofd::InputFdState>,
) -> Result<(), Errno> {
    let Some(input) = state else {
        return w.write_u8(INPUT_TAG_NONE);
    };
    let ring = input.ring.borrow();
    w.write_u8(INPUT_TAG_SOME)?;
    w.write_u8(input.device)?;
    w.write_u8(ring.dropped as u8)?;
    w.write_u32(ring.event_ring.len() as u32)?;
    for &b in ring.event_ring.iter() {
        w.write_u8(b)?;
    }
    Ok(())
}

/// Reconstruct an independently owned GEM namespace. Fork relinking settles
/// these temporary references before adopting the parent's live namespace.
/// Parse and preflight the entire table before acquiring any BO references.
fn read_dri_fd_state(r: &mut Reader<'_>) -> Result<crate::ofd::DriFdState, Errno> {
    let handle_count = r.read_u32()? as usize;
    if handle_count > 65536 {
        return Err(Errno::EINVAL);
    }
    let mut handles = crate::PreparedMap::new();
    for _ in 0..handle_count {
        let handle = r.read_u32()?;
        let bo_id = r.read_u32()?;
        if handle == 0 || handles.try_insert_io(handle, bo_id)?.is_some() {
            return Err(Errno::EINVAL);
        }
    }
    let next_handle = r.read_u32()?;
    if next_handle == 0 || handles.keys().any(|handle| *handle >= next_handle) { return Err(Errno::EINVAL); }
    Ok(crate::ofd::DriFdState {
        gem: crate::ofd::SharedGemNamespace::new(crate::ofd::GemNamespace { handles, next_handle }),
        syncobjs: Default::default(),
    })
}

/// WHY: fallible metadata/sidecar decoding must finish before taking any
/// backing hold. Otherwise ENOMEM after one decoded OFD leaks its BO refs.
/// The complete snapshot is synchronous; preflight all counts, then acquire
/// them without another allocation before publishing the process graph.
fn acquire_decoded_gem_refs(ofds: &OfdTable) -> Result<(), Errno> {
    let mut references = crate::PreparedMap::<crate::dri::BoId, u32>::new();
    for (_, ofd) in ofds.iter() {
        let Some(dri) = ofd.dri() else { continue; };
        for &bo in dri.gem.borrow().handles.values() {
            if let Some(count) = references.get_mut(&bo) {
                *count = count.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            } else { references.try_insert_io(bo, 1)?; }
        }
    }
    crate::dri::with_registry(|registry| {
        for (&bo, &count) in &references {
            registry.get(bo).ok_or(Errno::EINVAL)?.refcount.checked_add(count).ok_or(Errno::EOVERFLOW)?;
        }
        for (&bo, &count) in &references {
            for _ in 0..count { assert!(registry.incref(bo).is_some(), "preflighted decoded GEM hold"); }
        }
        Ok(())
    })
}

fn read_kms_fd_state(r: &mut Reader<'_>) -> Result<crate::ofd::KmsFdState, Errno> {
    let holds_master = r.read_u8()? != 0;
    if r.read_u32()? != 0 {
        return Err(Errno::EINVAL);
    }
    let caps = r.read_u8()?;
    if caps & !3 != 0 {
        return Err(Errno::EINVAL);
    }
    let (universal_planes, atomic) = (caps & 1 != 0, caps & 2 != 0);
    let magic = r.read_u32()?;
    let pending_count = r.read_u32()? as usize;
    if pending_count > 65536 {
        return Err(Errno::EINVAL);
    }
    let mut pending_flips = crate::IoBuffer::try_with_capacity(pending_count)?;
    for _ in 0..pending_count {
        let crtc_id = r.read_u32()?;
        let fb_id = r.read_u32()?;
        let user_data = r.read_u64()?;
        pending_flips.push(crate::ofd::PendingFlip {
            crtc_id,
            fb_id,
            user_data,
        });
    }
    // A decoded flip already promises a future completion event. Admit its
    // receiver before publishing the shared DRM file; vblank must not need
    // another allocation after it consumes that pending flip.
    let mut event_ring = crate::IoDeque::new();
    event_ring.try_reserve(pending_count.checked_mul(32).ok_or(Errno::ENOMEM)?)?;
    Ok(crate::ofd::KmsFdState {
        master_identity: None,
        holds_master,
        universal_planes,
        atomic,
        magic,
        fbs: crate::ofd::SharedKmsFbs::default(),
        pending_flips,
        event_ring,
        ..Default::default()
    })
}

fn read_input_state(
    r: &mut Reader<'_>,
) -> Result<Option<crate::IoBox<crate::ofd::InputFdState>>, Errno> {
    let tag = r.read_u8()?;
    match tag {
        INPUT_TAG_NONE => Ok(None),
        INPUT_TAG_SOME => {
            let device = r.read_u8()?;
            let dropped = r.read_u8()? != 0;
            let ring_len = r.read_u32()? as usize;
            // The ring is always whole 24-byte records and bounded at
            // INPUT_RING_MAX_BYTES — reject anything else as a
            // corrupted/forged fork stream.
            if ring_len > crate::ofd::INPUT_RING_MAX_BYTES
                || ring_len % core::mem::size_of::<
                    wasm_posix_shared::input::WpkInputEvent,
                >() != 0
            {
                return Err(Errno::EINVAL);
            }
            let mut ring = crate::ofd::InputRing::try_new()?;
            ring.dropped = dropped;
            for _ in 0..ring_len {
                ring.event_ring.push_back(r.read_u8()?);
            }
            Ok(Some(crate::IoBox::try_new(crate::ofd::InputFdState {
                device,
                ring: crate::ofd::SharedInputRing::try_from_ring(ring)?,
            })?))
        }
        _ => Err(Errno::EINVAL),
    }
}

fn read_dri_state(
    r: &mut Reader<'_>,
    ofd_id: OfdId,
) -> Result<Option<crate::IoBox<crate::ofd::DriOfdState>>, Errno> {
    use crate::ofd::{DriOfdState, PrimeBoState};
    let tag = r.read_u8()?;
    Ok(match tag {
        DRI_TAG_NONE => None,
        DRI_TAG_RENDER_NODE => {
            let d = read_dri_fd_state(r)?;
            Some(crate::IoBox::try_new(DriOfdState::RenderNode(d))?)
        }
        DRI_TAG_CARD => {
            let dri = read_dri_fd_state(r)?;
            let mut kms = read_kms_fd_state(r)?;
            kms.master_identity = Some(ofd_id);
            Some(crate::IoBox::try_new(DriOfdState::Card { dri, kms: kms.into() })?)
        }
        DRI_TAG_PRIME_BO => {
            let bo_id = r.read_u32()?;
            let cookie = r.read_u64()?;
            Some(crate::IoBox::try_new(DriOfdState::PrimeBo(PrimeBoState {
                bo_id,
                cookie,
            }))?)
        }
        DRI_TAG_SYNC_FILE => {
            let file = crate::dri::sync_file::SyncFile::lookup(r.read_u64()?)
                .ok_or(Errno::EINVAL)?;
            Some(crate::IoBox::try_new(DriOfdState::SyncFile(file))?)
        }
        DRI_TAG_SYNCOBJ => {
            let obj = crate::dri::syncobj::Syncobj::lookup(r.read_u64()?)
                .ok_or(Errno::EINVAL)?;
            Some(crate::IoBox::try_new(DriOfdState::Syncobj(obj))?)
        }
        DRI_TAG_MEMGROUP => {
            let mut record = [0u32; 5];
            for word in &mut record {
                *word = r.read_u32()?;
            }
            let descriptor = crate::memgroup::Descriptor::from_fork_record(record)?;
            Some(crate::IoBox::try_new(DriOfdState::MemGroup(descriptor))?)
        }
        _ => return Err(Errno::EINVAL),
    })
}

// ── SignalHandler encoding ──────────────────────────────────────────────────

fn handler_to_u32(h: SignalHandler) -> u32 {
    match h {
        SignalHandler::Default => 0,
        SignalHandler::Ignore => 1,
        SignalHandler::Handler(ptr) => 2 + ptr,
    }
}

fn u32_to_handler(v: u32) -> SignalHandler {
    match v {
        0 => SignalHandler::Default,
        1 => SignalHandler::Ignore,
        n => SignalHandler::Handler(n - 2),
    }
}

// ── Serialize ───────────────────────────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SerializationFailure {
    OutputFull,
    Resource(Errno),
}

impl SerializationFailure {
    pub(crate) fn errno(self) -> Errno {
        match self { Self::OutputFull => Errno::ENOMEM, Self::Resource(error) => error }
    }
}

/// Serialize the process state into a binary buffer for fork.
///
/// Returns the number of bytes written on success, or `Errno::ENOMEM` if
/// the buffer or the admitted scratch allowance is too small.
pub fn serialize_fork_state(proc: &Process, buf: &mut [u8]) -> Result<usize, Errno> {
    serialize_fork_state_for_retry(proc, buf).map_err(SerializationFailure::errno)
}

pub(crate) fn serialize_fork_state_for_retry(proc: &Process, buf: &mut [u8]) -> Result<usize, SerializationFailure> {
    if proc.prepared_exec_targets.has_retiring() { return Err(SerializationFailure::Resource(Errno::EBUSY)); }
    let mut w = Writer::new(buf);
    serialize_fork_state_into(proc, &mut w).map_err(|error| {
        if w.output_full { SerializationFailure::OutputFull } else { SerializationFailure::Resource(error) }
    })
}

fn serialize_fork_state_into(proc: &Process, mut w: &mut Writer<'_>) -> Result<usize, Errno> {

    // ── Header (12 bytes) ──
    w.write_u32(FORK_MAGIC)?;
    w.write_u32(FORK_VERSION)?;
    let total_size_offset = w.pos;
    w.write_u32(0)?; // placeholder for total_size

    // ── Identity, credentials, and process scalars ──
    // Write the parent's pid as the child's ppid (child's parent is this process)
    w.write_u32(proc.pid)?;
    write_credentials_and_image_facts(&mut w, proc)?;
    w.write_u32(proc.pgid)?;
    w.write_u32(proc.sid)?;
    w.write_u32(proc.umask)?;
    w.write_u32(proc.nice as u32)?;
    w.write_u32(proc.is_session_leader as u32)?;

    // ── Signal state ──
    w.write_u64(proc.signals.blocked)?;

    // Count non-default actions (handler, flags, mask)
    let non_default_count = (1..65u32)
        .filter(|&i| {
            proc.signals.get_handler(i) != SignalHandler::Default
                || proc.signals.get_action(i).flags != 0
                || proc.signals.get_action(i).mask != 0
        })
        .count() as u32;
    w.write_u32(non_default_count)?;

    for i in 1..65u32 {
        let action = proc.signals.get_action(i);
        if action.handler != SignalHandler::Default || action.flags != 0 || action.mask != 0 {
            w.write_u32(i)?;
            w.write_u32(handler_to_u32(action.handler))?;
            w.write_u32(action.flags)?;
            w.write_u64(action.mask)?;
        }
    }

    // ── FD table ──
    w.write_u32(proc.fd_table.max_fds() as u32)?;
    let inherited_ofd_refs = InheritedOfdRefs::prepare_with_executable(&proc.ofd_table, &proc.fd_table, FD_CLOFORK, proc.exe)?;
    w.write_u32(inherited_ofd_refs.descriptor_count as u32)?;
    for (fd_num, entry) in proc.fd_table.iter().filter(|(_, entry)| entry.fd_flags & FD_CLOFORK == 0) {
        w.write_u32(fd_num as u32)?;
        w.write_u32(entry.ofd_ref.0 as u32)?;
        w.write_u32(entry.fd_flags)?;
    }

    // ── OFD table ──
    let ofd_entries = || proc
        .ofd_table
        .iter()
        .filter(|(index, _)| inherited_ofd_refs.count(*index) > 0);
    w.write_u32(inherited_ofd_refs.len() as u32)?;
    for (index, ofd) in ofd_entries() {
        w.write_u32(index as u32)?;
        w.write_u64(ofd.ofd_id.0)?;
        write_file_id(&mut w, ofd.file_id)?;
        w.write_u32(file_type_to_u32(ofd.file_type))?;
        w.write_u32(ofd.status_flags())?;
        w.write_i64(ofd.host_handle)?;
        w.write_i64(ofd.offset())?;
        w.write_u32(inherited_ofd_refs.count(index))?;
        w.write_u32(ofd.path.len() as u32)?;
        w.write_bytes(&ofd.path)?;
        // DRI sidecar — `preserve_master = false` because the master
        // lease must drop on fork (only one process may hold it).
        write_dri_state(&mut w, ofd.dri_state.as_deref(), false)?;
        // evdev sidecar — child inherits the per-OFD ring.
        write_input_state(&mut w, ofd.input_state.as_deref())?;
        // ALSA sidecars — child inherits the PCM state machine snapshot
        // and the controlC0 card binding. The SAB registry is global by
        // `pcm_id` so no per-fork copy is needed.
    }
    // `Process::exe`: the OFD index plus one, 0 for none.
    w.write_u32(proc.exe.map_or(0, |exe| exe.0 as u32 + 1))?;

    // ── Environment ──
    w.write_u32(proc.environ.len() as u32)?;
    for var in &proc.environ {
        w.write_u32(var.len() as u32)?;
        w.write_bytes(var)?;
    }

    // ── Argv ──
    w.write_u32(proc.argv.len() as u32)?;
    for arg in &proc.argv {
        w.write_u32(arg.len() as u32)?;
        w.write_bytes(arg)?;
    }

    // ── CWD ──
    w.write_u32(proc.cwd.len() as u32)?;
    w.write_bytes(&proc.cwd)?;

    // ── Rlimits (256 bytes) ──
    for pair in &proc.rlimits {
        w.write_u64(pair[0])?;
        w.write_u64(pair[1])?;
    }

    // ── Terminal ──
    w.write_u32(proc.terminal.c_iflag)?;
    w.write_u32(proc.terminal.c_oflag)?;
    w.write_u32(proc.terminal.c_cflag)?;
    w.write_u32(proc.terminal.c_lflag)?;
    w.write_bytes(&proc.terminal.c_cc)?;
    w.write_u16(proc.terminal.winsize.ws_row)?;
    w.write_u16(proc.terminal.winsize.ws_col)?;
    w.write_u16(proc.terminal.winsize.ws_xpixel)?;
    w.write_u16(proc.terminal.winsize.ws_ypixel)?;
    w.write_u8(proc.terminal.c_line)?;
    w.write_u32(proc.terminal.c_ispeed)?;
    w.write_u32(proc.terminal.c_ospeed)?;
    w.write_i32(proc.terminal.session_id)?;
    w.write_i32(proc.terminal.foreground_pgid)?;

    // ── Program break ──
    w.write_u32(proc.memory.get_brk() as u32)?;
    let memory_layout = proc.memory.layout_metadata();
    w.write_u32(memory_layout.initial_brk as u32)?;
    w.write_u32(memory_layout.max_addr as u32)?;
    w.write_u32(memory_layout.brk_limit as u32)?;
    w.write_u32(memory_layout.mmap_base as u32)?;
    w.write_u32(memory_layout.reserved_until as u32)?;

    // ── mmap mappings (v5) ──
    let mappings = proc.memory.mappings();
    w.write_u32(mappings.len() as u32)?;
    for m in mappings {
        w.write_u32(m.addr as u32)?;
        w.write_u32(m.len as u32)?;
        w.write_u32(m.prot)?;
        w.write_u32(m.flags)?;
    }

    // ── Fork exec state (v3) ──
    // exec_path: u32 len then bytes (0 = none)
    match &proc.fork_exec_path {
        Some(path) => {
            w.write_u32(path.len() as u32)?;
            w.write_bytes(path)?;
        }
        None => w.write_u32(0)?,
    }
    // exec_argv: u32 count then each (u32 len, bytes)
    match &proc.fork_exec_argv {
        Some(argv) => {
            w.write_u32(argv.len() as u32)?;
            for arg in argv {
                w.write_u32(arg.len() as u32)?;
                w.write_bytes(arg)?;
            }
        }
        None => w.write_u32(0)?,
    }
    // fd_actions: u32 count then each (u32 type, u32 fd1, u32 fd2)
    w.write_u32(proc.fork_fd_actions.len() as u32)?;
    for action in &proc.fork_fd_actions {
        use crate::process::FdAction;
        match action {
            FdAction::Dup2 { old_fd, new_fd } => {
                w.write_u32(0)?;
                w.write_u32(*old_fd as u32)?;
                w.write_u32(*new_fd as u32)?;
            }
            FdAction::Close { fd } => {
                w.write_u32(1)?;
                w.write_u32(*fd as u32)?;
                w.write_u32(0)?;
            }
            FdAction::Open { fd, .. } => {
                w.write_u32(2)?;
                w.write_u32(*fd as u32)?;
                w.write_u32(0)?;
            }
        }
    }

    // ── Socket table (v10) ──
    {
        use crate::socket::{SocketDomain, SocketState, SocketType};
        let socket_root_count = ofd_entries()
            .filter(|(_, ofd)| ofd.file_type == FileType::Socket)
            .count();
        let mut socket_roots = IoBuffer::allocate(socket_root_count, false, |roots| {
            roots.try_reserve_exact(socket_root_count).map_err(|_| Errno::ENOMEM)
        })?;
        for (_, ofd) in ofd_entries() {
            if ofd.file_type == FileType::Socket {
                socket_roots.push(SocketTable::index_from_ofd_handle(ofd.host_handle)?);
            }
        }
        let slot_count = proc.sockets.len();
        if slot_count > MAX_SOCKET_SLOTS {
            return Err(Errno::EINVAL);
        }
        // The wire describes the OFD-owned socket slots. Read their durable
        // state in place so serializing a fork does not allocate endpoints or
        // clone socket options. Other slots and their queues stay with the
        // live parent.
        socket_roots.sort_unstable();
        let mut previous = None;
        socket_roots.retain(|&idx| {
            let unique = previous != Some(idx);
            previous = Some(idx);
            unique
        });
        for &idx in &socket_roots {
            if proc.sockets.get(idx).is_none() {
                return Err(Errno::EBADF);
            }
        }
        w.write_u32(slot_count as u32)?;
        w.write_u32(socket_roots.len() as u32)?;
        for &idx in &socket_roots {
            if let Some(sock) = proc.sockets.get(idx) {
                w.write_u32(idx as u32)?;
                w.write_u32(match sock.domain {
                    SocketDomain::Unix => 0,
                    SocketDomain::Inet => 1,
                    SocketDomain::Inet6 => 2,
                    SocketDomain::Netlink => 3,
                })?;
                w.write_u32(match sock.sock_type {
                    SocketType::Stream => 0,
                    SocketType::Dgram => 1,
                    SocketType::Raw => 2,
                })?;
                w.write_u32(sock.protocol)?;
                w.write_u32(match sock.state {
                    SocketState::Unbound => 0,
                    SocketState::Bound => 1,
                    SocketState::Listening => 2,
                    SocketState::Connected => 3,
                    SocketState::Closed => 4,
                    // The record is replaced by the shared socket.
                    SocketState::Connecting => 4,
                })?;
                // peer_idx, recv_buf_idx, send_buf_idx as Option<u32> (0xFFFFFFFF = None)
                let inherited_peer = sock.peer_idx.filter(|peer| {
                    sock.peer_owner_pid.is_some() || socket_roots.binary_search(peer).is_ok()
                });
                w.write_u32(inherited_peer.map(|v| v as u32).unwrap_or(0xFFFFFFFF))?;
                w.write_u32(sock.recv_buf_idx.map(|v| v as u32).unwrap_or(0xFFFFFFFF))?;
                w.write_u32(sock.send_buf_idx.map(|v| v as u32).unwrap_or(0xFFFFFFFF))?;
                w.write_u32(if sock.shut_rd { 1 } else { 0 })?;
                w.write_u32(if sock.shut_wr { 1 } else { 0 })?;
                // Socket options
                if sock.options.len() > MAX_SOCKET_OPTIONS {
                    return Err(Errno::EINVAL);
                }
                w.write_u32(sock.options.len() as u32)?;
                for &(level, optname, value) in &sock.options {
                    w.write_u32(level)?;
                    w.write_u32(optname)?;
                    w.write_u32(value)?;
                }
                // Bind/peer addresses
                w.write_bytes(&sock.bind_addr)?;
                w.write_u32(sock.bind_port as u32)?;
                w.write_bytes(&sock.peer_addr)?;
                w.write_u32(sock.peer_port as u32)?;
                // Listen backlog: write 0-length. Pre-accepted AF_UNIX
                // same-process connections are consume-once and stay with
                // the parent — see SocketInfo's hand-written Clone. This
                // field is preserved in the wire format (always 0) for
                // backward compatibility with the deserialize side, which
                // reads-and-discards.
                w.write_u32(0u32)?;
                // Global pipes flag (cross-process loopback)
                w.write_u32(if sock.global_pipes { 1 } else { 0 })?;
                // Shared listener backlog idx (AF_INET/AF_INET6 listening sockets).
                // 0xFFFFFFFF = None.
                w.write_u32(
                    sock.shared_backlog_idx
                        .map(|v| v as u32)
                        .unwrap_or(0xFFFFFFFF),
                )?;
                // bind_path for AF_UNIX
                match sock.unix_bind_path() {
                    Some(p) => {
                        write_bounded_len(&mut w, p.len(), MAX_PATH_LEN)?;
                        w.write_bytes(p)?;
                    }
                    None => {
                        w.write_u32(0xFFFFFFFF)?;
                    }
                }
                // Accept wake token for listening sockets. This must be
                // inherited so forked listeners register against the same
                // readiness event as the parent.
                w.write_u32(sock.accept_wake_idx.unwrap_or(0xFFFFFFFF))?;
                w.write_u32(sock.netlink_port)?;
                w.write_u32(sock.netlink_groups)?;
                write_durable_socket_state(&mut w, &sock)?;
                // Skip dgram_queue for fork (child starts with empty queue)
            }
        }
    }

    // ── Patch total_size ──
    let total = u32::try_from(w.pos).map_err(|_| Errno::EOVERFLOW)?;
    w.patch_u32(total_size_offset, total);

    Ok(w.pos)
}

// ── Deserialize ─────────────────────────────────────────────────────────────

/// Deserialize process state from a fork buffer into an already-allocated
/// child process.
///
/// The child process gets:
/// - The preallocated child PID remains unchanged
/// - `state = ProcessState::Running`
/// - `exit_status = 0`
/// - Empty lock table, pipes, dir_streams, memory (per POSIX)
/// - Sockets are cloned from parent (POSIX: child inherits open fds including sockets)
/// - `signals.pending = 0` (via `SignalState::from_parts`)
fn deserialize_fork_state_into(buf: &[u8], child: &mut Process) -> Result<(), Errno> {
    let child_pid = child.pid;
    let mut r = Reader::new(buf);

    // ── Header ──
    let magic = r.read_u32()?;
    if magic != FORK_MAGIC {
        return Err(Errno::EINVAL);
    }
    let version = r.read_u32()?;
    if version != FORK_VERSION {
        return Err(Errno::EINVAL);
    }
    let total_size = r.read_u32()? as usize;
    if total_size != buf.len() {
        return Err(Errno::EINVAL);
    }

    // ── Identity, credentials, and process scalars ──
    let ppid = r.read_u32()?;
    let (credentials, secure_exec, pointer_width) =
        read_credentials_and_image_facts(&mut r)?;
    let pgid = r.read_u32()?;
    let sid = r.read_u32()?;
    let umask = r.read_u32()?;
    let nice = r.read_u32()? as i32;
    let _parent_is_session_leader = r.read_u32()? != 0; // inherited as false for fork children

    // ── Signal state ──
    let blocked = r.read_u64()?;
    let handler_count = r.read_u32()?;
    if handler_count > 64 {
        return Err(Errno::EINVAL);
    }
    let mut actions = [SignalAction::default(); 65];
    for _ in 0..handler_count {
        let signum = r.read_u32()?;
        let handler_val = r.read_u32()?;
        let flags = r.read_u32()?;
        let mask = r.read_u64()?;
        if (signum as usize) < 65 {
            actions[signum as usize] = SignalAction {
                handler: u32_to_handler(handler_val),
                flags,
                mask,
            };
        }
    }
    let signals = SignalState::from_actions(actions, blocked);

    // ── FD table ──
    let max_fds = r.read_u32()? as usize;
    let fd_count = r.read_u32()?;
    if fd_count > MAX_FDS {
        return Err(Errno::EINVAL);
    }
    let mut fd_table = FdTable::with_max(max_fds);
    for _ in 0..fd_count {
        let fd_num = r.read_u32()? as usize;
        let ofd_index = r.read_u32()? as usize;
        let fd_flags = r.read_u32()?;
        // FD_CLOFORK: skip FDs marked close-on-fork
        if fd_flags & wasm_posix_shared::fd_flags::FD_CLOFORK != 0 {
            continue;
        }
        fd_table.restore_entry(fd_num, FdEntry {
            ofd_ref: OpenFileDescRef(ofd_index),
            fd_flags,
        })?;
    }

    // ── OFD table ──
    let ofd_count = r.read_u32()?;
    if ofd_count > MAX_OFDS {
        return Err(Errno::EINVAL);
    }
    let mut ofd_table = OfdTable::new();
    for _ in 0..ofd_count {
        let index = r.read_u32()? as usize;
        let ofd_id = OfdId(r.read_u64()?);
        if ofd_id.0 == 0 {
            return Err(Errno::EINVAL);
        }
        let file_id = read_file_id(&mut r)?;
        let file_type = u32_to_file_type(r.read_u32()?)?;
        let status_flags = r.read_u32()?;
        let host_handle = r.read_i64()?;
        let offset = r.read_i64()?;
        if file_type == FileType::Directory && offset < 0 {
            return Err(Errno::EINVAL);
        }
        let ref_count = r.read_u32()?;
        let path_len = r.read_u32()? as usize;
        let path = crate::ofd::OfdPath::copy_from(r.read_bounded_bytes(path_len, MAX_PATH_LEN)?)?;
        let dri_state = read_dri_state(&mut r, ofd_id)?;
        let input_state = read_input_state(&mut r)?;
        let mut ofd = OpenFileDesc {
            exec_close_quarantined: false,
            ofd_id,
            file_id,
            file_type,
            shared_state: SharedOfdState::try_new(status_flags, offset, child_pid)?,
            host_handle,
            ref_count,
            path,
            dir_host_handle: -1,
            dir_synth_state: 0,
            dir_entry_offset: 0,
            dir_position_generation: 0,
            dir_pending_entry: None,
            dri_state,
            input_state,
        };
        ofd.reset_directory_iterator_for_reopen();
        ofd_table.restore_entry(index, ofd)?;
    }
    let exe_index = r.read_u32()?;
    let exe = match exe_index {
        0 => None,
        n => {
            let index = (n - 1) as usize;
            if ofd_table.get(index).is_none() {
                return Err(Errno::EINVAL);
            }
            Some(OpenFileDescRef(index))
        }
    };

    // ── Environment ──
    let env_count = r.read_u32()?;
    if env_count > MAX_ENV_VARS {
        return Err(Errno::EINVAL);
    }
    let mut environ = crate::process::ProcessStrings::try_with_capacity(env_count as usize)?;
    for _ in 0..env_count {
        let len = r.read_u32()? as usize;
        let data = r.read_bounded_bytes(len, MAX_STRING_LEN)?;
        environ.try_push(data)?;
    }

    // ── Argv ──
    let argv_count = r.read_u32()?;
    if argv_count > MAX_ARGV {
        return Err(Errno::EINVAL);
    }
    let mut argv = crate::process::ProcessStrings::try_with_capacity(argv_count as usize)?;
    for _ in 0..argv_count {
        let len = r.read_u32()? as usize;
        let data = r.read_bounded_bytes(len, MAX_STRING_LEN)?;
        argv.try_push(data)?;
    }

    // ── CWD ──
    let cwd_len = r.read_u32()? as usize;
    let cwd_data = r.read_bounded_bytes(cwd_len, MAX_PATH_LEN)?;
    let cwd = crate::ofd::OfdPath::copy_from(cwd_data)?;

    // ── Rlimits ──
    let mut rlimits = [[0u64; 2]; 16];
    for pair in rlimits.iter_mut() {
        pair[0] = r.read_u64()?;
        pair[1] = r.read_u64()?;
    }

    // ── Terminal ──
    let c_iflag = r.read_u32()?;
    let c_oflag = r.read_u32()?;
    let c_cflag = r.read_u32()?;
    let c_lflag = r.read_u32()?;
    let c_cc_data = r.read_bytes(NCCS)?;
    let mut c_cc = [0u8; NCCS];
    c_cc.copy_from_slice(c_cc_data);
    let ws_row = r.read_u16()?;
    let ws_col = r.read_u16()?;
    let ws_xpixel = r.read_u16()?;
    let ws_ypixel = r.read_u16()?;
    let c_line = r.read_u8()?;
    let c_ispeed = r.read_u32()?;
    let c_ospeed = r.read_u32()?;
    let session_id = r.read_i32()?;
    let foreground_pgid = r.read_i32()?;

    let terminal = TerminalState {
        c_iflag,
        c_oflag,
        c_cflag,
        c_lflag,
        c_line,
        c_cc,
        c_ispeed,
        c_ospeed,
        winsize: WinSize {
            ws_row,
            ws_col,
            ws_xpixel,
            ws_ypixel,
        },
        foreground_pgid,
        session_id,
        line_buffer: Vec::new(),
        cooked_buffer: Vec::new(),
        eof_pending: false,
        keyboard_mode: Default::default(),
    };

    // ── Program break ──
    let program_break = r.read_u32()?;
    let memory_layout = MemoryLayoutMetadata {
        initial_brk: r.read_u32()? as usize,
        max_addr: r.read_u32()? as usize,
        brk_limit: r.read_u32()? as usize,
        mmap_base: r.read_u32()? as usize,
        reserved_until: r.read_u32()? as usize,
    };
    let mut memory = MemoryManager::new();
    memory.set_layout_metadata(memory_layout);
    memory.set_brk(program_break as usize);

    // ── mmap mappings ──
    // The bytes that remain bound the count: a parent may hold any number of
    // mappings its state buffer had room for.
    let mapping_count = r.read_u32()? as usize;
    let mapping_bytes = mapping_count.checked_mul(16).ok_or(Errno::EINVAL)?;
    if r.remaining() < mapping_bytes {
        return Err(Errno::EINVAL);
    }
    let mut mappings = crate::IoBuffer::try_with_capacity(mapping_count)?;
    for _ in 0..mapping_count {
        let addr = r.read_u32()? as usize;
        let len = r.read_u32()? as usize;
        let prot = r.read_u32()?;
        let flags = r.read_u32()?;
        // The backing object of a file mapping is not serialized; the
        // process table copies it from the live parent
        // (`MemoryManager::inherit_mapping_backings`).
        mappings.push(MappedRegion::anonymous(addr, len, prot, flags));
    }
    memory.set_mappings(mappings);

    // ── Fork exec state ──
    let path_len = r.read_u32()? as usize;
    let fork_exec_path = if path_len > 0 {
        Some(crate::IoBuffer::copy_from(r.read_bounded_bytes(path_len, MAX_PATH_LEN)?)?)
    } else {
        None
    };
    let argc = r.read_u32()? as usize;
    let fork_exec_argv = if argc > 0 {
        if argc > MAX_ARGV as usize {
            return Err(Errno::EINVAL);
        }
        let mut args = crate::process::ProcessStrings::try_with_capacity(argc)?;
        for _ in 0..argc {
            let len = r.read_u32()? as usize;
            args.try_push(r.read_bounded_bytes(len, MAX_STRING_LEN)?)?;
        }
        Some(args)
    } else {
        None
    };
    let mut fork_fd_actions = crate::IoBuffer::new();
    let action_count = r.read_u32()? as usize;
    let action_bytes = action_count.checked_mul(12).ok_or(Errno::EINVAL)?;
    if r.remaining() < action_bytes {
        return Err(Errno::EINVAL);
    }
    fork_fd_actions.try_reserve_exact(action_count)?;
    for _ in 0..action_count {
        let action_type = r.read_u32()?;
        let fd1 = r.read_u32()? as i32;
        let fd2 = r.read_u32()? as i32;
        use crate::process::FdAction;
        match action_type {
            0 => fork_fd_actions.push(FdAction::Dup2 {
                old_fd: fd1,
                new_fd: fd2,
            }),
            1 => fork_fd_actions.push(FdAction::Close { fd: fd1 }),
            2 => {
                // Open actions contain host-owned prepared state and are not
                // reconstructed from the serialized compatibility record.
            }
            _ => return Err(Errno::EINVAL),
        }
    }

    // ── Socket table ──
    let mut sockets = SocketTable::new();
    {
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};
        let total_slots = r.read_u32()? as usize;
        let sock_count = r.read_u32()? as usize;
        if total_slots > MAX_SOCKET_SLOTS || sock_count > total_slots {
            return Err(Errno::EINVAL);
        }
        let mut seen_socket_indices = BTreeSet::new();
        for _ in 0..sock_count {
            let idx = r.read_u32()? as usize;
            if idx >= total_slots || !seen_socket_indices.insert(idx) {
                return Err(Errno::EINVAL);
            }
            let domain = match r.read_u32()? {
                0 => SocketDomain::Unix,
                1 => SocketDomain::Inet,
                2 => SocketDomain::Inet6,
                3 => SocketDomain::Netlink,
                _ => return Err(Errno::EINVAL),
            };
            let sock_type = match r.read_u32()? {
                0 => SocketType::Stream,
                1 => SocketType::Dgram,
                2 => SocketType::Raw,
                _ => return Err(Errno::EINVAL),
            };
            let protocol = r.read_u32()?;
            let state = match r.read_u32()? {
                0 => SocketState::Unbound,
                1 => SocketState::Bound,
                2 => SocketState::Listening,
                3 => SocketState::Connected,
                4 => SocketState::Closed,
                _ => return Err(Errno::EINVAL),
            };
            let peer_idx_raw = r.read_u32()?;
            let peer_idx = if peer_idx_raw == 0xFFFFFFFF {
                None
            } else {
                Some(peer_idx_raw as usize)
            };
            let recv_raw = r.read_u32()?;
            let recv_buf_idx = if recv_raw == 0xFFFFFFFF {
                None
            } else {
                Some(recv_raw as usize)
            };
            let send_raw = r.read_u32()?;
            let send_buf_idx = if send_raw == 0xFFFFFFFF {
                None
            } else {
                Some(send_raw as usize)
            };
            let shut_rd = r.read_u32()? != 0;
            let shut_wr = r.read_u32()? != 0;
            // Options
            let opt_count = read_bounded_count(&mut r, MAX_SOCKET_OPTIONS)?;
            let encoded_options_len = opt_count.checked_mul(12).ok_or(Errno::EINVAL)?;
            if r.remaining() < encoded_options_len {
                return Err(Errno::EINVAL);
            }
            let mut options = crate::IoBuffer::try_with_capacity(opt_count)?;
            for _ in 0..opt_count {
                let level = r.read_u32()?;
                let optname = r.read_u32()?;
                let value = r.read_u32()?;
                options.push((level, optname, value));
            }
            // Addresses
            let mut bind_addr = [0u8; 4];
            bind_addr.copy_from_slice(r.read_bytes(4)?);
            let bind_port = r.read_u32()? as u16;
            let mut peer_addr = [0u8; 4];
            peer_addr.copy_from_slice(r.read_bytes(4)?);
            let peer_port = r.read_u32()? as u16;
            // Listen backlog: read-and-discard to preserve this version's
            // field layout. The serialize side always writes 0.
            // Pre-accepted AF_UNIX same-process connections are consume-once
            // and stay with the parent — see SocketInfo's hand-written Clone.
            let bl_count = r.read_u32()? as usize;
            let backlog_len = bl_count.checked_mul(4).ok_or(Errno::EINVAL)?;
            if bl_count > total_slots || r.remaining() < backlog_len {
                return Err(Errno::EINVAL);
            }
            for _ in 0..bl_count {
                let _ = r.read_u32()?;
            }

            let mut sock = SocketInfo::try_new(domain, sock_type, protocol)?;
            sock.state = state;
            sock.peer_idx = peer_idx;
            sock.recv_buf_idx = recv_buf_idx;
            sock.send_buf_idx = send_buf_idx;
            sock.shut_rd = shut_rd;
            sock.shut_wr = shut_wr;
            sock.options = options;
            sock.bind_addr = bind_addr;
            sock.bind_port = bind_port;
            sock.peer_addr = peer_addr;
            sock.peer_port = peer_port;
            sock.global_pipes = r.read_u32()? != 0;
            // Shared listener backlog idx (AF_INET/AF_INET6 listening sockets). The
            // refcount bump for inherited references happens in
            // `process_table::bump_inherited_resource_refcounts`, which both
            // fork and spawn call after building the child — keeping
            // refcount logic in one place.
            let sb_raw = r.read_u32()?;
            sock.shared_backlog_idx = if sb_raw == 0xFFFFFFFF {
                None
            } else {
                Some(sb_raw as usize)
            };
            // bind_path for AF_UNIX
            let bp_len = r.read_u32()?;
            if bp_len != 0xFFFFFFFF {
                let bp = r.read_bounded_bytes(bp_len as usize, MAX_PATH_LEN)?;
                sock.set_unix_bind_path(crate::IoBuffer::copy_from(bp)?)?;
            }
            let aw_raw = r.read_u32()?;
            sock.accept_wake_idx = if aw_raw == 0xFFFFFFFF {
                None
            } else {
                Some(aw_raw)
            };
            sock.netlink_port = r.read_u32()?;
            sock.netlink_groups = r.read_u32()?;
            read_durable_socket_state(&mut r, &mut sock)?;
            sockets.try_insert_at(idx, sock)?;
        }
    }

    if r.remaining() != 0 {
        return Err(Errno::EINVAL);
    }

    acquire_decoded_gem_refs(&ofd_table)?;
    child.ppid = ppid;
    child.install_credentials(credentials);
    child.secure_exec = secure_exec;
    child.pointer_width = pointer_width;
    child.pgid = pgid;
    child.sid = sid;
    // POSIX: fork children inherit sid but are NEVER session leaders. The
    // leader flag is explicit (not derived from sid==pid).
    child.is_session_leader = false;
    child.state = ProcessState::Running;
    child.exit_status = 0;
    child.exit_signal = 0;
    child.wait_event = None;
    child.fd_table = fd_table;
    child.ofd_table = ofd_table;
    child.exe = exe;
    child.pipes.clear();
    child.sockets = sockets;
    child.cwd = cwd;
    child.dir_streams.clear();
    child.signals = signals;
    child.main_thread_signals = PerThreadSignalState::new();
    child.memory = memory.into();
    child.terminal = terminal;
    child.environ = environ;
    child.argv = argv;
    child.umask = umask;
    child.nice = nice;
    child.rlimits = rlimits;
    child.real_timer = Default::default();
    child.interrupt = Default::default();
    child.thread_name =
        [0u8; wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize];
    child.fork_child = true;
    // The host selects ordinary versus vfork only after this common POSIX
    // state snapshot has been installed. Never inherit a parent's transient
    // borrowing marker through serialized process state.
    child.vfork_child = false;
    child.mask_waits.clear();
    child.caught_handler_depth = 0;
    child.returned_handler_depths.clear();
    child.fork_exec_path = fork_exec_path;
    child.fork_exec_argv = fork_exec_argv;
    child.fork_fd_actions = fork_fd_actions;
    child.next_ephemeral_port = 49152;
    child.clear_threads(); // POSIX: child has one task, the process leader.
    // Epoll instances are NOT cleared here: an epoll fd names an open file
    // description, and the child's inherited descriptor refers to the same
    // instance the parent holds. Ownership lives in
    // `descriptor_backing::with_epolls`, keyed by the OFD's handle, and
    // `bump_inherited_resource_refcounts` takes the child's reference.
    child.posix_timers.clear();
    child.fork_pipe_replay = IoBuffer::new();
    child.has_exec = false;
    // Framebuffer ownership is not inherited. The same-machine ProcessTable
    // installs retained CPU DRI mappings from its live parent after parsing;
    // serialized bytes alone cannot mint those backing references.
    child.fb_binding = None;
    child.memory.dri_bindings.clear();
    child.fork_count = 0;
    // A child's CPU time starts at zero (POSIX fork: tms_* and ru_* reset).
    child.cpu = crate::cpu_time::ProcessCpu::default();
    Ok(())
}

/// Restore fork state without allowing the deserializer to choose an identity.
/// The child must already have consumed a `ProcessTable` allocation token.
pub fn deserialize_allocated_fork_state(
    buf: &[u8],
    child: &mut Process,
) -> Result<(), Errno> {
    deserialize_fork_state_into(buf, child)
}

/// Test-only fixture wrapper that permits a caller-selected child PID.
#[cfg(test)]
pub fn deserialize_fork_state(buf: &[u8], child_pid: u32) -> Result<Process, Errno> {
    let mut child = Process::new_empty_for_test(child_pid);
    deserialize_fork_state_into(buf, &mut child)?;
    crate::process_table::bump_inherited_dri_bos(&child);
    Ok(child)
}

// ── Exec Serialize ──────────────────────────────────────────────────────────

/// Serialize the process state into a binary buffer for exec.
///
/// Differs from fork serialization:
/// - Magic: EXEC_MAGIC (0x45584543)
/// - ppid: preserves proc.ppid (fork writes proc.pid as child's ppid)
/// - Signal handlers: only SIG_IGN preserved; caught Handler signals reset to Default
/// - Pending signals: preserved (fork clears to 0)
/// - FD table: FDs with FD_CLOEXEC are excluded
/// - OFD table: only OFDs still referenced by remaining FDs after CLOEXEC filtering
#[cfg(test)]
pub fn serialize_exec_state(proc: &Process, buf: &mut [u8]) -> Result<usize, Errno> {
    serialize_exec_state_for_retry(proc, buf).map_err(SerializationFailure::errno)
}

#[cfg(test)]
fn serialize_exec_state_for_retry(proc: &Process, buf: &mut [u8]) -> Result<usize, SerializationFailure> {
    let mut w = Writer::new(buf);
    serialize_exec_state_into(proc, &mut w).map_err(|error| {
        if w.output_full { SerializationFailure::OutputFull } else { SerializationFailure::Resource(error) }
    })
}

#[cfg(test)]
fn serialize_exec_state_into(proc: &Process, mut w: &mut Writer<'_>) -> Result<usize, Errno> {

    // ── Header (12 bytes) ──
    w.write_u32(EXEC_MAGIC)?;
    w.write_u32(FORK_VERSION)?;
    let total_size_offset = w.pos;
    w.write_u32(0)?; // placeholder for total_size

    // ── Identity, credentials, and process scalars ──
    // Preserve the process's own ppid (exec replaces the image, not the process)
    w.write_u32(proc.ppid)?;
    write_credentials_and_image_facts(&mut w, proc)?;
    w.write_u32(proc.pgid)?;
    w.write_u32(proc.sid)?;
    w.write_u32(proc.is_session_leader as u32)?;
    w.write_u32(proc.umask)?;
    w.write_u32(proc.nice as u32)?;

    // ── Signal state ──
    w.write_u64(proc.signals.blocked)?;

    // Only preserve SIG_IGN handlers; caught (Handler) signals reset to Default (POSIX)
    let handlers = proc.signals.handlers();
    let ignore_count = handlers
        .iter()
        .enumerate()
        .filter(|(i, h)| *i > 0 && **h == SignalHandler::Ignore)
        .count() as u32;
    w.write_u32(ignore_count)?;

    for (i, h) in handlers.iter().enumerate() {
        if i > 0 && *h == SignalHandler::Ignore {
            w.write_u32(i as u32)?;
            w.write_u32(handler_to_u32(*h))?;
        }
    }

    // Pending signals preserved for exec (unlike fork which clears them)
    w.write_u64(proc.signals.pending)?;
    write_directed_signal_state(&mut w, &proc.main_thread_signals)?;

    // ── FD table (filter out CLOEXEC fds) ──
    // Recompute local OFD references from the surviving fd aliases. A
    // CLOEXEC alias must not leave the replacement process with the parent's
    // stale ref_count, otherwise its eventual last close cannot free the OFD.
    let surviving_ofd_refs = InheritedOfdRefs::prepare(&proc.ofd_table, &proc.fd_table, FD_CLOEXEC)?;

    w.write_u32(proc.fd_table.max_fds() as u32)?;
    w.write_u32(surviving_ofd_refs.descriptor_count as u32)?;
    for (fd_num, entry) in proc.fd_table.iter().filter(|(_, entry)| entry.fd_flags & FD_CLOEXEC == 0) {
        w.write_u32(fd_num as u32)?;
        w.write_u32(entry.ofd_ref.0 as u32)?;
        w.write_u32(entry.fd_flags)?;
    }

    // ── OFD table (only OFDs referenced by remaining FDs) ──
    let ofd_entries = proc
        .ofd_table
        .iter()
        .filter(|(index, _)| surviving_ofd_refs.count(*index) > 0);
    w.write_u32(surviving_ofd_refs.len() as u32)?;
    for (index, ofd) in ofd_entries {
        w.write_u32(index as u32)?;
        w.write_u64(ofd.ofd_id.0)?;
        write_file_id(&mut w, ofd.file_id)?;
        w.write_u32(file_type_to_u32(ofd.file_type))?;
        w.write_u32(ofd.status_flags())?;
        w.write_i64(ofd.host_handle)?;
        w.write_i64(ofd.offset())?;
        w.write_u32(surviving_ofd_refs.count(index))?;
        w.write_u32(ofd.path.len() as u32)?;
        w.write_bytes(&ofd.path)?;
        // DRI sidecar — `preserve_master = true` because exec keeps
        // the same process identity and any inherited card0 OFD
        // legitimately retains its KMS lease across the image swap.
        write_dri_state(&mut w, ofd.dri_state.as_deref(), true)?;
        // evdev sidecar — exec keeps the per-OFD ring (the OFD
        // survives the image swap; CLOEXEC is handled by the fd table,
        // not the OFD).
        write_input_state(&mut w, ofd.input_state.as_deref())?;
        // ALSA sidecars — same survival semantics as evdev across exec.
    }

    // ── Environment ──
    w.write_u32(proc.environ.len() as u32)?;
    for var in &proc.environ {
        w.write_u32(var.len() as u32)?;
        w.write_bytes(var)?;
    }

    // ── Argv ──
    w.write_u32(proc.argv.len() as u32)?;
    for arg in &proc.argv {
        w.write_u32(arg.len() as u32)?;
        w.write_bytes(arg)?;
    }

    // ── CWD ──
    w.write_u32(proc.cwd.len() as u32)?;
    w.write_bytes(&proc.cwd)?;

    // ── Rlimits (256 bytes) ──
    for pair in &proc.rlimits {
        w.write_u64(pair[0])?;
        w.write_u64(pair[1])?;
    }

    // ── Terminal ──
    w.write_u32(proc.terminal.c_iflag)?;
    w.write_u32(proc.terminal.c_oflag)?;
    w.write_u32(proc.terminal.c_cflag)?;
    w.write_u32(proc.terminal.c_lflag)?;
    w.write_bytes(&proc.terminal.c_cc)?;
    w.write_u16(proc.terminal.winsize.ws_row)?;
    w.write_u16(proc.terminal.winsize.ws_col)?;
    w.write_u16(proc.terminal.winsize.ws_xpixel)?;
    w.write_u16(proc.terminal.winsize.ws_ypixel)?;
    w.write_u8(proc.terminal.c_line)?;
    w.write_u32(proc.terminal.c_ispeed)?;
    w.write_u32(proc.terminal.c_ospeed)?;
    w.write_i32(proc.terminal.session_id)?;
    w.write_i32(proc.terminal.foreground_pgid)?;

    // ── Program break ──
    w.write_u32(proc.memory.get_brk() as u32)?;

    // ── Patch total_size ──
    let total = u32::try_from(w.pos).map_err(|_| Errno::EOVERFLOW)?;
    w.patch_u32(total_size_offset, total);

    Ok(w.pos)
}

/// Serialize exec state without imposing the historical 64 KiB temporary
/// limit. Growth is bounded so a malformed or unexpectedly large process
/// descriptor fails truthfully with ENOMEM instead of exhausting kernel Wasm
/// memory.
#[cfg(test)]
pub(crate) fn serialize_exec_state_with_growing_buffer(proc: &Process) -> Result<IoBuffer<u8>, Errno> {
    let mut len = INITIAL_EXEC_STATE_BUFFER_LEN;

    loop {
        let mut buf = IoBuffer::allocate(len, false, |bytes| bytes.try_reserve_exact(len).map_err(|_| Errno::ENOMEM))?;
        buf.resize(len, 0);
        match serialize_exec_state_for_retry(proc, &mut buf) {
            Ok(written) => {
                buf.truncate(written);
                return Ok(buf);
            }
            Err(SerializationFailure::OutputFull) if len < MAX_EXEC_STATE_BUFFER_LEN => {
                len = len.saturating_mul(2).min(MAX_EXEC_STATE_BUFFER_LEN);
            }
            Err(error) => return Err(error.errno()),
        }
    }
}

// ── Exec Deserialize ────────────────────────────────────────────────────────

/// Deserialize process state from an exec buffer.
///
/// Differs from fork deserialization:
/// - Checks EXEC_MAGIC instead of FORK_MAGIC
/// - Reads pending signals (u64) after handler entries
/// - Uses `SignalState::from_parts_with_pending` to preserve pending signals
#[cfg(test)]
pub fn deserialize_exec_state(buf: &[u8], pid: u32) -> Result<Process, Errno> {
    let mut r = Reader::new(buf);

    // ── Header ──
    let magic = r.read_u32()?;
    if magic != EXEC_MAGIC {
        return Err(Errno::EINVAL);
    }
    let version = r.read_u32()?;
    if version != FORK_VERSION {
        return Err(Errno::EINVAL);
    }
    let total_size = r.read_u32()? as usize;
    if total_size != buf.len() {
        return Err(Errno::EINVAL);
    }

    // ── Identity, credentials, and process scalars ──
    let ppid = r.read_u32()?;
    let (credentials, secure_exec, pointer_width) =
        read_credentials_and_image_facts(&mut r)?;
    let pgid = r.read_u32()?;
    let sid = r.read_u32()?;
    let is_session_leader = r.read_u32()? != 0; // preserved across exec
    let umask = r.read_u32()?;
    let nice = r.read_u32()? as i32;

    // ── Signal state ──
    let blocked = r.read_u64()?;
    let handler_count = r.read_u32()?;
    if handler_count > 64 {
        return Err(Errno::EINVAL);
    }
    let mut handlers = [SignalHandler::Default; 65];
    for _ in 0..handler_count {
        let signum = r.read_u32()?;
        let handler_val = r.read_u32()?;
        if (signum as usize) < 64 {
            handlers[signum as usize] = u32_to_handler(handler_val);
        }
    }
    // Read pending signals (exec preserves them, unlike fork)
    let pending = r.read_u64()?;
    let signals = SignalState::from_parts_with_pending(handlers, blocked, pending);
    let mut main_thread_signals = read_directed_signal_state(&mut r)?;
    // POSIX timer objects do not survive exec. The serialized test format must
    // not retain directed notifications that refer to discarded timers.
    discard_serialized_exec_timer_notifications(&mut main_thread_signals);

    // ── FD table ──
    let max_fds = r.read_u32()? as usize;
    let fd_count = r.read_u32()?;
    if fd_count > MAX_FDS {
        return Err(Errno::EINVAL);
    }
    let mut fd_table = FdTable::with_max(max_fds);
    for _ in 0..fd_count {
        let fd_num = r.read_u32()? as usize;
        let ofd_index = r.read_u32()? as usize;
        let fd_flags = r.read_u32()?;
        fd_table.restore_entry(fd_num, FdEntry {
            ofd_ref: OpenFileDescRef(ofd_index),
            fd_flags,
        })?;
    }

    // ── OFD table ──
    let ofd_count = r.read_u32()?;
    if ofd_count > MAX_OFDS {
        return Err(Errno::EINVAL);
    }
    let mut ofd_table = OfdTable::new();
    for _ in 0..ofd_count {
        let index = r.read_u32()? as usize;
        let ofd_id = OfdId(r.read_u64()?);
        if ofd_id.0 == 0 {
            return Err(Errno::EINVAL);
        }
        let file_id = read_file_id(&mut r)?;
        let file_type = u32_to_file_type(r.read_u32()?)?;
        let status_flags = r.read_u32()?;
        let host_handle = r.read_i64()?;
        let offset = r.read_i64()?;
        if file_type == FileType::Directory && offset < 0 {
            return Err(Errno::EINVAL);
        }
        let ref_count = r.read_u32()?;
        let path_len = r.read_u32()? as usize;
        let path = crate::ofd::OfdPath::copy_from(r.read_bounded_bytes(path_len, MAX_PATH_LEN)?)?;
        let dri_state = read_dri_state(&mut r, ofd_id)?;
        let input_state = read_input_state(&mut r)?;
        let mut ofd = OpenFileDesc {
            exec_close_quarantined: false,
            ofd_id,
            file_id,
            file_type,
            shared_state: SharedOfdState::try_new(status_flags, offset, pid)?,
            host_handle,
            ref_count,
            path,
            dir_host_handle: -1,
            dir_synth_state: 0,
            dir_entry_offset: 0,
            dir_position_generation: 0,
            dir_pending_entry: None,
            dri_state,
            input_state,
        };
        ofd.reset_directory_iterator_for_reopen();
        ofd_table.restore_entry(index, ofd)?;
    }

    // ── Environment ──
    let env_count = r.read_u32()?;
    if env_count > MAX_ENV_VARS {
        return Err(Errno::EINVAL);
    }
    let mut environ = crate::process::ProcessStrings::try_with_capacity(env_count as usize)?;
    for _ in 0..env_count {
        let len = r.read_u32()? as usize;
        let data = r.read_bounded_bytes(len, MAX_STRING_LEN)?;
        environ.try_push(data)?;
    }

    // ── Argv ──
    let argv_count = r.read_u32()?;
    if argv_count > MAX_ARGV {
        return Err(Errno::EINVAL);
    }
    let mut argv = crate::process::ProcessStrings::try_with_capacity(argv_count as usize)?;
    for _ in 0..argv_count {
        let len = r.read_u32()? as usize;
        let data = r.read_bounded_bytes(len, MAX_STRING_LEN)?;
        argv.try_push(data)?;
    }

    // ── CWD ──
    let cwd_len = r.read_u32()? as usize;
    let cwd_data = r.read_bounded_bytes(cwd_len, MAX_PATH_LEN)?;
    let cwd = crate::ofd::OfdPath::copy_from(cwd_data)?;

    // ── Rlimits ──
    let mut rlimits = [[0u64; 2]; 16];
    for pair in rlimits.iter_mut() {
        pair[0] = r.read_u64()?;
        pair[1] = r.read_u64()?;
    }

    // ── Terminal ──
    let c_iflag = r.read_u32()?;
    let c_oflag = r.read_u32()?;
    let c_cflag = r.read_u32()?;
    let c_lflag = r.read_u32()?;
    let c_cc_data = r.read_bytes(NCCS)?;
    let mut c_cc = [0u8; NCCS];
    c_cc.copy_from_slice(c_cc_data);
    let ws_row = r.read_u16()?;
    let ws_col = r.read_u16()?;
    let ws_xpixel = r.read_u16()?;
    let ws_ypixel = r.read_u16()?;
    let c_line = r.read_u8()?;
    let c_ispeed = r.read_u32()?;
    let c_ospeed = r.read_u32()?;
    let session_id = r.read_i32()?;
    let foreground_pgid = r.read_i32()?;

    let terminal = TerminalState {
        c_iflag,
        c_oflag,
        c_cflag,
        c_lflag,
        c_line,
        c_cc,
        c_ispeed,
        c_ospeed,
        winsize: WinSize {
            ws_row,
            ws_col,
            ws_xpixel,
            ws_ypixel,
        },
        foreground_pgid,
        session_id,
        line_buffer: Vec::new(),
        cooked_buffer: Vec::new(),
        eof_pending: false,
        keyboard_mode: Default::default(),
    };

    // ── Program break ──
    // Read but discard: POSIX exec resets the program break (Linux does the
    // same), and the commit installs the new program's own memory layout
    // (`process_layout`). Preserving the previous program's brk here would
    // leave malloc allocating from inside the new program's stack region
    // when the new program has a larger data section than the old one
    // (e.g. /bin/sh exec'ing mariadbd).
    let _program_break = r.read_u32()?;
    let memory = MemoryManager::new();

    if r.remaining() != 0 {
        return Err(Errno::EINVAL);
    }

    let mut process = Process::new_empty_for_test(pid);
    acquire_decoded_gem_refs(&ofd_table)?;
    process.ppid = ppid;
    process.install_credentials(credentials);
    process.secure_exec = secure_exec;
    process.pointer_width = pointer_width;
    process.pgid = pgid;
    process.sid = sid;
    process.is_session_leader = is_session_leader;
    process.state = ProcessState::Running;
    process.exit_status = 0;
    process.exit_signal = 0;
    process.wait_event = None;
    process.fd_table = fd_table;
    process.ofd_table = ofd_table;
    process.pipes.clear();
    process.sockets = SocketTable::new();
    process.cwd = cwd;
    process.dir_streams.clear();
    process.signals = signals;
    process.main_thread_signals = main_thread_signals;
    process.memory = memory.into();
    process.terminal = terminal;
    process.environ = environ;
    process.argv = argv;
    process.umask = umask;
    process.nice = nice;
    process.rlimits = rlimits;
    process.real_timer = Default::default();
    process.interrupt = Default::default();
    process.thread_name =
        [0u8; wasm_posix_shared::kernel_scratch_wire::PRCTL_NAME_BYTES as usize];
    process.fork_child = false;
    process.vfork_child = false;
    process.mask_waits.clear();
    process.caught_handler_depth = 0;
    process.returned_handler_depths.clear();
    process.fork_exec_path = None;
    process.fork_exec_argv = None;
    process.fork_fd_actions.clear();
    process.next_ephemeral_port = 49152;
    process.clear_threads(); // exec resets to the process leader only.
    // An epoll fd without FD_CLOEXEC survives exec on Linux, interest list
    // included, because the open file description survives. Ownership is
    // OFD-keyed in `descriptor_backing`, and CLOEXEC-dropped descriptors
    // release their reference through `removed_backings_for_exec`.
    process.posix_timers.clear();
    process.fork_pipe_replay = IoBuffer::new();
    process.has_exec = false;
    process.fb_binding = None;
    process.memory.dri_bindings.clear();
    process.fork_count = 0;
    process.cpu = crate::cpu_time::ProcessCpu::default();
    crate::process_table::bump_inherited_dri_bos(&process);
    Ok(process)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::Process;
    use crate::signal::SignalHandler;

    #[test]
    fn graphics_decode_refuses_bad_handles_and_admits_pending_completion() {
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        for (handles, next_handle) in [([1, 1], 2), ([0, 1], 2), ([1, 2], 2), ([1, 2], 0)] {
            let mut wire = [0u8; 24];
            let mut writer = Writer::new(&mut wire);
            writer.write_u32(2).unwrap();
            for handle in handles {
                writer.write_u32(handle).unwrap();
                writer.write_u32(100).unwrap();
            }
            writer.write_u32(next_handle).unwrap();
            assert!(matches!(read_dri_fd_state(&mut Reader::new(&wire)), Err(Errno::EINVAL)));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        // Encode the current KMS wire: caps is one byte; framebuffer names
        // and their allocator belong to the live shared DRM file, not this wire.
        let mut wire = [0u8; 30];
        let mut writer = Writer::new(&mut wire);
        writer.write_u8(0).unwrap(); // holds_master
        writer.write_u32(0).unwrap(); // reserved legacy cursor word
        writer.write_u8(0).unwrap(); // caps
        writer.write_u32(0).unwrap(); // magic
        writer.write_u32(1).unwrap(); // pending count
        writer.write_u32(1).unwrap(); // CRTC
        writer.write_u32(7).unwrap(); // framebuffer
        writer.write_u64(0x9876).unwrap();
        for allowance in [0, 2 * core::mem::size_of::<crate::ofd::PendingFlip>()] {
            let _limit = crate::io_buffer::test_budget(baseline + allowance);
            assert!(matches!(read_kms_fd_state(&mut Reader::new(&wire)), Err(Errno::ENOMEM)));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        }
        let kms = read_kms_fd_state(&mut Reader::new(&wire)).unwrap();
        let mut proc = Process::new(1);
        let index = proc.ofd_table.create(FileType::CharDevice, wasm_posix_shared::flags::O_RDWR, -9, b"/dev/dri/card0".to_vec());
        proc.ofd_table.get_mut(index).unwrap().dri_state = Some(crate::IoBox::try_new(
            crate::ofd::DriOfdState::Card { dri: crate::ofd::DriFdState::default(), kms: kms.into() }).unwrap());
        {
            let held = crate::io_buffer::IO_MEMORY.usage().0;
            let _limit = crate::io_buffer::test_budget(held);
            crate::dri::drain_pending_flips_for_process(&mut proc, 4, 5, 6);
            let kms = proc.ofd_table.get(index).unwrap().kms().unwrap();
            assert!(kms.pending_flips.is_empty());
            assert_eq!(kms.event_ring.len(), 32);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        drop(proc);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    #[test]
    fn serializer_distinguishes_output_exhaustion_from_plan_admission_and_releases_scratch() {
        let proc = Process::new(69);
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        let mut buffer = alloc::vec![0u8; 65536];
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert_eq!(serialize_fork_state_for_retry(&proc, &mut buffer), Err(SerializationFailure::Resource(Errno::ENOMEM)));
            assert_eq!(serialize_exec_state_for_retry(&proc, &mut buffer), Err(SerializationFailure::Resource(Errno::ENOMEM)));
        }
        assert_eq!(serialize_fork_state_for_retry(&proc, &mut []), Err(SerializationFailure::OutputFull));
        assert_eq!(serialize_exec_state_for_retry(&proc, &mut []), Err(SerializationFailure::OutputFull));
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        let written = serialize_fork_state_for_retry(&proc, &mut buffer).unwrap();
        assert!(written > 0);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        let written = serialize_exec_state_for_retry(&proc, &mut buffer).unwrap();
        assert!(written > 0);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    fn rewrite_total_size(bytes: &mut [u8]) {
        let total_size = u32::try_from(bytes.len()).unwrap();
        bytes[8..12].copy_from_slice(&total_size.to_le_bytes());
    }

    fn install_socket_for_fork(
        proc: &mut Process,
        socket: crate::socket::SocketInfo,
    ) -> usize {
        let socket_index = proc.sockets.alloc(socket);
        let ofd_index = proc.ofd_table.create(
            FileType::Socket,
            wasm_posix_shared::flags::O_RDWR,
            -((socket_index as i64) + 1),
            b"/dev/socket".to_vec(),
        );
        proc.fd_table
            .alloc(OpenFileDescRef(ofd_index), 0)
            .unwrap();
        socket_index
    }

    #[test]
    fn test_roundtrip_default_process() {
        let mut proc = Process::new(1);
        proc.terminal.foreground_pgid = 313;
        proc.record_shm_mapping(0x20000, 17, 4096).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        assert!(written > 12);
        assert_eq!(&buf[0..4], &0x464F524Bu32.to_le_bytes());

        let child = deserialize_fork_state(&buf[..written], 42).unwrap();
        assert!(child.wait_event.is_none());
        assert_eq!(child.pid, 42);
        assert_eq!(child.ppid, proc.pid); // child's ppid is parent's pid
        assert_eq!(child.real_uid(), proc.real_uid());
        assert_eq!(child.real_gid(), proc.real_gid());
        assert_eq!(child.umask, proc.umask);
        assert_eq!(child.nice, proc.nice);
        assert_eq!(child.cwd, proc.cwd);
        assert_eq!(child.signals.pending, 0);
        assert_eq!(child.main_thread_signals.pending, 0);
        assert_eq!(child.terminal.foreground_pgid, 313);
        // The host fork transaction records child attachments only after the
        // corresponding shmat and byte materialization have both succeeded.
        assert!(child.memory.shm_mappings.is_empty());
    }

    #[test]
    fn fork_format_roundtrips_complete_credentials_in_wire_order() {
        let mut proc = Process::new(1);
        proc.install_credentials(Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000]).unwrap(),
        });
        proc.secure_exec = true;
        let mut buf = vec![0u8; 64 * 1024];

        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();

        assert_eq!(u32::from_le_bytes(buf[4..8].try_into().unwrap()), FORK_VERSION);
        let credential_words: Vec<u32> = buf[16..52]
            .chunks_exact(4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        assert_eq!(
            credential_words,
            vec![1000, 2000, 3000, 4000, 5000, 6000, 2, 7000, 8000],
        );
        assert_eq!(u32::from_le_bytes(buf[52..56].try_into().unwrap()), 1);
        // The pointer width follows secure_exec in wire order, and a forked
        // child inherits it: it inherits the address space it describes.
        assert_eq!(u32::from_le_bytes(buf[56..60].try_into().unwrap()), 4);
        assert_eq!(child.pointer_width, 4);
        assert_eq!(child.real_uid(), 1000);
        assert_eq!(child.effective_uid(), 2000);
        assert_eq!(child.saved_uid(), 3000);
        assert_eq!(child.real_gid(), 4000);
        assert_eq!(child.effective_gid(), 5000);
        assert_eq!(child.saved_gid(), 6000);
        assert_eq!(child.supplementary_groups(), &[7000, 8000]);
        assert!(child.secure_exec);
    }

    #[test]
    fn fork_format_roundtrips_zero_and_ngroups_max_groups() {
        for groups in [vec![], (0..32).map(|index| 20_000 + index).collect()] {
            let mut proc = Process::new(1);
            proc.install_credentials(Credentials {
                supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&groups).unwrap(),
                ..Credentials::from_ids(1000, 2000)
            });
            let mut buf = vec![0u8; 64 * 1024];

            let written = serialize_fork_state(&proc, &mut buf).unwrap();
            let child = deserialize_fork_state(&buf[..written], 42).unwrap();

            assert_eq!(child.supplementary_groups(), groups.as_slice());
            assert!(!child.secure_exec);
        }
    }

    #[test]
    fn fork_format_rejects_wrong_version_malformed_groups_and_trailing_bytes() {
        let mut proc = Process::new(1);
        proc.install_credentials(Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[7000, 8000]).unwrap(),
        });
        proc.secure_exec = true;
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();

        for version in [FORK_VERSION - 1, FORK_VERSION + 1] {
            let mut malformed = buf[..written].to_vec();
            malformed[4..8].copy_from_slice(&version.to_le_bytes());
            assert!(deserialize_fork_state(&malformed, 42).is_err());
        }
        for count in [33u32, u32::MAX] {
            let mut malformed = buf[..written].to_vec();
            malformed[40..44].copy_from_slice(&count.to_le_bytes());
            assert!(matches!(
                deserialize_fork_state(&malformed, 42),
                Err(Errno::EINVAL),
            ));
        }
        let mut trailing = buf[..written].to_vec();
        trailing.push(0xa5);
        rewrite_total_size(&mut trailing);
        assert!(matches!(
            deserialize_fork_state(&trailing, 42),
            Err(Errno::EINVAL),
        ));
    }

    #[test]
    fn fork_format_rejects_truncation_at_every_new_credential_field() {
        let mut proc = Process::new(1);
        proc.install_credentials(Credentials {
            ruid: 1000,
            euid: 2000,
            suid: 3000,
            rgid: 4000,
            egid: 5000,
            sgid: 6000,
            supplementary_groups: (0..32).collect(),
        });
        proc.secure_exec = true;
        let mut buf = vec![0u8; 64 * 1024];
        let _written = serialize_fork_state(&proc, &mut buf).unwrap();

        // Header + ppid, then each complete v15 credential field. Every
        // one-byte-short prefix must fail before a Process record is changed.
        let credential_field_ends = (20usize..=44)
            .step_by(4)
            .chain((48usize..=172).step_by(4))
            .chain(core::iter::once(176));
        for end in credential_field_ends {
            let mut truncated = buf[..end - 1].to_vec();
            rewrite_total_size(&mut truncated);
            assert!(
                matches!(deserialize_fork_state(&truncated, 42), Err(Errno::EINVAL),),
                "accepted truncation before credential byte {end}"
            );
        }
    }

    #[test]
    fn exec_format_roundtrips_complete_credentials_and_image_facts() {
        let mut proc = Process::new(1);
        proc.install_credentials(Credentials {
            ruid: 101,
            euid: 202,
            suid: 303,
            rgid: 404,
            egid: 505,
            sgid: 606,
            supplementary_groups: crate::credentials::SupplementaryGroups::copy_from(&[707, 808, 909]).unwrap(),
        });
        proc.secure_exec = true;
        let mut buf = vec![0u8; 64 * 1024];

        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let restored = deserialize_exec_state(&buf[..written], proc.pid).unwrap();

        assert_eq!(restored.credentials(), proc.credentials());
        assert!(restored.secure_exec);
    }

    #[test]
    fn exec_format_rejects_wrong_version_truncation_and_trailing_bytes() {
        let mut proc = Process::new(1);
        proc.install_credentials(Credentials {
            ruid: 101,
            euid: 202,
            suid: 303,
            rgid: 404,
            egid: 505,
            sgid: 606,
            supplementary_groups: (0..32).collect(),
        });
        proc.secure_exec = true;
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();

        for version in [FORK_VERSION - 1, FORK_VERSION + 1] {
            let mut malformed = buf[..written].to_vec();
            malformed[4..8].copy_from_slice(&version.to_le_bytes());
            assert!(matches!(
                deserialize_exec_state(&malformed, proc.pid),
                Err(Errno::EINVAL),
            ));
        }

        for count in [33u32, u32::MAX] {
            let mut malformed = buf[..written].to_vec();
            malformed[40..44].copy_from_slice(&count.to_le_bytes());
            assert!(matches!(
                deserialize_exec_state(&malformed, proc.pid),
                Err(Errno::EINVAL),
            ));
        }

        let credential_field_ends = (20usize..=44)
            .step_by(4)
            .chain((48usize..=172).step_by(4))
            .chain(core::iter::once(176));
        for end in credential_field_ends {
            let mut truncated = buf[..end - 1].to_vec();
            rewrite_total_size(&mut truncated);
            assert!(
                matches!(
                    deserialize_exec_state(&truncated, proc.pid),
                    Err(Errno::EINVAL),
                ),
                "accepted exec truncation before credential byte {end}"
            );
        }

        let mut trailing = buf[..written].to_vec();
        trailing.push(0xa5);
        rewrite_total_size(&mut trailing);
        assert!(matches!(
            deserialize_exec_state(&trailing, proc.pid),
            Err(Errno::EINVAL),
        ));
    }

    #[test]
    fn test_roundtrip_with_environment() {
        let mut proc = Process::new(1);
        proc.environ.try_push(&b"HOME=/home/test".to_vec()).unwrap();
        proc.environ.try_push(&b"PATH=/usr/bin".to_vec()).unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 2).unwrap();

        assert_eq!(child.environ.len(), 2);
        assert_eq!(child.environ[0], b"HOME=/home/test");
        assert_eq!(child.environ[1], b"PATH=/usr/bin");
    }

    #[test]
    fn test_roundtrip_with_fds() {
        let proc = Process::new(1);
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 3).unwrap();

        assert!(child.fd_table.get(0).is_ok());
        assert!(child.fd_table.get(1).is_ok());
        assert!(child.fd_table.get(2).is_ok());
        assert!(child.fd_table.get(3).is_err());
    }

    #[test]
    fn fork_roundtrip_reopens_directory_at_the_serialized_cookie() {
        let mut parent = Process::new(1);
        let ofd_idx = parent.ofd_table.create(
            FileType::Directory,
            wasm_posix_shared::flags::O_RDONLY,
            700,
            b"/dir".to_vec(),
        );
        parent.fd_table.alloc(OpenFileDescRef(ofd_idx), 0).unwrap();
        {
            let ofd = parent.ofd_table.get_mut(ofd_idx).unwrap();
            ofd.set_directory_offset(4);
            ofd.dir_host_handle = 701;
            ofd.dir_synth_state = 2;
            ofd.dir_entry_offset = 4;
            ofd.dir_pending_entry = Some(crate::ofd::PendingDirEntry::new(55, 8, b"pending").unwrap());
        }

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&parent, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 2).unwrap();

        let inherited = child.ofd_table.get(ofd_idx).unwrap();
        assert_eq!(inherited.offset(), 4);
        assert_eq!(inherited.dir_entry_offset, 4);
        assert_eq!(inherited.dir_synth_state, 2);
        assert_eq!(inherited.dir_host_handle, -1);
        assert!(inherited.dir_pending_entry.is_none());

        let parent_ofd = parent.ofd_table.get(ofd_idx).unwrap();
        assert_eq!(parent_ofd.dir_host_handle, 701);
        assert_eq!(
            parent_ofd.dir_pending_entry.as_ref().unwrap().name(),
            b"pending"
        );
    }

    #[test]
    fn fork_and_exec_preserve_ofd_and_file_identities() {
        let mut proc = Process::new(1);
        let host_idx = proc
            .ofd_table
            .create(FileType::Regular, 0, 100, b"/host-backed".to_vec());
        let host_ofd_id = proc.ofd_table.get(host_idx).unwrap().ofd_id;
        let host_file_id = FileId::Host {
            dev: 0x1234_5678_9abc_def0,
            ino: 0xfedc_ba98_7654_3210,
        };
        proc.ofd_table.get_mut(host_idx).unwrap().file_id = Some(host_file_id);
        proc.fd_table.alloc(OpenFileDescRef(host_idx), 0).unwrap();

        let kernel_idx =
            proc.ofd_table
                .create(FileType::MemFd, 0, -100, b"memfd:identity".to_vec());
        let kernel_ofd_id = proc.ofd_table.get(kernel_idx).unwrap().ofd_id;
        let kernel_file_id = FileId::Kernel {
            kind: KernelFileKind::MemFd,
            object_id: 0x1020_3040_5060_7080,
        };
        proc.ofd_table.get_mut(kernel_idx).unwrap().file_id = Some(kernel_file_id);
        proc.fd_table.alloc(OpenFileDescRef(kernel_idx), 0).unwrap();

        let mut fork_buf = vec![0u8; 64 * 1024];
        let fork_written = serialize_fork_state(&proc, &mut fork_buf).unwrap();
        let child = deserialize_fork_state(&fork_buf[..fork_written], 42).unwrap();
        assert_eq!(child.ofd_table.get(host_idx).unwrap().ofd_id, host_ofd_id);
        assert_eq!(
            child.ofd_table.get(host_idx).unwrap().file_id,
            Some(host_file_id)
        );
        assert_eq!(
            child.ofd_table.get(kernel_idx).unwrap().ofd_id,
            kernel_ofd_id
        );
        assert_eq!(
            child.ofd_table.get(kernel_idx).unwrap().file_id,
            Some(kernel_file_id)
        );

        let mut exec_buf = vec![0u8; 64 * 1024];
        let exec_written = serialize_exec_state(&proc, &mut exec_buf).unwrap();
        let replacement = deserialize_exec_state(&exec_buf[..exec_written], proc.pid).unwrap();
        assert_eq!(
            replacement.ofd_table.get(host_idx).unwrap().ofd_id,
            host_ofd_id
        );
        assert_eq!(
            replacement.ofd_table.get(host_idx).unwrap().file_id,
            Some(host_file_id)
        );
        assert_eq!(
            replacement.ofd_table.get(kernel_idx).unwrap().ofd_id,
            kernel_ofd_id
        );
        assert_eq!(
            replacement.ofd_table.get(kernel_idx).unwrap().file_id,
            Some(kernel_file_id)
        );
    }

    #[test]
    fn test_roundtrip_with_custom_cwd() {
        let mut proc = Process::new(1);
        proc.cwd = crate::ofd::OfdPath::copy_from(&b"/home/user/project".to_vec()).unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 4).unwrap();
        assert_eq!(child.cwd, b"/home/user/project");
    }

    #[test]
    fn test_roundtrip_signal_handlers() {
        let mut proc = Process::new(1);
        proc.signals.set_handler(2, SignalHandler::Ignore).unwrap();
        proc.signals
            .set_handler(15, SignalHandler::Handler(42))
            .unwrap();
        proc.signals.blocked = 0x0000_0004;
        proc.main_thread_signals.raise(25);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 5).unwrap();

        assert_eq!(child.signals.get_handler(2), SignalHandler::Ignore);
        assert_eq!(child.signals.get_handler(15), SignalHandler::Handler(42));
        assert_eq!(child.signals.blocked, 0x0000_0004);
        assert_eq!(child.signals.pending, 0);
        assert_eq!(child.main_thread_signals.pending, 0);
        assert_ne!(proc.main_thread_signals.pending, 0);
    }

    #[test]
    fn test_roundtrip_rlimits() {
        let mut proc = Process::new(1);
        proc.rlimits[7] = [512, 1024];

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 6).unwrap();

        assert_eq!(child.rlimits[7], [512, 1024]);
    }

    #[test]
    fn test_fork_exec_params_roundtrip() {
        use crate::process::FdAction;
        let mut proc = Process::new(1);
        proc.fork_exec_path = Some(crate::IoBuffer::copy_from(b"/usr/bin/echo").unwrap());
        proc.fork_exec_argv = Some(crate::process::ProcessStrings::copy_from(&[b"echo".as_slice(), b"hello".as_slice(), b"world".as_slice()]).unwrap());
        proc.fork_fd_actions = crate::IoBuffer::try_adopt(vec![
            FdAction::Close { fd: 3 },
            FdAction::Dup2 {
                old_fd: 4,
                new_fd: 1,
            },
            FdAction::Close { fd: 4 },
        ]).unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();

        assert!(child.fork_child);
        assert_eq!(
            child.fork_exec_path.as_deref(),
            Some(b"/usr/bin/echo".as_slice())
        );
        let argv = child.fork_exec_argv.unwrap();
        assert_eq!(argv.len(), 3);
        assert_eq!(argv[0], b"echo");
        assert_eq!(argv[1], b"hello");
        assert_eq!(argv[2], b"world");
        assert_eq!(child.fork_fd_actions.len(), 3);
        match &child.fork_fd_actions[0] {
            FdAction::Close { fd } => assert_eq!(*fd, 3),
            _ => panic!("expected Close"),
        }
        match &child.fork_fd_actions[1] {
            FdAction::Dup2 { old_fd, new_fd } => {
                assert_eq!(*old_fd, 4);
                assert_eq!(*new_fd, 1);
            }
            _ => panic!("expected Dup2"),
        }
    }

    #[test]
    fn test_buffer_too_small() {
        let proc = Process::new(1);
        let mut buf = vec![0u8; 8];
        let result = serialize_fork_state(&proc, &mut buf);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_magic() {
        let buf = [0u8; 64];
        let result = deserialize_fork_state(&buf, 1);
        assert!(result.is_err());
    }

    // ── Exec tests ──────────────────────────────────────────────────────────

    #[test]
    fn test_exec_roundtrip_default_process() {
        let mut proc = Process::new(1);
        proc.terminal.foreground_pgid = 919;
        proc.record_shm_mapping(0x20000, 17, 4096).unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        assert!(written > 12);
        assert_eq!(&buf[0..4], &0x45584543u32.to_le_bytes()); // EXEC magic

        let restored = deserialize_exec_state(&buf[..written], 1).unwrap();
        assert_eq!(restored.pid, 1);
        assert_eq!(restored.ppid, 0); // default ppid
        assert_eq!(restored.signals.pending, 0);
        assert_eq!(restored.main_thread_signals.pending, 0);
        assert_eq!(restored.terminal.foreground_pgid, 919);
        assert!(restored.memory.shm_mappings.is_empty());
    }

    #[test]
    fn test_exec_preserves_main_directed_queue_separately() {
        let mut proc = Process::new(1);
        proc.main_thread_signals.raise(25);
        proc.main_thread_signals.raise_with_value(32, 101);
        proc.main_thread_signals
            .raise_with_metadata(32, 0x0123_4567_89ab_cdef, -1, 77, 88);
        proc.main_thread_signals.raise_timer(10, 303, 7);

        let serialized = serialize_exec_state_with_growing_buffer(&proc).unwrap();
        let mut restored = deserialize_exec_state(&serialized, proc.pid).unwrap();

        assert_eq!(restored.signals.pending, 0);
        assert!(restored.main_thread_signals.pending != 0);
        assert!(!restored.main_thread_signals.is_pending(10));
        assert_eq!(restored.main_thread_signals.consume_one(25), Some((0, 0)));
        assert_eq!(
            restored.main_thread_signals.consume_one(32),
            Some((101, -1))
        );
        let full_width = restored.main_thread_signals.consume_one_info(32);
        assert_eq!(full_width.si_value_bits, 0x0123_4567_89ab_cdef);
        assert_eq!(full_width.si_code, -1);
        assert_eq!((full_width.sender_pid, full_width.sender_uid), (77, 88));
        assert_eq!(restored.main_thread_signals.pending, 0);
    }

    #[test]
    fn test_exec_rejects_oversized_main_directed_queue() {
        let mut proc = Process::new(1);
        for value in 0..=MAX_DIRECTED_SIGNAL_QUEUE {
            assert!(proc.main_thread_signals.raise_with_value(32, value as u64));
        }

        assert_eq!(
            serialize_exec_state_with_growing_buffer(&proc),
            Err(Errno::E2BIG)
        );
    }

    #[test]
    fn test_exec_state_grows_for_large_environment() {
        let mut proc = Process::new(1);
        proc.environ = (0..1200)
            .map(|_| {
                let mut var = b"KDE_LONG_ENV=".to_vec();
                var.extend(core::iter::repeat_n(b'x', 80));
                var
            })
            .collect();

        let mut old_limit_buf = alloc::vec![0u8; INITIAL_EXEC_STATE_BUFFER_LEN];
        assert_eq!(
            serialize_exec_state(&proc, &mut old_limit_buf),
            Err(Errno::ENOMEM),
        );

        let serialized = serialize_exec_state_with_growing_buffer(&proc).unwrap();
        assert!(serialized.len() > INITIAL_EXEC_STATE_BUFFER_LEN);
        let restored = deserialize_exec_state(&serialized, 1).unwrap();
        assert_eq!(restored.environ, proc.environ);
    }

    #[test]
    fn test_exec_state_filters_cloexec_fds() {
        use wasm_posix_shared::fd_flags::FD_CLOEXEC;
        let mut proc = Process::new(1);
        // fd 3 with CLOEXEC
        let ofd_ref = proc.ofd_table.create(
            crate::ofd::FileType::Regular,
            0,
            100,
            b"/test/cloexec".to_vec(),
        );
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_ref), FD_CLOEXEC)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let restored = deserialize_exec_state(&buf[..written], 1).unwrap();
        // fd 3 should be gone (CLOEXEC)
        assert!(restored.fd_table.get(3).is_err());
        // fds 0,1,2 should still exist
        assert!(restored.fd_table.get(0).is_ok());
    }

    #[test]
    fn exec_recomputes_ofd_ref_count_after_filtering_cloexec_alias() {
        use wasm_posix_shared::fd_flags::FD_CLOEXEC;

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::Regular,
            0,
            100,
            b"/test/aliased".to_vec(),
        );
        let retained_fd = proc
            .fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();
        proc.ofd_table.inc_ref(ofd_idx);
        let cloexec_fd = proc
            .fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), FD_CLOEXEC)
            .unwrap();
        assert_eq!(proc.ofd_table.get(ofd_idx).unwrap().ref_count, 2);

        let serialized = serialize_exec_state_with_growing_buffer(&proc).unwrap();
        let restored = deserialize_exec_state(&serialized, proc.pid).unwrap();
        assert!(restored.fd_table.get(retained_fd).is_ok());
        assert!(restored.fd_table.get(cloexec_fd).is_err());
        assert_eq!(restored.ofd_table.get(ofd_idx).unwrap().ref_count, 1);
    }

    #[test]
    fn test_exec_state_resets_caught_handler_preserves_ignore() {
        let mut proc = Process::new(1);
        proc.signals.set_handler(2, SignalHandler::Ignore).unwrap(); // SIGINT -> IGN
        proc.signals
            .set_handler(15, SignalHandler::Handler(42))
            .unwrap(); // SIGTERM -> caught

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let restored = deserialize_exec_state(&buf[..written], 1).unwrap();

        assert_eq!(restored.signals.get_handler(2), SignalHandler::Ignore); // preserved
        assert_eq!(restored.signals.get_handler(15), SignalHandler::Default); // reset
    }

    #[test]
    fn test_exec_state_preserves_pending_signals() {
        let mut proc = Process::new(1);
        proc.signals.raise(2); // SIGINT pending
        proc.signals.raise(15); // SIGTERM pending

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let restored = deserialize_exec_state(&buf[..written], 1).unwrap();

        assert!(restored.signals.is_pending(2));
        assert!(restored.signals.is_pending(15));
    }

    #[test]
    fn test_exec_preserves_ppid() {
        let mut proc = Process::new(5);
        proc.ppid = 3;

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let restored = deserialize_exec_state(&buf[..written], 5).unwrap();

        assert_eq!(restored.ppid, 3); // ppid preserved
    }

    #[test]
    fn test_fork_inherits_program_break() {
        let mut proc = Process::new(1);
        proc.memory.set_brk(0x02000000); // move brk past default

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();

        assert_eq!(child.memory.get_brk(), 0x02000000);
    }

    #[test]
    fn test_fork_roundtrips_connected_wildcard_udp_source() {
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};
        let mut proc = Process::new(1);
        let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 17);
        socket.state = SocketState::Connected;
        socket.bind_port = 41000;
        socket.peer_addr = [10, 89, 0, 2];
        socket.peer_port = 42000;
        socket.udp_source_addr = Some([10, 89, 0, 1]);
        let socket_idx = install_socket_for_fork(&mut proc, socket);
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();
        let inherited = child.sockets.get(socket_idx).unwrap();
        assert_eq!(inherited.bind_addr, [0; 4]);
        assert_eq!(inherited.udp_source_addr, Some([10, 89, 0, 1]));
        assert_eq!(inherited.peer_addr, [10, 89, 0, 2]);
        assert_eq!(inherited.state, SocketState::Connected);
    }

    #[test]
    fn test_fork_roundtrips_durable_ipv6_and_multicast_socket_state() {
        use crate::socket::{
            Ipv4MulticastMembership, SocketDomain, SocketInfo, SocketState, SocketType,
        };

        let mut proc = Process::new(1);
        let mut socket = SocketInfo::new(SocketDomain::Inet6, SocketType::Dgram, 17);
        let mut bind_addr6 = [0u8; 16];
        bind_addr6[..4].copy_from_slice(&[0x20, 0x01, 0x0d, 0xb8]);
        bind_addr6[15] = 1;
        let mut peer_addr6 = bind_addr6;
        peer_addr6[15] = 2;
        socket.state = SocketState::Connected;
        socket.bind_addr6 = bind_addr6;
        socket.peer_addr6 = peer_addr6;
        socket.bind_port = 41000;
        socket.peer_port = 42000;
        socket.linger_onoff = 1;
        socket.linger_seconds = 30;
        socket.recv_timeout_us = 1_250_000;
        socket.send_timeout_us = 2_500_000;
        socket.bind_device = Some(crate::IoBuffer::copy_from(b"lo").unwrap());
        socket.tcp_congestion = crate::IoBuffer::copy_from(b"reno").unwrap();
        socket.ipv4_multicast_memberships = crate::IoBuffer::try_adopt(vec![
            Ipv4MulticastMembership {
                group: [239, 1, 2, 3],
                interface_addr: [127, 0, 0, 1],
                any_source: true,
                blocked_sources: crate::IoBuffer::try_adopt(vec![[127, 0, 0, 9], [127, 0, 0, 10]]).unwrap(),
                included_sources: crate::IoBuffer::try_adopt(vec![]).unwrap(),
            },
            Ipv4MulticastMembership {
                group: [232, 4, 5, 6],
                interface_addr: [10, 88, 0, 2],
                any_source: false,
                blocked_sources: crate::IoBuffer::try_adopt(vec![]).unwrap(),
                included_sources: crate::IoBuffer::try_adopt(vec![[10, 88, 0, 3], [10, 88, 0, 4]]).unwrap(),
            },
        ]).unwrap();
        socket.peer_cred = Some(crate::socket::PeerCred { pid: 7, uid: 1000, gid: 100 });
        let socket_idx = install_socket_for_fork(&mut proc, socket);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();
        let inherited = child.sockets.get(socket_idx).unwrap();

        assert_eq!(inherited.state, SocketState::Connected);
        // SO_PEERCRED belongs to the connection: the child still reports the
        // peer the parent connected to, not itself.
        assert_eq!(
            inherited.peer_cred,
            Some(crate::socket::PeerCred { pid: 7, uid: 1000, gid: 100 }),
        );
        assert_eq!(inherited.bind_addr6, bind_addr6);
        assert_eq!(inherited.peer_addr6, peer_addr6);
        assert_eq!(inherited.bind_port, 41000);
        assert_eq!(inherited.peer_port, 42000);
        assert_eq!((inherited.linger_onoff, inherited.linger_seconds), (1, 30));
        assert_eq!(inherited.recv_timeout_us, 1_250_000);
        assert_eq!(inherited.send_timeout_us, 2_500_000);
        assert_eq!(inherited.bind_device.as_deref(), Some(b"lo".as_slice()));
        assert_eq!(inherited.tcp_congestion, b"reno");
        assert_eq!(
            inherited.ipv4_multicast_memberships,
            vec![
                Ipv4MulticastMembership {
                    group: [239, 1, 2, 3],
                    interface_addr: [127, 0, 0, 1],
                    any_source: true,
                    blocked_sources: crate::IoBuffer::try_adopt(vec![[127, 0, 0, 9], [127, 0, 0, 10]]).unwrap(),
                    included_sources: crate::IoBuffer::try_adopt(vec![]).unwrap(),
                },
                Ipv4MulticastMembership {
                    group: [232, 4, 5, 6],
                    interface_addr: [10, 88, 0, 2],
                    any_source: false,
                    blocked_sources: crate::IoBuffer::try_adopt(vec![]).unwrap(),
                    included_sources: crate::IoBuffer::try_adopt(vec![[10, 88, 0, 3], [10, 88, 0, 4]]).unwrap(),
                },
            ]
        );
    }

    #[test]
    fn test_fork_roundtrips_netlink_socket_port_and_groups() {
        use crate::socket::{SocketDomain, SocketInfo, SocketState, SocketType};

        let mut proc = Process::new(1);
        let mut socket = SocketInfo::new(
            SocketDomain::Netlink,
            SocketType::Raw,
            crate::netlink::NETLINK_KOBJECT_UEVENT,
        );
        socket.state = SocketState::Bound;
        socket.netlink_port = 42;
        socket.netlink_groups = 4;
        let socket_idx = install_socket_for_fork(&mut proc, socket);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 43).unwrap();
        let inherited = child.sockets.get(socket_idx).unwrap();

        assert_eq!(inherited.domain, SocketDomain::Netlink);
        assert_eq!(inherited.sock_type, SocketType::Raw);
        assert_eq!(inherited.protocol, crate::netlink::NETLINK_KOBJECT_UEVENT);
        assert_eq!(inherited.state, SocketState::Bound);
        assert_eq!((inherited.netlink_port, inherited.netlink_groups), (42, 4));
    }

    #[test]
    fn test_durable_socket_state_rejects_oversized_strings_and_sources() {
        use crate::socket::{Ipv4MulticastMembership, SocketDomain, SocketInfo, SocketType};

        let mut proc = Process::new(1);
        let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 17);
        socket.bind_device = Some(crate::IoBuffer::try_adopt(vec![b'x'; MAX_SOCKET_STRING_LEN + 1]).unwrap());
        install_socket_for_fork(&mut proc, socket);
        let mut buf = vec![0u8; 64 * 1024];
        assert_eq!(serialize_fork_state(&proc, &mut buf), Err(Errno::EINVAL));

        let mut proc = Process::new(1);
        let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 17);
        socket.ipv4_multicast_memberships = crate::IoBuffer::try_adopt(vec![Ipv4MulticastMembership {
            group: [239, 1, 2, 3],
            interface_addr: [127, 0, 0, 1],
            any_source: true,
            blocked_sources: crate::IoBuffer::try_adopt(vec![[127, 0, 0, 2]; MAX_IPV4_MULTICAST_SOURCES + 1]).unwrap(),
            included_sources: crate::IoBuffer::try_adopt(vec![]).unwrap(),
        }]).unwrap();
        install_socket_for_fork(&mut proc, socket);
        assert_eq!(serialize_fork_state(&proc, &mut buf), Err(Errno::EINVAL));
    }

    #[test]
    fn test_durable_socket_state_rejects_malformed_encoded_lengths() {
        use crate::socket::{SocketDomain, SocketInfo, SocketType};

        let mut encoded = [0u8; 64];
        let mut writer = Writer::new(&mut encoded);
        writer.write_bytes(&[0; 16]).unwrap(); // bind_addr6
        writer.write_bytes(&[0; 16]).unwrap(); // peer_addr6
        writer.write_i32(0).unwrap(); // linger_onoff
        writer.write_i32(0).unwrap(); // linger_seconds
        writer.write_u64(0).unwrap(); // recv_timeout_us
        writer.write_u64(0).unwrap(); // send_timeout_us
        writer
            .write_u32((MAX_SOCKET_STRING_LEN + 1) as u32)
            .unwrap();
        let written = writer.pos;

        let mut reader = Reader::new(&encoded[..written]);
        let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 17);
        assert_eq!(
            read_durable_socket_state(&mut reader, &mut socket),
            Err(Errno::EINVAL)
        );
    }

    #[test]
    fn test_fork_inherits_compact_memory_layout() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(1);
        let brk_base = 0x00200000;
        proc.memory.set_brk_base(brk_base);
        proc.memory.set_max_addr(0x00800000);
        proc.memory.set_mmap_base(brk_base);

        let first = proc.memory.mmap_anonymous(
            0,
            0x10000,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
        );
        assert_eq!(first, brk_base);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let mut child = deserialize_fork_state(&buf[..written], 42).unwrap();

        assert_eq!(child.memory.get_brk(), brk_base);
        assert_eq!(child.memory.set_brk(brk_base + 0x10000), brk_base);

        let protected = child.memory.mmap_anonymous(
            brk_base - 0x10000,
            0x10000,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED,
        );
        assert_eq!(protected, MAP_FAILED);

        let next = child.memory.mmap_anonymous(
            0,
            0x10000,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
        );
        assert_eq!(next, brk_base + 0x10000);
    }

    #[test]
    fn fork_inherits_more_mappings_than_a_heap_grown_in_pages_needs() {
        use wasm_posix_shared::mmap::*;
        // A program that grows its heap one 64 KiB page at a time holds one
        // mapping per page, 4,096 of them at 256 MiB.
        const COUNT: usize = 6000;
        let mut proc = Process::new(1);
        for _ in 0..COUNT {
            let addr = proc.memory.mmap_anonymous(0, 0x10000, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
            assert_ne!(addr, MAP_FAILED);
        }
        let mut buf = vec![0u8; 256 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 2).unwrap();
        assert_eq!(child.memory.mappings(), proc.memory.mappings());

        // A count the state cannot hold is still refused before allocating.
        let truncated = &buf[..written - COUNT * 16];
        assert!(deserialize_fork_state(truncated, 2).is_err());
    }

    #[test]
    fn test_fork_inherits_mmap_mappings() {
        use wasm_posix_shared::mmap::*;
        let mut proc = Process::new(1);
        // Parent has several mmap allocations
        let a1 = proc.memory.mmap_anonymous(
            0,
            0x10000,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
        );
        let a2 = proc
            .memory
            .mmap_anonymous(0, 0x20000, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS);
        let a3 = proc.memory.mmap_anonymous(
            0,
            0x30000,
            PROT_READ | PROT_WRITE | PROT_EXEC,
            MAP_PRIVATE | MAP_ANONYMOUS,
        );
        assert_ne!(a1, MAP_FAILED);
        assert_ne!(a2, MAP_FAILED);
        assert_ne!(a3, MAP_FAILED);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let mut child = deserialize_fork_state(&buf[..written], 42).unwrap();

        // Child must inherit all parent's mmap mappings
        let child_mappings = child.memory.mappings();
        assert_eq!(child_mappings.len(), 3);
        assert_eq!(child_mappings[0].addr, a1);
        assert_eq!(child_mappings[0].len, 0x10000);
        assert_eq!(child_mappings[1].addr, a2);
        assert_eq!(child_mappings[1].len, 0x20000);
        assert_eq!(child_mappings[2].addr, a3);
        assert_eq!(child_mappings[2].len, 0x30000);

        // Child's next mmap must NOT overlap parent's regions
        let a4 = child.memory.mmap_anonymous(
            0,
            0x10000,
            PROT_READ | PROT_WRITE,
            MAP_PRIVATE | MAP_ANONYMOUS,
        );
        assert_ne!(a4, MAP_FAILED);
        assert!(
            a4 >= a3 + 0x30000,
            "child mmap at {:#x} overlaps parent mapping at {:#x}",
            a4,
            a3
        );
    }

    #[test]
    fn test_fork_from_main_treats_parent_pthread_slots_as_free_memory() {
        use wasm_posix_shared::mmap::*;

        let mut proc = Process::new(1);
        let slot_len = 0x40000;
        let first = proc.memory.reserve_host_region(slot_len);
        let second = proc.memory.reserve_host_region(slot_len);
        assert_ne!(first, wasm_posix_shared::mmap::MAP_FAILED);
        assert_ne!(second, wasm_posix_shared::mmap::MAP_FAILED);
        assert_eq!(proc.memory.reserved_regions().len(), 2);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let mut child = deserialize_fork_state(&buf[..written], 42).unwrap();

        // POSIX fork resumes only the calling thread. Parent pthread slots
        // are process-memory bytes in the child, not automatically-live host
        // reservations. The host installs one exact caller-slot reservation
        // separately for fork-from-pthread children.
        assert!(child.memory.reserved_regions().is_empty());
        assert!(child.memory.can_grow_at(first, slot_len));
        assert!(child.memory.can_grow_at(second, slot_len));

        let fixed_anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        assert_eq!(
            child
                .memory
                .mmap_anonymous(first, slot_len, PROT_READ | PROT_WRITE, fixed_anon),
            first
        );
        assert_eq!(
            child
                .memory
                .mmap_anonymous(second, slot_len, PROT_READ | PROT_WRITE, fixed_anon),
            second
        );
    }

    #[test]
    fn test_fork_from_pthread_retains_only_caller_slot() {
        use wasm_posix_shared::mmap::*;

        let mut proc = Process::new(1);
        let slot_len = 0x40000;
        let first = proc.memory.reserve_host_region(slot_len);
        let caller = proc.memory.reserve_host_region(slot_len);
        let third = proc.memory.reserve_host_region(slot_len);
        assert_ne!(first, MAP_FAILED);
        assert_ne!(caller, MAP_FAILED);
        assert_ne!(third, MAP_FAILED);
        assert_eq!(proc.memory.reserved_regions().len(), 3);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let mut child = deserialize_fork_state(&buf[..written], 42).unwrap();

        // A fork does not inherit the parent's dynamic reservations.
        // For fork-from-pthread, the host then retains only the caller slot
        // (`fork_start::reserve`).
        assert!(child.memory.reserved_regions().is_empty());
        assert_eq!(
            child.memory.reserve_host_region_at(caller, slot_len),
            caller
        );
        assert_eq!(child.memory.reserved_regions().len(), 1);
        assert!(child.memory.overlaps_host_reserved_region(caller, slot_len));

        assert!(child.memory.can_grow_at(first, slot_len));
        assert!(!child.memory.can_grow_at(caller, slot_len));
        assert!(child.memory.can_grow_at(third, slot_len));

        let fixed_anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED;
        assert_eq!(
            child
                .memory
                .mmap_anonymous(caller, slot_len, PROT_READ | PROT_WRITE, fixed_anon),
            MAP_FAILED
        );
        assert_eq!(
            child
                .memory
                .mmap_anonymous(first, slot_len, PROT_READ | PROT_WRITE, fixed_anon),
            first
        );
        assert_eq!(
            child
                .memory
                .mmap_anonymous(third, slot_len, PROT_READ | PROT_WRITE, fixed_anon),
            third
        );
    }

    #[test]
    fn test_exec_resets_program_break() {
        // POSIX/Linux: exec resets the program break. The commit installs the
        // new program's layout (`process_layout`), so its malloc gets a value above its data + stack
        // region instead of inheriting an arbitrary value from the prior
        // program (which could land inside the new program's stack region
        // when the new program has a larger data section).
        let mut proc = Process::new(1);
        proc.memory.set_brk(0x02000000);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let child = deserialize_exec_state(&buf[..written], 1).unwrap();

        // The fallback of a new address space, until a layout is installed.
        let default_brk = {
            let m = crate::memory::MemoryManager::new();
            m.get_brk()
        };
        assert_eq!(child.memory.get_brk(), default_brk);
        assert_ne!(child.memory.get_brk(), 0x02000000);
    }

    #[test]
    fn test_fork_does_not_inherit_threads() {
        use crate::process::ThreadInfo;
        let mut proc = Process::new(1);
        // Parent has 2 threads
        let t1 = 2;
        let t2 = 3;
        proc.add_thread(ThreadInfo::new(t1, 0, 0x1000, 0));
        proc.add_thread(ThreadInfo::new(t2, 0, 0x2000, 0));
        assert_eq!(proc.threads.len(), 2);

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 42).unwrap();

        // POSIX: child has a single thread (the calling thread)
        assert_eq!(child.threads.len(), 0);
    }

    #[test]
    fn test_exec_resets_threads() {
        use crate::process::ThreadInfo;
        let mut proc = Process::new(1);
        let t1 = 2;
        proc.add_thread(ThreadInfo::new(t1, 0, 0x1000, 0));

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let child = deserialize_exec_state(&buf[..written], 1).unwrap();

        assert_eq!(child.threads.len(), 0);
    }

    #[test]
    fn test_deserialize_rejects_huge_env_count() {
        // Craft a minimal valid fork buffer then set env_count to u32::MAX
        let proc = Process::new(1);
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();

        // Find env_count field and set it to a huge value.
        // The env_count immediately follows the OFD table. For an empty
        // process, it's at a known offset. We'll just set the field that
        // was serialized as 0 to 0xFFFFFFFF and expect EINVAL.
        let mut tampered = buf[..written].to_vec();
        // Search for env_count (currently 0) by scanning after OFD section.
        // Simpler approach: just corrupt the entire buffer to trigger bounds.
        // Set bytes at offset 12 (total_size) to a huge value won't help...
        // Instead, craft a buffer with correct header but malicious counts.
        let mut w = Writer::new(&mut tampered);
        w.write_u32(FORK_MAGIC).unwrap();
        w.write_u32(FORK_VERSION).unwrap();
        w.write_u32(0).unwrap(); // total_size (ignored on read)
        // Scalars: ppid, uid, gid, euid, egid, pgid, sid, umask, nice,
        // is_session_leader.
        for _ in 0..10 {
            w.write_u32(0).unwrap();
        }
        // Signal: blocked + handler_count=0
        w.write_u64(0).unwrap();
        w.write_u32(0).unwrap();
        // FD table: max_fds=1024, fd_count=0
        w.write_u32(1024).unwrap();
        w.write_u32(0).unwrap();
        // OFD table: ofd_count=0
        w.write_u32(0).unwrap();
        // Environment: env_count = 0xFFFFFFFF (huge!)
        w.write_u32(0xFFFFFFFF).unwrap();
        let pos = w.pos;
        let result = deserialize_fork_state(&tampered[..pos], 42);
        assert!(result.is_err());
    }

    #[test]
    fn test_deserialize_rejects_huge_path_len() {
        let mut buf = vec![0u8; 256];
        let mut w = Writer::new(&mut buf);
        w.write_u32(FORK_MAGIC).unwrap();
        w.write_u32(FORK_VERSION).unwrap();
        w.write_u32(0).unwrap();
        for _ in 0..10 {
            w.write_u32(0).unwrap();
        }
        w.write_u64(0).unwrap();
        w.write_u32(0).unwrap(); // handler_count
        w.write_u32(1024).unwrap(); // max_fds
        w.write_u32(0).unwrap(); // fd_count
        // OFD table: 1 entry with huge path
        w.write_u32(1).unwrap(); // ofd_count
        w.write_u32(0).unwrap(); // index
        w.write_u64(1).unwrap(); // ofd_id (zero is reserved)
        w.write_u8(FILE_ID_NONE).unwrap(); // no cached FileId
        w.write_u32(0).unwrap(); // file_type = Regular
        w.write_u32(0).unwrap(); // status_flags
        w.write_i64(0).unwrap(); // host_handle
        w.write_i64(0).unwrap(); // offset
        w.write_u32(1).unwrap(); // ref_count
        w.write_u32(0x10000000).unwrap(); // path_len = 256MB (over MAX_PATH_LEN)
        let pos = w.pos;
        let result = deserialize_fork_state(&buf[..pos], 42);
        assert!(result.is_err());
    }

    // ── DRI fork inheritance tests ─────────────────────────────────────────

    fn install_render_node_ofd_with_handles(
        proc: &mut Process,
        path: &[u8],
        host_handle: i64,
        handles: &[(u32, crate::dri::BoId)],
    ) -> usize {
        use crate::ofd::{DriFdState, DriOfdState};
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            host_handle,
            path.to_vec(),
        );
        let dri = DriFdState::default();
        for &(h, bo) in handles {
            dri.gem.borrow_mut().handles.insert(h, bo);
        }
        dri.gem.borrow_mut().next_handle = handles.iter().map(|(h, _)| *h).max().unwrap_or(0) + 1;
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::RenderNode(dri)));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();
        ofd_idx
    }

    #[test]
    fn fork_preserves_render_node_handles_and_increfs_bos() {
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();
        let bo_a = crate::dri::with_registry(|r| r.alloc(64, 64, 32).id);
        let bo_b = crate::dri::with_registry(|r| r.alloc(32, 32, 32).id);
        // refcount = 1 each from `alloc`.

        let mut proc = Process::new(1);
        let ofd_idx = install_render_node_ofd_with_handles(
            &mut proc,
            b"/dev/dri/renderD128",
            -8,
            &[(1, bo_a), (2, bo_b)],
        );

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 99).unwrap();

        // Both bos now have refcount = 2 (parent + child).
        for &bo in &[bo_a, bo_b] {
            assert_eq!(
                crate::dri::with_registry(|r| r.get(bo).map(|b| b.refcount)),
                Some(2),
                "bo {bo} should be incref'd to 2"
            );
        }

        // Child OFD carries the cloned handle map.
        let child_ofd = child.ofd_table.get(ofd_idx).unwrap();
        let child_dri = child_ofd.dri().unwrap();
        assert_eq!(child_dri.gem.borrow().handles.get(&1).copied(), Some(bo_a));
        assert_eq!(child_dri.gem.borrow().handles.get(&2).copied(), Some(bo_b));
        assert_eq!(child_dri.gem.borrow().next_handle, 3);

        // Clean up: decref the two extra references so we don't pollute
        // the registry for sibling tests.
        crate::dri::with_registry(|r| {
            r.decref(bo_a);
            r.decref(bo_b);
            r.decref(bo_a);
            r.decref(bo_b);
        });
    }

    #[test]
    fn malformed_fork_and_exec_state_never_acquire_graphics_buffer_references() {
        let _registry = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::dri::bo::reset_registry();
        let bo = crate::dri::with_registry(|registry| registry.alloc(32, 32, 32).id);
        let mut proc = Process::new(83);
        install_render_node_ofd_with_handles(&mut proc, b"/dev/dri/renderD128", -8, &[(1, bo)]);
        let mut buffer = alloc::vec![0u8; 65536];
        for exec in [false, true] {
            let written = if exec { serialize_exec_state(&proc, &mut buffer) } else { serialize_fork_state(&proc, &mut buffer) }.unwrap();
            buffer[written] = 1;
            rewrite_total_size(&mut buffer[..written + 1]);
            let result = if exec { deserialize_exec_state(&buffer[..written + 1], 84) } else { deserialize_fork_state(&buffer[..written + 1], 84) };
            assert!(matches!(result, Err(Errno::EINVAL)));
            assert_eq!(crate::dri::with_registry(|registry| registry.get(bo).map(|buffer| buffer.refcount)), Some(1));
        }
        crate::dri::with_registry(|registry| registry.decref(bo));
    }

    #[test]
    fn fork_clears_kms_master_in_child() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFdState};
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            -9,
            b"/dev/dri/card0".to_vec(),
        );
        let kms = KmsFdState {
            holds_master: true,
            ..Default::default()
        };
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::Card {
                dri: DriFdState::default(),
                kms: kms.into(),
            }));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 99).unwrap();

        let child_kms = child.ofd_table.get(ofd_idx).unwrap().kms().unwrap();
        assert!(
            !child_kms.holds_master,
            "fork child must not inherit KMS master"
        );
    }

    #[test]
    fn no_file_carries_a_cursor_reference_across_fork_or_exec() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFdState};
        let _lock = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();
        let bo = crate::dri::with_registry(|r| r.alloc(64, 64, 32).id);
        let mut proc = Process::new(1);
        let ofd = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            -9,
            b"/dev/dri/card0".to_vec(),
        );
        proc.ofd_table.get_mut(ofd).unwrap().dri_state =
            Some(crate::io_owner::IoBox::new(DriOfdState::Card {
                dri: DriFdState::default(),
                kms: KmsFdState { holds_master: true, ..Default::default() }.into(),
            }));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd), 0)
            .unwrap();
        // The cursor plane's BO reference is device state: neither wire
        // takes or carries one.
        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        deserialize_fork_state(&buf[..written], 99).unwrap();
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        assert!(deserialize_exec_state(&buf[..written - 1], 1).is_err());
        deserialize_exec_state(&buf[..written], 1).unwrap();
        assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
    }

    #[test]
    fn fork_wire_leaves_card_fbs_to_the_shared_table() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFb, KmsFdState};
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();
        let bo = crate::dri::with_registry(|r| r.alloc(64, 64, 32).id);

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            -9,
            b"/dev/dri/card0".to_vec(),
        );
        let kms = KmsFdState::default();
        kms.fbs.borrow_mut().insert(
            42,
            KmsFb {
                bo_id: bo,
                width: 60,
                height: 63,
                pixel_format: 0x34325241, // AR24
                stride: 64 * 4,
                offset: 16, flags: 0,
            },
        );
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::Card {
                dri: DriFdState::default(),
                kms: kms.into(),
            }));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let mut child = deserialize_fork_state(&buf[..written], 99).unwrap();

        // The relink shares the parent's table; the wire carries no copy
        // and takes no bo reference for one.
        let child_kms = child.ofd_table.get(ofd_idx).unwrap().kms().unwrap();
        assert!(child_kms.fbs.borrow().is_empty());
        assert_eq!(
            crate::dri::with_registry(|r| r.get(bo).map(|b| b.refcount)),
            Some(1)
        );

        drop(child_kms);
        child.ofd_table.link_shared_states_from(&proc.ofd_table, |id| {
            crate::dri::with_registry(|r| r.decref(id));
        }).unwrap();
        let relinked = child.ofd_table.get(ofd_idx).unwrap().kms().unwrap();
        assert_eq!(relinked.fbs.borrow().get(&42).unwrap().offset, 16);
        assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
        crate::dri::with_registry(|r| r.decref(bo));
    }

    #[test]
    fn fork_preserves_card_universal_planes_and_magic() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFdState};
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            -9,
            b"/dev/dri/card0".to_vec(),
        );
        let kms = KmsFdState {
            universal_planes: true,
            magic: 7,
            ..Default::default()
        };
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::Card {
                dri: DriFdState::default(),
                kms: kms.into(),
            }));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 99).unwrap();

        let child_kms = child.ofd_table.get(ofd_idx).unwrap().kms().unwrap();
        assert!(child_kms.universal_planes);
        assert_eq!(child_kms.magic, 7);
    }

    #[test]
    fn fork_preserves_prime_bo_state_and_increfs() {
        use crate::ofd::{DriOfdState, PrimeBoState};
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();
        let bo = crate::dri::with_registry(|r| r.alloc(64, 64, 32).id);
        let cookie = crate::dri::with_registry(|r| r.ensure_prime_cookie(bo).unwrap());

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::Regular,
            0,
            -200,
            alloc::format!("/dev/dri/prime-{bo}-{cookie:x}").into_bytes(),
        );
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::PrimeBo(PrimeBoState {
                bo_id: bo,
                cookie,
            })));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_fork_state(&proc, &mut buf).unwrap();
        let child = deserialize_fork_state(&buf[..written], 99).unwrap();

        let child_p = child.ofd_table.get(ofd_idx).unwrap().prime_bo().unwrap();
        assert_eq!(child_p.bo_id, bo);
        assert_eq!(child_p.cookie, cookie);
        assert_eq!(
            crate::dri::with_registry(|r| r.get(bo).map(|b| b.refcount)),
            Some(2)
        );

        crate::dri::with_registry(|r| {
            r.decref(bo);
            r.decref(bo);
        });
    }

    #[test]
    fn exec_preserves_kms_master_when_inherited() {
        use crate::ofd::{DriFdState, DriOfdState, KmsFdState};
        let _g = crate::dri::bo::TEST_REGISTRY_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();

        let mut proc = Process::new(1);
        let ofd_idx = proc.ofd_table.create(
            crate::ofd::FileType::CharDevice,
            0,
            -9,
            b"/dev/dri/card0".to_vec(),
        );
        let kms = KmsFdState {
            holds_master: true,
            ..Default::default()
        };
        proc.ofd_table.get_mut(ofd_idx).unwrap().dri_state =
            Some(crate::IoBox::new(DriOfdState::Card {
                dri: DriFdState::default(),
                kms: kms.into(),
            }));
        proc.fd_table
            .alloc(crate::fd::OpenFileDescRef(ofd_idx), 0)
            .unwrap();

        let mut buf = vec![0u8; 64 * 1024];
        let written = serialize_exec_state(&proc, &mut buf).unwrap();
        let post = deserialize_exec_state(&buf[..written], proc.pid).unwrap();

        let post_kms = post.ofd_table.get(ofd_idx).unwrap().kms().unwrap();
        assert!(
            post_kms.holds_master,
            "exec keeps the same process identity; KMS master should survive"
        );
    }

    #[test]
    fn gem_snapshot_preflight_rejects_invalid_tables_without_acquiring_references() {
        use crate::ofd::{DriFdState, DriOfdState};
        fn decode(words: &[u32]) -> Result<DriFdState, Errno> {
            let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            read_dri_fd_state(&mut Reader::new(&bytes))
        }
        fn fixture_table(snapshots: impl IntoIterator<Item = DriFdState>) -> OfdTable {
            let mut table = OfdTable::new();
            for snapshot in snapshots {
                let index = table.create(FileType::CharDevice, 0, -9, b"/dev/dri/decoded-fixture".to_vec());
                table.get_mut(index).unwrap().dri_state = Some(crate::IoBox::new(DriOfdState::RenderNode(snapshot)));
            }
            table
        }
        let _guard = crate::dri::bo::TEST_REGISTRY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::dri::bo::reset_registry();
        let bo = crate::dri::with_registry(|r| r.alloc(4, 4, 32).id);
        let overflowing = crate::dri::with_registry(|r| {
            let object = r.alloc(4, 4, 32);
            object.refcount = u32::MAX;
            object.id
        });
        for (words, expected) in [
            (alloc::vec![2, 1, bo, 1, bo, 2], Errno::EINVAL),
            (alloc::vec![1, 0, bo, 1], Errno::EINVAL),
            (alloc::vec![1, 1, bo], Errno::EINVAL),
            (alloc::vec![2, 1, bo, 2, u32::MAX, 3], Errno::EINVAL),
            (alloc::vec![2, 1, bo, 2, overflowing, 3], Errno::EOVERFLOW),
        ] {
            // Parsing is metadata-only. Registry validity/overflow belongs to
            // the complete OFD graph, after every fallible decoder has ended.
            let result = match decode(&words) {
                Err(error) => Err(error),
                Ok(snapshot) => {
                    assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
                    let table = fixture_table([snapshot]);
                    acquire_decoded_gem_refs(&table)
                }
            };
            assert_eq!(result, Err(expected));
            assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
            assert_eq!(crate::dri::with_registry(|r| r.get(overflowing).unwrap().refcount), u32::MAX);
        }
        // A valid first file cannot acquire any hold if a later file refuses.
        // A per-file acquire loop would leak the first file's BO on this path.
        for (bad, expected) in [(u32::MAX, Errno::EINVAL), (overflowing, Errno::EOVERFLOW)] {
            let table = fixture_table([decode(&[1, 1, bo, 2]).unwrap(), decode(&[1, 1, bad, 2]).unwrap()]);
            assert_eq!(acquire_decoded_gem_refs(&table), Err(expected));
            assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
            assert_eq!(crate::dri::with_registry(|r| r.get(overflowing).unwrap().refcount), u32::MAX);
        }
        // Multiple names may own the same storage. Decode does not acquire;
        // aggregate admission must acquire both holds, or none on ENOMEM.
        let snapshot = decode(&[2, 1, bo, 2, bo, 3]).unwrap();
        assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
        let mut table = fixture_table([snapshot]);
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(acquire_decoded_gem_refs(&table), Err(Errno::ENOMEM));
            assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
        }
        acquire_decoded_gem_refs(&table).unwrap();
        assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 3);
        let state = table.get_mut(0).unwrap().dri_state.take();
        assert!(crate::syscalls::collect_dri_release_effects(1, 0, state).is_empty());
        assert_eq!(crate::dri::with_registry(|r| r.get(bo).unwrap().refcount), 1);
        crate::dri::bo::reset_registry();
    }

}
