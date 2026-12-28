extern crate alloc;

#[cfg(test)]
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, Ref, RefCell, RefMut, UnsafeCell};
use crate::io_owner::IoRc;
use wasm_posix_shared::Errno;

// ── host_net_handle cross-process refcount ───────────────────────────────
//
// `SocketInfo::host_net_handle` is a host-side network handle (returned by
// `host_net_connect` / `host_net_accept`). When fork or non-forking-spawn
// gives a child process a SocketInfo carrying this handle, both parent and
// child reference the same host-side connection. The first close-side
// `host_net_close` would then kill the connection for the other process —
// this table refcounts inherited references so only the *last* close
// actually tears down the connection.
//
// Mirrors the `host_handle_fork_ref` / `host_handle_close_ref` pattern in
// `crates/kernel/src/ofd.rs` for plain-file host handles.

// Process-local socket indexes cannot identify connections in a shared host
// backend: unrelated processes routinely both own socket slot zero.
static NEXT_HOST_NET_HANDLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
pub fn allocate_host_net_handle() -> Result<i32, Errno> {
    NEXT_HOST_NET_HANDLE
        .try_update(
            core::sync::atomic::Ordering::Relaxed,
            core::sync::atomic::Ordering::Relaxed,
            |next| {
                if next < i32::MAX as u32 {
                    Some(next + 1)
                } else {
                    None
                }
            },
        )
        .map(|value| value as i32)
        .map_err(|_| Errno::ENOBUFS)
}
pub fn reserve_host_net_handle(handle: i32) {
    if handle >= 0 {
        NEXT_HOST_NET_HANDLE.fetch_max(handle as u32 + 1, core::sync::atomic::Ordering::Relaxed);
    }
}

struct HostNetRefs(UnsafeCell<crate::PreparedMap<i32, u32>>);
unsafe impl Sync for HostNetRefs {}

static HOST_NET_REFS: HostNetRefs = HostNetRefs(UnsafeCell::new(crate::PreparedMap::new()));

fn get_host_net_refs() -> &'static mut crate::PreparedMap<i32, u32> {
    unsafe { &mut *HOST_NET_REFS.0.get() }
}

/// Register that a host net handle is now shared by one more process
/// (fork or spawn child). If the handle is being inherited for the first
/// time, sets the count to 2 (parent + child). Otherwise increments by 1.
pub(crate) struct PreparedNetHandleRefs {
    entries: crate::IoBuffer<(i32, u32, Option<crate::prepared_map::PreparedEntry<i32, u32>>)>,
}

impl PreparedNetHandleRefs {
    pub(crate) fn prepare(sockets: &SocketTable, roots: &[usize]) -> Result<Self, Errno> {
        let mut entries = crate::IoBuffer::try_with_capacity(roots.len())?;
        for &index in roots {
            let socket = sockets.get(index).ok_or(Errno::EBADF)?;
            if let Some(handle) = socket.host_net_handle { entries.push((handle, 1u32, None)); }
        }
        entries.sort_unstable_by_key(|entry| entry.0);
        let mut unique = 0;
        for read in 0..entries.len() {
            let handle = entries[read].0;
            if unique > 0 && entries[unique - 1].0 == handle {
                entries[unique - 1].1 = entries[unique - 1].1.checked_add(1).ok_or(Errno::EOVERFLOW)?;
            } else {
                entries[unique] = (handle, 1, None);
                unique += 1;
            }
        }
        entries.truncate(unique);
        let refs = get_host_net_refs();
        for (handle, count, prepared) in &mut entries {
            let current = refs.get(handle).copied();
            *count = current.unwrap_or(1).checked_add(*count).ok_or(Errno::EOVERFLOW)?;
            if current.is_none() { *prepared = Some(refs.prepare_io(*handle, *count)?); }
        }
        Ok(Self { entries })
    }

    pub(crate) fn publish(self) {
        let refs = get_host_net_refs();
        for (handle, count, prepared) in self.entries {
            reserve_host_net_handle(handle);
            if let Some(prepared) = prepared {
                refs.publish_io(prepared);
            } else {
                *refs.get_mut(&handle).expect("prepared network handle disappeared") = count;
            }
        }
    }
}

/// A delegated connection whose last reference has gone, and how to end it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostNetClose {
    pub handle: i32,
    /// `SO_LINGER` was enabled with no time to linger.
    pub reset: bool,
}

impl HostNetClose {
    /// Pack this into one non-negative word: the handle, then the reset bit.
    pub(crate) fn to_word(self) -> i64 {
        i64::from(self.reset) << 32 | i64::from(self.handle as u32)
    }

    pub(crate) fn from_word(word: i64) -> Self {
        Self { handle: word as i32, reset: word >> 32 != 0 }
    }
}

/// Decrement the cross-process refcount for a host net handle. Returns
/// `true` if `host_net_close` should now run (the count reached 0, or the
/// handle was never shared in the first place).
pub fn host_net_handle_close_ref(h: i32) -> bool {
    let refs = get_host_net_refs();
    if let Some(count) = refs.get_mut(&h) {
        *count -= 1;
        if *count == 0 {
            refs.remove(&h);
            return true;
        }
        return false;
    }
    // Not in the table → single owner, safe to close.
    true
}

#[cfg(test)]
pub fn host_net_handle_ref_count(h: i32) -> u32 {
    get_host_net_refs().get(&h).copied().unwrap_or(0)
}

/// Socket address family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketDomain {
    Unix,
    Inet,
    Inet6,
    Netlink,
}

/// Socket type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketType {
    Stream,
    Dgram,
    /// `SOCK_RAW`, which only `AF_NETLINK` accepts.
    Raw,
}

/// Socket connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketState {
    Unbound,
    Bound,
    Listening,
    /// Host-delegated connect kicked off, TCP handshake not yet completed.
    Connecting,
    Connected,
    Closed,
}

pub(crate) type UnixSocketName = IoRc<OnceCell<crate::IoBuffer<u8>>>;

/// Per-message `IP_PKTINFO` overrides for an IPv4 datagram: the source
/// address (`ipi_spec_dst`) and the interface it leaves through
/// (`ipi_ifindex`). Zero in either field keeps the socket's own choice.
#[derive(Clone, Copy, Default)]
pub struct Ipv4DatagramSendControl {
    pub source: Option<[u8; 4]>,
    pub interface: u32,
}

/// Per-message routing and traffic-class overrides for an IPv6 datagram.
#[derive(Clone, Copy, Default)]
pub struct Ipv6DatagramSendControl {
    pub source: Option<[u8; 16]>,
    pub interface: u32,
    pub traffic_class: Option<u8>,
}

/// A received datagram.
pub struct Datagram {
    pub data: crate::IoBuffer<u8>,
    pub src_addr: [u8; 4],
    pub src_addr6: [u8; 16],
    pub dst_addr: [u8; 4],
    pub dst_addr6: [u8; 16],
    pub src_port: u16,
    /// AF_UNIX: the sending socket's `endpoint_id`, so a queued datagram can
    /// be told apart from one sent by a different socket that later occupied
    /// the same `(pid, slot)`. Zero for AF_INET/AF_INET6 and netlink, which
    /// identify their senders by address.
    pub src_endpoint_id: u64,
    /// The sender's name outlives its endpoint while a datagram is queued.
    /// The empty cell also lets a later bind name a not-yet-received packet.
    pub(crate) src_unix_name: Option<UnixSocketName>,
    /// IPv6 traffic class associated with this datagram.
    pub ipv6_tclass: u32,
    /// Sender credentials captured when the datagram was queued. AF_UNIX
    /// SO_PASSCRED reports these with SCM_CREDENTIALS.
    pub src_pid: u32,
    pub src_uid: u32,
    pub src_gid: u32,
    /// Ancillary file descriptors sent with this datagram via SCM_RIGHTS.
    pub ancillary_fds: crate::pipe::AncillaryFds,
}

/// One process-local delivery target for an AF_INET UDP binding.
///
/// A logical binding can have more than one target after fork/spawn. The
/// binding table keeps those owners together so closing one inherited copy
/// does not release the port while another process still owns the socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpEndpoint {
    pub pid: u32,
    pub sock_idx: usize,
    pub addr: [u8; 4],
    pub port: u16,
    pub reuse_addr: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BindingOwner {
    pid: u32,
    sock_idx: usize,
}

trait HasBindingOwners {
    fn owners(&self) -> &[BindingOwner];
    fn owners_mut(&mut self) -> &mut crate::IoBuffer<BindingOwner>;
}

fn remove_binding_owner<T: HasBindingOwners>(bindings: &mut crate::IoBuffer<T>, pid: u32, sock_idx: usize) {
    for binding in bindings.iter_mut() {
        binding
            .owners_mut()
            .retain(|owner| owner.pid != pid || owner.sock_idx != sock_idx);
    }
    bindings.retain(|binding| !binding.owners().is_empty());
}

fn cleanup_binding_owner_pid<T: HasBindingOwners>(bindings: &mut crate::IoBuffer<T>, pid: u32) {
    for binding in bindings.iter_mut() {
        binding.owners_mut().retain(|owner| owner.pid != pid);
    }
    bindings.retain(|binding| !binding.owners().is_empty());
}

fn inherit_binding_owner<T: HasBindingOwners>(
    bindings: &mut [T],
    parent: BindingOwner,
    child: BindingOwner,
) {
    for binding in bindings.iter_mut() {
        if binding.owners().contains(&parent) && !binding.owners().contains(&child) {
            binding.owners_mut().push(child);
        }
    }
}

struct UdpBinding {
    owners: crate::IoBuffer<BindingOwner>,
    /// The one live socket that every owner names.
    socket: SocketTransfer,
    addr: [u8; 4],
    port: u16,
    reuse_addr: bool,
}

impl HasBindingOwners for UdpBinding {
    fn owners(&self) -> &[BindingOwner] {
        &self.owners
    }

    fn owners_mut(&mut self) -> &mut crate::IoBuffer<BindingOwner> {
        &mut self.owners
    }
}

/// IPv4 multicast group state for an AF_INET datagram socket.
#[derive(Debug, PartialEq, Eq)]
pub struct Ipv4MulticastMembership {
    pub group: [u8; 4],
    /// Interface address used for matching local delivery. 0.0.0.0 means the
    /// kernel default interface. 127.0.0.1 represents loopback.
    pub interface_addr: [u8; 4],
    pub any_source: bool,
    pub blocked_sources: crate::IoBuffer<[u8; 4]>,
    pub included_sources: crate::IoBuffer<[u8; 4]>,
}

impl Ipv4MulticastMembership {
    fn try_clone(&self) -> Result<Self, Errno> {
        Ok(Self { group: self.group, interface_addr: self.interface_addr, any_source: self.any_source,
            blocked_sources: crate::IoBuffer::copy_from(&self.blocked_sources)?,
            included_sources: crate::IoBuffer::copy_from(&self.included_sources)? })
    }
}

#[cfg(test)]
impl Clone for Ipv4MulticastMembership { fn clone(&self) -> Self { self.try_clone().unwrap() } }

struct UdpEndpointTable(UnsafeCell<Option<crate::IoBuffer<UdpBinding>>>);
unsafe impl Sync for UdpEndpointTable {}

static UDP_ENDPOINTS: UdpEndpointTable = UdpEndpointTable(UnsafeCell::new(None));

fn udp_bindings() -> &'static mut crate::IoBuffer<UdpBinding> {
    let opt = unsafe { &mut *UDP_ENDPOINTS.0.get() };
    opt.get_or_insert_with(crate::IoBuffer::new)
}

fn udp_addr_conflicts(a: [u8; 4], b: [u8; 4]) -> bool {
    a == [0, 0, 0, 0] || b == [0, 0, 0, 0] || a == b
}

fn udp_addr_matches(bound: [u8; 4], dst: [u8; 4]) -> bool {
    bound == [0, 0, 0, 0] || bound == dst
}

pub fn udp_can_bind(pid: u32, sock_idx: usize, addr: [u8; 4], port: u16, reuse_addr: bool) -> bool {
    for binding in udp_bindings().iter() {
        let caller_owns_binding = binding
            .owners
            .iter()
            .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx);
        // Binding this same process-local socket replaces its prior table
        // entry. Ignore that entry only when detaching this owner would
        // remove it; inherited peers keep the logical reservation live.
        if caller_owns_binding && binding.owners.len() == 1 {
            continue;
        }
        if binding.port == port
            && udp_addr_conflicts(binding.addr, addr)
            && !(binding.reuse_addr && reuse_addr)
        {
            return false;
        }
    }
    true
}

pub(crate) fn udp_register(
    pid: u32,
    sock_idx: usize,
    socket: SocketTransfer,
    addr: [u8; 4],
    port: u16,
    reuse_addr: bool,
) -> Result<(), Errno> {
    if port == 0 {
        return Err(Errno::EINVAL);
    }
    if udp_bindings().iter().any(|binding| {
        binding.addr == addr
            && binding.port == port
            && binding.reuse_addr == reuse_addr
            && binding
                .owners
                .iter()
                .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx)
    }) {
        return Ok(());
    }
    if !udp_can_bind(pid, sock_idx, addr, port, reuse_addr) {
        return Err(Errno::EADDRINUSE);
    }
    let owners = crate::IoBuffer::copy_from(&[BindingOwner { pid, sock_idx }])?;
    udp_bindings().try_reserve(1)?;
    remove_binding_owner(udp_bindings(), pid, sock_idx);
    udp_bindings().push(UdpBinding {
        owners,
        socket,
        addr,
        port,
        reuse_addr,
    });
    Ok(())
}

pub fn udp_unregister(pid: u32, sock_idx: usize) {
    remove_binding_owner(udp_bindings(), pid, sock_idx);
    crate::outside_pipes::mark_session();
}

pub fn udp_cleanup_process(pid: u32) {
    cleanup_binding_owner_pid(udp_bindings(), pid);
    crate::outside_pipes::mark_session();
}

/// Where IPv4 datagram sockets are bound.
pub fn udp_bound() -> alloc::vec::Vec<crate::session::wire::Endpoint> {
    udp_bindings()
        .iter()
        .map(|binding| crate::session::wire::Endpoint { address: binding.addr, port: binding.port })
        .collect()
}

pub struct UdpEndpoints {
    addr: [u8; 4],
    port: u16,
    binding_index: usize,
    owner_index: usize,
}

impl Iterator for UdpEndpoints {
    type Item = UdpEndpoint;
    fn next(&mut self) -> Option<Self::Item> {
        let bindings = udp_bindings();
        while let Some(binding) = bindings.get(self.binding_index) {
            if binding.port == self.port && udp_addr_matches(binding.addr, self.addr) {
                if let Some(owner) = binding.owners.get(self.owner_index) {
                    self.owner_index += 1;
                    return Some(UdpEndpoint { pid: owner.pid, sock_idx: owner.sock_idx,
                        addr: binding.addr, port: binding.port, reuse_addr: binding.reuse_addr });
                }
            }
            self.binding_index += 1;
            self.owner_index = 0;
        }
        None
    }
}

pub fn udp_endpoints(dst_addr: [u8; 4], dst_port: u16) -> UdpEndpoints {
    UdpEndpoints { addr: dst_addr, port: dst_port, binding_index: 0, owner_index: 0 }
}

/// The live sockets, in any process, bound where a datagram to this address
/// goes. A socket that several processes share appears once.
pub(crate) fn udp_sockets(dst_addr: [u8; 4], dst_port: u16) -> impl Iterator<Item = SocketEndpoint> {
    (0..)
        .map_while(|index| udp_bindings().get(index))
        .filter(move |binding| binding.port == dst_port && udp_addr_matches(binding.addr, dst_addr))
        .filter_map(|binding| binding.socket.retain().ok())
}

#[cfg(test)]
pub fn udp_lookup(dst_addr: [u8; 4], dst_port: u16) -> Vec<UdpEndpoint> {
    udp_bindings()
        .iter()
        .filter(|binding| binding.port == dst_port && udp_addr_matches(binding.addr, dst_addr))
        .flat_map(|binding| {
            binding.owners.iter().map(|owner| UdpEndpoint {
                pid: owner.pid,
                sock_idx: owner.sock_idx,
                addr: binding.addr,
                port: binding.port,
                reuse_addr: binding.reuse_addr,
            })
        })
        .collect()
}

/// One AF_INET6 UDP endpoint bound in the in-kernel loopback network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Udp6Endpoint {
    pub pid: u32,
    pub sock_idx: usize,
    pub addr: [u8; 16],
    pub port: u16,
    pub reuse_addr: bool,
}

struct Udp6Binding {
    owners: crate::IoBuffer<BindingOwner>,
    /// The one live socket that every owner names.
    socket: SocketTransfer,
    addr: [u8; 16],
    port: u16,
    reuse_addr: bool,
}

impl HasBindingOwners for Udp6Binding {
    fn owners(&self) -> &[BindingOwner] {
        &self.owners
    }

    fn owners_mut(&mut self) -> &mut crate::IoBuffer<BindingOwner> {
        &mut self.owners
    }
}

struct Udp6EndpointTable(UnsafeCell<Option<crate::IoBuffer<Udp6Binding>>>);
unsafe impl Sync for Udp6EndpointTable {}

static UDP6_ENDPOINTS: Udp6EndpointTable = Udp6EndpointTable(UnsafeCell::new(None));

fn udp6_bindings() -> &'static mut crate::IoBuffer<Udp6Binding> {
    let opt = unsafe { &mut *UDP6_ENDPOINTS.0.get() };
    opt.get_or_insert_with(crate::IoBuffer::new)
}

fn udp6_addr_conflicts(a: [u8; 16], b: [u8; 16]) -> bool {
    a == [0; 16] || b == [0; 16] || a == b
}

fn udp6_addr_matches(bound: [u8; 16], dst: [u8; 16]) -> bool {
    bound == [0; 16] || bound == dst
}

pub fn udp6_can_bind(
    pid: u32,
    sock_idx: usize,
    addr: [u8; 16],
    port: u16,
    reuse_addr: bool,
) -> bool {
    udp6_bindings().iter().all(|binding| {
        let caller_owns_binding = binding
            .owners
            .iter()
            .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx);
        (caller_owns_binding && binding.owners.len() == 1)
            || binding.port != port
            || !udp6_addr_conflicts(binding.addr, addr)
            || (binding.reuse_addr && reuse_addr)
    })
}

pub(crate) fn udp6_register(
    pid: u32,
    sock_idx: usize,
    socket: SocketTransfer,
    addr: [u8; 16],
    port: u16,
    reuse_addr: bool,
) -> Result<(), Errno> {
    if port == 0 {
        return Err(Errno::EINVAL);
    }
    if udp6_bindings().iter().any(|binding| {
        binding.addr == addr
            && binding.port == port
            && binding.reuse_addr == reuse_addr
            && binding
                .owners
                .iter()
                .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx)
    }) {
        return Ok(());
    }
    if !udp6_can_bind(pid, sock_idx, addr, port, reuse_addr) {
        return Err(Errno::EADDRINUSE);
    }
    let owners = crate::IoBuffer::copy_from(&[BindingOwner { pid, sock_idx }])?;
    udp6_bindings().try_reserve(1)?;
    remove_binding_owner(udp6_bindings(), pid, sock_idx);
    udp6_bindings().push(Udp6Binding {
        owners,
        socket,
        addr,
        port,
        reuse_addr,
    });
    Ok(())
}

pub fn udp6_unregister(pid: u32, sock_idx: usize) {
    remove_binding_owner(udp6_bindings(), pid, sock_idx);
}

pub fn udp6_cleanup_process(pid: u32) {
    cleanup_binding_owner_pid(udp6_bindings(), pid);
}

/// The IPv6 form of [`udp_sockets`].
pub(crate) fn udp6_sockets(dst_addr: [u8; 16], dst_port: u16) -> impl Iterator<Item = SocketEndpoint> {
    (0..)
        .map_while(|index| udp6_bindings().get(index))
        .filter(move |binding| binding.port == dst_port && udp6_addr_matches(binding.addr, dst_addr))
        .filter_map(|binding| binding.socket.retain().ok())
}

#[cfg(test)]
pub fn udp6_lookup(dst_addr: [u8; 16], dst_port: u16) -> Vec<Udp6Endpoint> {
    udp6_bindings()
        .iter()
        .filter(|binding| binding.port == dst_port && udp6_addr_matches(binding.addr, dst_addr))
        .flat_map(|binding| {
            binding.owners.iter().map(|owner| Udp6Endpoint {
                pid: owner.pid,
                sock_idx: owner.sock_idx,
                addr: binding.addr,
                port: binding.port,
                reuse_addr: binding.reuse_addr,
            })
        })
        .collect()
}

/// One AF_INET TCP socket bound in the kernel-visible address table.
#[cfg_attr(test, derive(Clone))]
#[derive(Debug, PartialEq, Eq)]
struct TcpBinding {
    owners: crate::IoBuffer<BindingOwner>,
    addr: [u8; 4],
    port: u16,
}

impl HasBindingOwners for TcpBinding {
    fn owners(&self) -> &[BindingOwner] {
        &self.owners
    }

    fn owners_mut(&mut self) -> &mut crate::IoBuffer<BindingOwner> {
        &mut self.owners
    }
}

struct TcpBindingTable(UnsafeCell<Option<crate::IoBuffer<TcpBinding>>>);
unsafe impl Sync for TcpBindingTable {}

static TCP_BINDINGS: TcpBindingTable = TcpBindingTable(UnsafeCell::new(None));

fn tcp_bindings() -> &'static mut crate::IoBuffer<TcpBinding> {
    let opt = unsafe { &mut *TCP_BINDINGS.0.get() };
    opt.get_or_insert_with(crate::IoBuffer::new)
}

fn tcp_addr_conflicts(a: [u8; 4], b: [u8; 4]) -> bool {
    a == [0, 0, 0, 0] || b == [0, 0, 0, 0] || a == b
}

pub fn tcp_can_bind(pid: u32, sock_idx: usize, addr: [u8; 4], port: u16) -> bool {
    for binding in tcp_bindings().iter() {
        let caller_owns_binding = binding
            .owners
            .iter()
            .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx);
        if caller_owns_binding && binding.owners.len() == 1 {
            continue;
        }
        if binding.port == port && tcp_addr_conflicts(binding.addr, addr) {
            return false;
        }
    }
    true
}

pub fn tcp_register(pid: u32, sock_idx: usize, addr: [u8; 4], port: u16) -> Result<(), Errno> {
    if port == 0 {
        return Err(Errno::EINVAL);
    }
    if tcp_bindings().iter().any(|binding| {
        binding.addr == addr
            && binding.port == port
            && binding
                .owners
                .iter()
                .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx)
    }) {
        return Ok(());
    }
    if !tcp_can_bind(pid, sock_idx, addr, port) {
        return Err(Errno::EADDRINUSE);
    }
    let owners = crate::IoBuffer::copy_from(&[BindingOwner { pid, sock_idx }])?;
    tcp_bindings().try_reserve(1)?;
    remove_binding_owner(tcp_bindings(), pid, sock_idx);
    tcp_bindings().push(TcpBinding {
        owners,
        addr,
        port,
    });
    Ok(())
}

pub fn tcp_unregister(pid: u32, sock_idx: usize) {
    remove_binding_owner(tcp_bindings(), pid, sock_idx);
}

pub fn tcp_cleanup_process(pid: u32) {
    cleanup_binding_owner_pid(tcp_bindings(), pid);
}

/// One AF_INET6 TCP socket bound in the kernel-visible address table. IPv6
/// bindings are tracked separately from IPv4; a dual-stack wildcard also
/// reserves the IPv4 wildcard through `tcp_register`.
#[cfg_attr(test, derive(Clone))]
#[derive(Debug, PartialEq, Eq)]
struct Tcp6Binding {
    owners: crate::IoBuffer<BindingOwner>,
    addr: [u8; 16],
    port: u16,
}

impl HasBindingOwners for Tcp6Binding {
    fn owners(&self) -> &[BindingOwner] {
        &self.owners
    }

    fn owners_mut(&mut self) -> &mut crate::IoBuffer<BindingOwner> {
        &mut self.owners
    }
}

struct Tcp6BindingTable(UnsafeCell<Option<crate::IoBuffer<Tcp6Binding>>>);
unsafe impl Sync for Tcp6BindingTable {}

static TCP6_BINDINGS: Tcp6BindingTable = Tcp6BindingTable(UnsafeCell::new(None));

fn tcp6_bindings() -> &'static mut crate::IoBuffer<Tcp6Binding> {
    let opt = unsafe { &mut *TCP6_BINDINGS.0.get() };
    opt.get_or_insert_with(crate::IoBuffer::new)
}

fn tcp6_addr_conflicts(a: [u8; 16], b: [u8; 16]) -> bool {
    a == [0; 16] || b == [0; 16] || a == b
}

pub fn tcp6_can_bind(pid: u32, sock_idx: usize, addr: [u8; 16], port: u16) -> bool {
    tcp6_bindings().iter().all(|binding| {
        let caller_owns_binding = binding
            .owners
            .iter()
            .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx);
        (caller_owns_binding && binding.owners.len() == 1)
            || binding.port != port
            || !tcp6_addr_conflicts(binding.addr, addr)
    })
}

pub fn tcp6_register(pid: u32, sock_idx: usize, addr: [u8; 16], port: u16) -> Result<(), Errno> {
    if port == 0 {
        return Err(Errno::EINVAL);
    }
    if tcp6_bindings().iter().any(|binding| {
        binding.addr == addr
            && binding.port == port
            && binding
                .owners
                .iter()
                .any(|owner| owner.pid == pid && owner.sock_idx == sock_idx)
    }) {
        return Ok(());
    }
    if !tcp6_can_bind(pid, sock_idx, addr, port) {
        return Err(Errno::EADDRINUSE);
    }
    let owners = crate::IoBuffer::copy_from(&[BindingOwner { pid, sock_idx }])?;
    tcp6_bindings().try_reserve(1)?;
    remove_binding_owner(tcp6_bindings(), pid, sock_idx);
    tcp6_bindings().push(Tcp6Binding {
        owners,
        addr,
        port,
    });
    Ok(())
}

pub fn tcp6_unregister(pid: u32, sock_idx: usize) {
    remove_binding_owner(tcp6_bindings(), pid, sock_idx);
}

pub fn tcp6_cleanup_process(pid: u32) {
    cleanup_binding_owner_pid(tcp6_bindings(), pid);
}

/// Add a fork/spawn child's process-local socket identity to every INET
/// binding owned by the corresponding parent socket.
///
/// A dual-stack listener deliberately appears in both the IPv6 and IPv4 TCP
/// tables; walking all four tables preserves both halves as one inherited
/// socket. SO_REUSEADDR UDP bindings remain separate logical entries because
/// ownership is copied only from the exact parent `(pid, sock_idx)` identity.
pub(crate) fn prepare_inet_binding_owners(parent_pid: u32, child_pid: u32, sock_idx: usize) -> Result<(), Errno> {
    let parent = BindingOwner { pid: parent_pid, sock_idx };
    let child = BindingOwner { pid: child_pid, sock_idx };
    prepare_binding_owner(udp_bindings(), parent, child)?;
    prepare_binding_owner(udp6_bindings(), parent, child)?;
    prepare_binding_owner(tcp_bindings(), parent, child)?;
    prepare_binding_owner(tcp6_bindings(), parent, child)
}

fn prepare_binding_owner<T: HasBindingOwners>(bindings: &mut [T], parent: BindingOwner, child: BindingOwner) -> Result<(), Errno> {
    for binding in bindings {
        if binding.owners().contains(&parent) && !binding.owners().contains(&child) {
            binding.owners_mut().try_reserve(1)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub fn inherit_inet_binding_owners(parent_pid: u32, child_pid: u32, sock_idx: usize) {
    prepare_inet_binding_owners(parent_pid, child_pid, sock_idx).unwrap();
    publish_inet_binding_owners(parent_pid, child_pid, sock_idx);
}

pub(crate) fn publish_inet_binding_owners(parent_pid: u32, child_pid: u32, sock_idx: usize) {
    let parent = BindingOwner {
        pid: parent_pid,
        sock_idx,
    };
    let child = BindingOwner {
        pid: child_pid,
        sock_idx,
    };
    inherit_binding_owner(udp_bindings(), parent, child);
    inherit_binding_owner(udp6_bindings(), parent, child);
    inherit_binding_owner(tcp_bindings(), parent, child);
    inherit_binding_owner(tcp6_bindings(), parent, child);
}

/// Credentials `SO_PEERCRED` reports for a socket's peer: the process ID
/// and effective user/group IDs, captured when the connection was made
/// (Linux semantics; they do not follow later `setuid` or exit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: u32,
    pub uid: u32,
    pub gid: u32,
}


/// Monotonic source of socket endpoint identities.
///
/// SAFETY: access is serialized -- the kernel services one syscall at a time.
struct GlobalSocketEndpointIds(UnsafeCell<u64>);
unsafe impl Sync for GlobalSocketEndpointIds {}
static SOCKET_ENDPOINT_IDS: GlobalSocketEndpointIds = GlobalSocketEndpointIds(UnsafeCell::new(0));

/// Allocate the next socket endpoint identity.
///
/// Never returns zero, which encodes "no association recorded". A `u64` at one
/// identity per socket creation cannot be exhausted by a running machine.
fn next_socket_endpoint_id() -> u64 {
    // SAFETY: single-threaded kernel; no reference outlives this call.
    unsafe {
        let next = SOCKET_ENDPOINT_IDS.0.get();
        *next = (*next).wrapping_add(1);
        if *next == 0 {
            *next = 1;
        }
        *next
    }
}

/// See [`SocketInfo::stream_pipes`]. A direction is `None` once a Unix socket
/// has shut it down.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StreamPipes {
    pub recv: Option<u32>,
    pub send: Option<u32>,
    /// The other end is outside the machine: the host moves the bytes
    /// between these pipes and its own connection.
    pub host_peer: bool,
}

/// Per-socket kernel state.
///
/// `Clone` is hand-written (not derived) so that fork/spawn cloning
/// discards consume-once state that should not double-fire in the child.
/// See the `impl Clone for SocketInfo` block below for which fields are
/// reset.
pub struct SocketInfo {
    /// Installed when a readiness subscription names this socket or its peer.
    /// It identifies notifications, never retains a descriptor or backing.
    pub poll_identity: core::cell::Cell<Option<crate::lock::OfdId>>,
    pub domain: SocketDomain,
    pub sock_type: SocketType,
    pub protocol: u32,
    pub state: SocketState,
    /// The peer's socket-table slot. The slot is a lookup hint and cannot
    /// identify a peer without its endpoint identity.
    pub peer_idx: Option<usize>,
    /// This socket endpoint's machine-wide identity, unique for the life of
    /// the kernel.
    ///
    /// WHY: neither a socket slot number nor a pid is a stable name. Slots are
    /// handed back lowest-free-first by `publish_prepared`, and pids are
    /// recycled, so `(pid, slot)` can come to name a completely different
    /// socket. An AF_UNIX datagram association outlives its peer's `close()`
    /// (POSIX associates with the socket, not its pathname), so it records
    /// this identity and refuses whatever else later occupies the slot.
    /// Fork copies it: parent and child slots hold the same inherited
    /// endpoint, and the owning pid tells the two associations apart.
    pub endpoint_id: u64,
    /// Identity of the peer socket. Zero means no peer is recorded.
    pub peer_endpoint_id: u64,
    /// PID owning `peer_idx` when an AF_UNIX datagram association names a
    /// socket in another process.
    ///
    /// WHY `Option` rather than always recording the owner: `None` means
    /// "`peer_idx` is a slot in my own table", which is what `peer_idx` has
    /// always meant. A fork child inherits a same-process association as a
    /// pointer into its own copied table, exactly as before machine-wide
    /// datagram routing existed, while a foreign association is inherited as
    /// the foreign endpoint it is.
    pub peer_owner_pid: Option<u32>,
    /// Index into the global pipe table for the receive buffer.
    pub recv_buf_idx: Option<usize>,
    /// Index into the global pipe table for the send buffer.
    pub send_buf_idx: Option<usize>,
    /// Whether the read half has been shut down.
    pub shut_rd: bool,
    /// Whether the write half has been shut down.
    pub shut_wr: bool,
    /// Host-side network handle for AF_INET sockets (assigned on connect).
    pub host_net_handle: Option<i32>,
    /// Stable identity of a host-injected TCP connection. The guest can shut
    /// down both pipes before it releases the accepted socket.
    pub(crate) host_connection_id: u32,
    /// Stored socket options as (level, optname, value) tuples.
    pub options: crate::IoBuffer<(u32, u32, u32)>,
    /// SO_LINGER state. This is a structured option (`struct linger`), so it
    /// is kept separately from integer-valued socket options.
    pub linger_onoff: i32,
    pub linger_seconds: i32,
    /// SO_BINDTODEVICE binds a socket to a named virtual network interface.
    pub bind_device: Option<crate::IoBuffer<u8>>,
    /// TCP_CONGESTION algorithm name for this socket. Kandelo's virtual TCP
    /// stack currently exposes the standard Linux default, "cubic".
    pub tcp_congestion: crate::IoBuffer<u8>,
    /// Bound IPv4 address (for AF_INET sockets).
    pub bind_addr: [u8; 4],
    /// Bound IPv6 address (for AF_INET6 sockets).
    pub bind_addr6: [u8; 16],
    /// Bound port (for AF_INET sockets).
    pub bind_port: u16,
    /// Peer IPv4 address (for connected AF_INET sockets).
    pub peer_addr: [u8; 4],
    /// Selected source for an IPv4 UDP association with a wildcard binding.
    pub udp_source_addr: Option<[u8; 4]>,
    /// Peer IPv6 address (for connected AF_INET6 sockets).
    pub peer_addr6: [u8; 16],
    /// Peer port (for connected AF_INET sockets).
    pub peer_port: u16,
    /// AF_UNIX stream peer credentials for `SO_PEERCRED`, as Linux records
    /// them: a socketpair and a listener hold their creator's; an accepted
    /// socket holds the connecting process's, captured at `connect()`; a
    /// connecting socket copies its listener's, captured at `listen()`.
    /// `None` for every other socket.
    pub peer_cred: Option<PeerCred>,
    /// AF_NETLINK port id and multicast group mask, from bind().
    pub netlink_port: u32,
    pub netlink_groups: u32,
    /// Index into the global SHARED_LISTENER_BACKLOG_TABLE for stream
    /// listeners. Set by sys_listen so fork/spawn-inherited AF_UNIX, AF_INET,
    /// and AF_INET6 listener copies share one accept queue. `None` before
    /// listen() is called.
    pub shared_backlog_idx: Option<usize>,
    /// Host-visible wake token for listener readiness. Assigned by listen()
    /// and cloned across fork/spawn so every inherited listener fd waits on
    /// the same accept-readiness event.
    pub accept_wake_idx: Option<u32>,
    /// Received UDP datagrams (for DGRAM sockets).
    pub dgram_queue: crate::IoBuffer<Datagram>,
    /// Joined IPv4 multicast groups and source filters.
    pub ipv4_multicast_memberships: crate::IoBuffer<Ipv4MulticastMembership>,
    /// Received netlink datagrams. Netlink sockets are datagram-like and are
    /// used by musl for route/interface enumeration.
    pub netlink_queue: crate::IoBuffer<crate::IoBuffer<u8>>,
    /// Whether recv/send pipe indices refer to the global pipe table. Kept in
    /// serialized state for compatibility; runtime socket buffers are global.
    pub global_pipes: bool,
    /// Receive timeout in microseconds (0 = no timeout).
    pub recv_timeout_us: u64,
    /// Send timeout in microseconds (0 = no timeout).
    pub send_timeout_us: u64,
    /// Original bounded sockaddr name supplied to AF_UNIX bind().
    ///
    /// WHY: the UnixSocketRegistry owns the canonical namespace key. Keeping
    /// that potentially much longer resolved path here would let getsockname()
    /// report more bytes than the concrete sockaddr supplied by the caller.
    pub(crate) bind_path: Option<UnixSocketName>,
    /// Errno cached from a failed host-delegated connect; read and cleared
    /// by SO_ERROR (Linux semantics). 0 means no error.
    pub connect_error: u32,
    /// Host facts can keep reporting a reset after the guest has read its
    /// error. The shared endpoint records that consumption once.
    host_tcp_reset: Cell<Option<HostTcpReset>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostTcpReset {
    Pending,
    Consumed,
}

impl SocketInfo {
    pub fn try_new(domain: SocketDomain, sock_type: SocketType, protocol: u32) -> Result<Self, Errno> {
        Ok(SocketInfo {
            poll_identity: core::cell::Cell::new(None),
            domain,
            sock_type,
            protocol,
            state: SocketState::Unbound,
            endpoint_id: next_socket_endpoint_id(),
            peer_endpoint_id: 0,
            peer_idx: None,
            peer_owner_pid: None,
            recv_buf_idx: None,
            send_buf_idx: None,
            shut_rd: false,
            shut_wr: false,
            host_net_handle: None,
            host_connection_id: 0,
            options: crate::IoBuffer::new(),
            linger_onoff: 0,
            linger_seconds: 0,
            bind_device: None,
            tcp_congestion: crate::IoBuffer::copy_from(b"cubic")?,
            bind_addr: [0; 4],
            bind_addr6: [0; 16],
            bind_port: 0,
            peer_addr: [0; 4],
            udp_source_addr: None,
            peer_addr6: [0; 16],
            peer_port: 0,
            peer_cred: None,
            netlink_port: 0,
            netlink_groups: 0,
            shared_backlog_idx: None,
            accept_wake_idx: None,
            dgram_queue: crate::IoBuffer::new(),
            ipv4_multicast_memberships: crate::IoBuffer::new(),
            netlink_queue: crate::IoBuffer::new(),
            global_pipes: true,
            recv_timeout_us: 0,
            send_timeout_us: 0,
            bind_path: (domain == SocketDomain::Unix)
                .then(|| IoRc::try_new(OnceCell::new()))
                .transpose()?,
            connect_error: 0,
            host_tcp_reset: Cell::new(None),
        })
    }

    pub(crate) fn observe_host_tcp_reset(&self) {
        if self.host_tcp_reset.get().is_none() {
            self.host_tcp_reset.set(Some(HostTcpReset::Pending));
        }
    }

    pub(crate) fn host_tcp_was_reset(&self) -> bool {
        self.host_tcp_reset.get().is_some()
    }

    pub(crate) fn host_tcp_reset_pending(&self) -> bool {
        self.host_tcp_reset.get() == Some(HostTcpReset::Pending)
    }

    pub(crate) fn take_host_tcp_reset(&self) -> Option<Errno> {
        if self.host_tcp_reset_pending() {
            self.host_tcp_reset.set(Some(HostTcpReset::Consumed));
            Some(Errno::ECONNRESET)
        } else {
            None
        }
    }

    pub(crate) fn is_tcp(&self) -> bool {
        self.sock_type == SocketType::Stream && matches!(self.domain, SocketDomain::Inet | SocketDomain::Inet6)
    }

    /// The kernel pipes of a connected stream socket: every `AF_UNIX` one, a
    /// TCP connection within this machine, and one the host accepted for a
    /// listener here. `None` for a connection the program opened to the
    /// outside, whose bytes and readiness are the host's.
    pub fn stream_pipes(&self) -> Option<StreamPipes> {
        if self.sock_type != SocketType::Stream || self.state != SocketState::Connected {
            return None;
        }
        let host_peer = match self.domain {
            SocketDomain::Unix => false,
            SocketDomain::Inet | SocketDomain::Inet6 => {
                if self.host_net_handle.is_some() || self.recv_buf_idx.or(self.send_buf_idx).is_none() {
                    return None;
                }
                let pipes = unsafe { crate::pipe::global_pipe_table() };
                self.host_connection_id != 0
                    || [self.recv_buf_idx, self.send_buf_idx].into_iter().flatten()
                        .any(|idx| pipes.get(idx).is_some_and(|pipe| pipe.tcp_connection_id() != 0))
            }
            SocketDomain::Netlink => return None,
        };
        Some(StreamPipes {
            recv: self.recv_buf_idx.map(|idx| idx as u32),
            send: self.send_buf_idx.map(|idx| idx as u32),
            host_peer,
        })
    }

    /// Directly delegated or accepted through a host data stream.
    pub(crate) fn has_host_tcp_endpoint(&self) -> bool {
        self.host_net_handle.is_some() || self.host_connection_id != 0
    }

    #[cfg(test)]
    pub fn new(domain: SocketDomain, sock_type: SocketType, protocol: u32) -> Self {
        Self::try_new(domain, sock_type, protocol).unwrap()
    }

    pub(crate) fn prepare_option(&mut self, level: u32, optname: u32) -> Result<(), Errno> {
        if self.get_option(level, optname).is_none() { self.options.try_reserve(1)?; }
        Ok(())
    }

    /// Set or update a stored socket option.
    pub fn set_option(&mut self, level: u32, optname: u32, value: u32) -> Result<(), Errno> {
        for opt in self.options.iter_mut() {
            if opt.0 == level && opt.1 == optname {
                opt.2 = value;
                return Ok(());
            }
        }
        self.options.try_reserve(1)?;
        self.options.push((level, optname, value));
        Ok(())
    }

    pub(crate) fn unix_bind_path(&self) -> Option<&[u8]> {
        self.bind_path.as_ref()?.get().map(|path| &path[..])
    }

    pub(crate) fn set_unix_bind_path(&self, path: crate::IoBuffer<u8>) -> Result<(), Errno> {
        self.bind_path.as_ref().ok_or(Errno::EINVAL)?.set(path).map_err(|_| Errno::EINVAL)
    }

    /// The exact peer endpoint of this AF_UNIX datagram socket, if connected.
    pub(crate) fn unix_dgram_peer_id(&self) -> Option<u64> {
        (self.domain == SocketDomain::Unix
            && self.sock_type == SocketType::Dgram
            && self.peer_endpoint_id != 0).then_some(self.peer_endpoint_id)
    }

    pub(crate) fn set_unix_dgram_peer(&mut self, endpoint_id: u64) {
        self.peer_owner_pid = None;
        self.peer_idx = None;
        self.peer_endpoint_id = endpoint_id;
    }

    /// Get a stored socket option value.
    pub fn get_option(&self, level: u32, optname: u32) -> Option<u32> {
        for opt in &self.options {
            if opt.0 == level && opt.1 == optname {
                return Some(opt.2);
            }
        }
        None
    }
}

/// Inheritance copies socket metadata until every descriptor can name one
/// endpoint. Packet queues stay with their existing owner; stream pipes and the
/// listener backlog already hold the shared, consumable data.
impl SocketInfo {
    pub fn try_clone(&self) -> Result<Self, Errno> {
        let mut memberships = crate::IoBuffer::try_with_capacity(self.ipv4_multicast_memberships.len())?;
        for membership in &self.ipv4_multicast_memberships { memberships.push(membership.try_clone()?); }
        Ok(SocketInfo {
            poll_identity: core::cell::Cell::new(self.poll_identity.get()),
            domain: self.domain,
            sock_type: self.sock_type,
            protocol: self.protocol,
            state: self.state,
            endpoint_id: self.endpoint_id,
            peer_endpoint_id: self.peer_endpoint_id,
            peer_idx: self.peer_idx,
            peer_owner_pid: self.peer_owner_pid,
            recv_buf_idx: self.recv_buf_idx,
            send_buf_idx: self.send_buf_idx,
            shut_rd: self.shut_rd,
            shut_wr: self.shut_wr,
            host_net_handle: self.host_net_handle,
            host_connection_id: self.host_connection_id,
            options: crate::IoBuffer::copy_from(&self.options)?,
            linger_onoff: self.linger_onoff,
            linger_seconds: self.linger_seconds,
            bind_device: self.bind_device.as_deref().map(crate::IoBuffer::copy_from).transpose()?,
            tcp_congestion: crate::IoBuffer::copy_from(&self.tcp_congestion)?,
            bind_addr: self.bind_addr,
            bind_addr6: self.bind_addr6,
            bind_port: self.bind_port,
            peer_addr: self.peer_addr,
            udp_source_addr: self.udp_source_addr,
            peer_addr6: self.peer_addr6,
            peer_port: self.peer_port,
            peer_cred: self.peer_cred,
            netlink_port: self.netlink_port,
            netlink_groups: self.netlink_groups,
            shared_backlog_idx: self.shared_backlog_idx,
            accept_wake_idx: self.accept_wake_idx,
            dgram_queue: crate::IoBuffer::new(), // consume-once: don't double-deliver
            ipv4_multicast_memberships: memberships,
            netlink_queue: crate::IoBuffer::new(),
            global_pipes: self.global_pipes,
            recv_timeout_us: self.recv_timeout_us,
            send_timeout_us: self.send_timeout_us,
            bind_path: self.bind_path.as_ref().map(|name| {
                let path = name.get().map(|path| crate::IoBuffer::copy_from(path)).transpose()?;
                IoRc::try_new(path.map_or_else(OnceCell::new, OnceCell::from))
            }).transpose()?,
            connect_error: 0, // don't inherit a cached host-delegated failure
            host_tcp_reset: Cell::new(self.host_tcp_reset.get()),
        })
    }
}

type UnixEndpointIndex = crate::PreparedMap<u64, crate::io_owner::IoWeak<SocketEndpointState>>;

struct GlobalUnixEndpoints(UnsafeCell<UnixEndpointIndex>);
// SAFETY: Socket endpoints and their indexes are accessed under the kernel lock.
unsafe impl Sync for GlobalUnixEndpoints {}
static UNIX_ENDPOINTS: GlobalUnixEndpoints =
    GlobalUnixEndpoints(UnsafeCell::new(crate::PreparedMap::new()));

pub(crate) fn unix_endpoint(id: u64) -> Option<SocketEndpoint> {
    let entries = unsafe { &*UNIX_ENDPOINTS.0.get() };
    entries.get(&id)?.upgrade().map(SocketEndpoint)
}

pub(crate) fn notify_unix_datagram_writable(endpoint_id: u64) {
    use wasm_posix_shared::epoll::{EPOLLOUT, EPOLLWRBAND, EPOLLWRNORM};

    crate::wakeup::push_datagram_writable();
    crate::epoll::notify(
        crate::epoll::Source::DatagramCapacity(endpoint_id),
        EPOLLOUT | EPOLLWRNORM | EPOLLWRBAND,
    );
}

struct UnixRegistration {
    endpoint_id: Cell<Option<u64>>,
    named: Cell<bool>,
}

impl Drop for UnixRegistration {
    fn drop(&mut self) {
        if let Some(id) = self.endpoint_id.get() {
            // This is the only weak index entry for the endpoint. Remove it
            // with the owning state, even when an unpublished process dies.
            unsafe { &mut *UNIX_ENDPOINTS.0.get() }.remove(&id);
            if self.named.get() {
                unsafe { crate::unix_socket::global_unix_socket_registry() }.retire_endpoint(id);
            }
        }
    }
}

struct SocketEndpointState {
    info: RefCell<SocketInfo>,
    unix_registration: UnixRegistration,
    rights_graph: Cell<RightsGraphNode>,
}

/// A reference to the one live state shared by a socket's descriptors.
pub(crate) struct SocketEndpoint(crate::io_owner::IoRc<SocketEndpointState>);

/// A reference that names a socket without keeping it open: a queued
/// SCM_RIGHTS message before it is admitted, or a UDP port's binding.
#[derive(Clone)]
pub(crate) struct SocketTransfer(crate::io_owner::IoWeak<SocketEndpointState>);

impl SocketTransfer {
    pub(crate) fn retain(&self) -> Result<SocketEndpoint, Errno> {
        self.0.upgrade().map(SocketEndpoint).ok_or(Errno::EOPNOTSUPP)
    }
}

/// Admitted socket state and the index entry reserved for its publication.
pub(crate) struct PreparedSocketEndpoint {
    endpoint: SocketEndpoint,
    unix_entry: Option<crate::prepared_map::PreparedEntry<u64, crate::io_owner::IoWeak<SocketEndpointState>>>,
}

impl PreparedSocketEndpoint {
    pub(crate) fn new(info: SocketInfo) -> Result<Self, Errno> {
        let id = (info.domain == SocketDomain::Unix).then_some(info.endpoint_id);
        let endpoint = SocketEndpoint::detached(info)?;
        let unix_entry = id.map(|id| {
            let entries = unsafe { &*UNIX_ENDPOINTS.0.get() };
            entries.prepare_io(id, endpoint.0.downgrade())
        }).transpose()?;
        Ok(Self { endpoint, unix_entry })
    }

    pub(crate) fn borrow_mut(&self) -> RefMut<'_, SocketInfo> {
        self.endpoint.borrow_mut()
    }

    fn publish(self) -> SocketEndpoint {
        if let Some(entry) = self.unix_entry {
            self.endpoint.0.unix_registration.endpoint_id.set(Some(*entry.key()));
            unsafe { &mut *UNIX_ENDPOINTS.0.get() }.publish_io(entry);
        }
        self.endpoint
    }
}

impl SocketEndpoint {
    // Fork decoding owns a detached wire snapshot, not another live endpoint.
    fn detached(info: SocketInfo) -> Result<Self, Errno> {
        Ok(Self(crate::io_owner::IoRc::try_new(SocketEndpointState {
            unix_registration: UnixRegistration {
                endpoint_id: Cell::new(None),
                named: Cell::new(info.unix_bind_path().is_some()),
            },
            info: RefCell::new(info),
            rights_graph: Cell::new(RightsGraphNode::default()),
        })?))
    }

    pub(crate) fn borrow(&self) -> Ref<'_, SocketInfo> {
        self.0.info.borrow()
    }

    pub(crate) fn borrow_mut(&self) -> RefMut<'_, SocketInfo> {
        self.0.info.borrow_mut()
    }

    /// Retire resources only when the consumed reference owned the last live
    /// view of the socket. Host I/O runs after the kernel tables are released.
    pub(crate) fn retire(self) -> Option<HostNetClose> {
        let Ok(state) = self.0.try_unwrap() else {
            if has_queued_socket_rights() {
                SOCKET_RIGHTS_NEED_COLLECTION.store(true, Relaxed);
            }
            return None;
        };
        let SocketEndpointState { info, unix_registration, .. } = state;
        drop(unix_registration);
        let socket = info.into_inner();
        let no_linger = socket.linger_onoff != 0 && socket.linger_seconds == 0;
        if let Some(index) = socket.shared_backlog_idx {
            unsafe { shared_listener_backlog_table() }.dec_ref(index);
        }
        if socket.global_pipes {
            let pipes = unsafe { crate::pipe::global_pipe_table() };
            let tcp = socket.is_tcp();
            // Closing with received bytes unread also resets, as on macOS
            // and Linux: the peer must learn that they were lost (RFC 1122,
            // 4.2.2.13).
            let abortive = tcp
                && match (socket.send_buf_idx, socket.recv_buf_idx) {
                    (Some(send), Some(recv)) => {
                        let unread = pipes.get(recv).is_some_and(|pipe| !pipe.is_empty());
                        (no_linger || unread) && pipes.reset_local_tcp(send, recv)
                    }
                    _ => false,
                };
            if let (true, Some(send), Some(recv)) = (tcp && no_linger, socket.send_buf_idx, socket.recv_buf_idx) {
                pipes.reset_host_tcp(send, recv);
            }
            if let Some(index) = socket.send_buf_idx {
                if let Some(pipe) = pipes.get_mut(index) {
                    pipe.close_write_end();
                }
                pipes.free_if_closed(index);
            }
            if let Some(index) = socket.recv_buf_idx {
                if let Some(pipe) = pipes.get_mut(index) {
                    // A read shutdown didn't end the connection for the
                    // peer, so closing afterwards is still orderly.
                    if tcp && !abortive {
                        pipe.close_read_end_orderly();
                    } else {
                        pipe.close_read_end();
                    }
                }
                pipes.free_if_closed(index);
            }
        }
        let host_close = socket.host_net_handle
            .filter(|&handle| host_net_handle_close_ref(handle))
            .map(|handle| HostNetClose { handle, reset: no_linger });
        let unix_datagram = (socket.domain == SocketDomain::Unix && socket.sock_type == SocketType::Dgram)
            .then_some(socket.endpoint_id);
        // Datagram rights must reach the deferred release queue before the
        // caller drains it. Do the drop outside the pipe-table borrow.
        drop(socket);
        if let Some(endpoint_id) = unix_datagram {
            notify_unix_datagram_writable(endpoint_id);
        }
        host_close
    }
}

#[derive(Clone, Copy, Default)]
struct RightsGraphNode {
    incoming: usize,
    reachable: bool,
    next: Option<u64>,
}

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static QUEUED_SOCKET_RIGHTS: AtomicUsize = AtomicUsize::new(0);
static SOCKET_RIGHTS_NEED_COLLECTION: AtomicBool = AtomicBool::new(false);

pub(crate) fn retain_queued_socket_right() {
    QUEUED_SOCKET_RIGHTS.fetch_add(1, Relaxed);
}

pub(crate) fn release_queued_socket_right() {
    let previous = QUEUED_SOCKET_RIGHTS.fetch_sub(1, Relaxed);
    debug_assert_ne!(previous, 0);
}

fn has_queued_socket_rights() -> bool {
    QUEUED_SOCKET_RIGHTS.load(Relaxed) != 0
}

pub(crate) fn socket_rights_collection_pending() -> bool {
    has_queued_socket_rights() && SOCKET_RIGHTS_NEED_COLLECTION.load(Relaxed)
}

/// Visit rights readable through this socket, including connections for
/// which the listener still owns the yet-to-be-accepted receive endpoint.
fn visit_socket_rights(info: &SocketInfo, mut visit: impl FnMut(&SocketEndpoint)) {
    let mut visit_fds = |fds: &crate::pipe::AncillaryFds| {
        for fd in fds {
            if let Some(endpoint) = fd.retained_socket() { visit(endpoint); }
        }
    };
    for packet in &info.dgram_queue {
        visit_fds(&packet.ancillary_fds);
    }
    visit_socket_receive_pipes(info, |index| {
        if let Some(pipe) = unsafe { crate::pipe::global_pipe_table() }.get(index) {
            pipe.visit_ancillary(&mut visit_fds);
        }
    });
}

fn visit_socket_receive_pipes(info: &SocketInfo, mut visit: impl FnMut(usize)) {
    if info.global_pipes {
        if let Some(index) = info.recv_buf_idx { visit(index); }
    }
    if let Some(index) = info.shared_backlog_idx {
        if let Some(backlog) = unsafe { shared_listener_backlog_table() }.entries.get(index) {
            for pending in &backlog.queue { visit(pending.recv_pipe_idx); }
        }
    }
}

fn mark_socket_rights_root(endpoint: &SocketEndpointState, pending: &mut Option<u64>) {
    let mut node = endpoint.rights_graph.get();
    if node.reachable { return; }
    if let Some(id) = endpoint.unix_registration.endpoint_id.get() {
        node.reachable = true;
        node.next = pending.replace(id);
        endpoint.rights_graph.set(node);
    }
}

/// Discard descriptor rights in Unix carrier queues unreachable from any
/// owner outside those queues. Peer links and namespace names do not own
/// sockets. A recvmsg result being installed is outside the carrier graph
/// and remains a root. The worklist is stored in admitted endpoint state
/// because last close must also work when the kernel metadata budget is full.
///
/// Run only after carrier borrows have ended. Drops in this pass enqueue
/// retirement rather than re-entering the endpoint or pipe registry.
pub(crate) fn collect_socket_rights_cycles() {
    if !socket_rights_collection_pending() { return; }
    SOCKET_RIGHTS_NEED_COLLECTION.store(false, Relaxed);

    let endpoints = unsafe { &*UNIX_ENDPOINTS.0.get() };
    for endpoint in endpoints.values().filter_map(|endpoint| endpoint.upgrade()) {
        endpoint.rights_graph.set(RightsGraphNode::default());
    }
    for endpoint in endpoints.values().filter_map(|endpoint| endpoint.upgrade()) {
        visit_socket_rights(&endpoint.info.borrow(), |target| {
            if target.0.unix_registration.endpoint_id.get().is_some() {
                let mut node = target.0.rights_graph.get();
                node.incoming += 1;
                target.0.rights_graph.set(node);
            }
        });
    }
    let mut pending = None;
    for endpoint in endpoints.values().filter_map(|endpoint| endpoint.upgrade()) {
        // The weak-index lookup accounts for the one temporary reference.
        if endpoint.strong_count() - 1 > endpoint.rights_graph.get().incoming {
            mark_socket_rights_root(&endpoint, &mut pending);
        }
    }
    while let Some(id) = pending {
        let endpoint = endpoints.get(&id).and_then(|endpoint| endpoint.upgrade())
            .expect("queued rights worklist lost a live endpoint");
        pending = endpoint.rights_graph.get().next;
        visit_socket_rights(&endpoint.info.borrow(), |target| {
            mark_socket_rights_root(&target.0, &mut pending);
        });
    }
    for endpoint in endpoints.values().filter_map(|endpoint| endpoint.upgrade()) {
        if endpoint.rights_graph.get().reachable { continue; }
        let mut info = endpoint.info.borrow_mut();
        for packet in &mut info.dgram_queue {
            packet.ancillary_fds.clear();
        }
        visit_socket_receive_pipes(&info, |index| {
            if let Some(pipe) = unsafe { crate::pipe::global_pipe_table() }.get_mut(index) {
                pipe.discard_ancillary();
            }
        });
    }
}

/// Process-local slots that name socket endpoints.
pub struct SocketTable {
    entries: crate::IoBuffer<Option<SocketEndpoint>>,
}

impl SocketTable {
    pub fn new() -> Self {
        SocketTable {
            entries: crate::IoBuffer::new(),
        }
    }

    /// Allocate a slot for a new socket. Reuses freed slots.
    pub(crate) fn prepare_additional(&mut self, count: usize) -> Result<(), Errno> {
        let free = self.entries.iter().filter(|entry| entry.is_none()).count();
        self.entries.try_reserve(count.saturating_sub(free))
    }

    pub(crate) fn publish_prepared(&mut self, endpoint: PreparedSocketEndpoint) -> usize {
        self.publish_endpoint(endpoint.publish())
    }

    pub(crate) fn publish_endpoint(&mut self, endpoint: SocketEndpoint) -> usize {
        for i in 0..self.entries.len() {
            if self.entries[i].is_none() {
                self.entries[i] = Some(endpoint);
                return i;
            }
        }
        let idx = self.entries.len();
        self.entries.push(Some(endpoint));
        idx
    }

    pub fn try_alloc(&mut self, info: SocketInfo) -> Result<usize, Errno> {
        self.prepare_additional(1)?;
        Ok(self.publish_prepared(PreparedSocketEndpoint::new(info)?))
    }

    #[cfg(test)]
    pub fn alloc(&mut self, info: SocketInfo) -> usize { self.try_alloc(info).unwrap() }

    pub fn try_clone(&self) -> Result<Self, Errno> {
        let mut entries = crate::IoBuffer::try_with_capacity(self.entries.len())?;
        for entry in &self.entries {
            let copy = match entry {
                Some(endpoint) => Some(SocketEndpoint::detached(endpoint.borrow().try_clone()?)?),
                None => None,
            };
            entries.push(copy);
        }
        Ok(Self { entries })
    }

    /// Share only the live endpoint slots named by inherited descriptors.
    pub(crate) fn share_roots(&self, roots: &[usize]) -> Result<Self, Errno> {
        let Some(&last) = roots.iter().max() else { return Ok(Self::new()) };
        let length = last.checked_add(1).ok_or(Errno::ENOMEM)?;
        let mut entries = crate::IoBuffer::try_with_capacity(length)?;
        for _ in 0..length {
            entries.push(None);
        }
        for &index in roots {
            let endpoint = self.entries.get(index).and_then(Option::as_ref).ok_or(Errno::EBADF)?;
            entries[index] = Some(SocketEndpoint(endpoint.0.clone()));
        }
        Ok(Self { entries })
    }

    /// A fork wire image validates the identity of each inherited slot. Its
    /// scalar fields cannot mint independent transport or queue ownership.
    pub(crate) fn relink_fork_endpoints(&mut self, parent: &Self) -> Result<(), Errno> {
        for (index, entry) in self.entries.iter().enumerate() {
            let Some(decoded) = entry else { continue };
            let original = parent.entries.get(index).and_then(Option::as_ref).ok_or(Errno::EBADF)?;
            if original.borrow().endpoint_id != decoded.borrow().endpoint_id {
                return Err(Errno::EINVAL);
            }
        }
        for (index, entry) in self.entries.iter_mut().enumerate() {
            if entry.is_some() {
                let original = parent.entries[index].as_ref().expect("validated live socket slot");
                *entry = Some(SocketEndpoint(original.0.clone()));
            }
        }
        Ok(())
    }

    /// Remove one owning slot and return a host handle that needs closing.
    pub(crate) fn retire(&mut self, idx: usize) -> Option<HostNetClose> {
        self.entries.get_mut(idx)?.take()?.retire()
    }

    #[cfg(test)]
    fn free(&mut self, idx: usize) {
        if let Some(slot) = self.entries.get_mut(idx) {
            *slot = None;
        }
    }

    pub(crate) fn transfer_at(&self, index: usize) -> Result<SocketTransfer, Errno> {
        let endpoint = self.entries.get(index).and_then(Option::as_ref).ok_or(Errno::EOPNOTSUPP)?;
        // INET bindings and host datagram routes still depend on a
        // process-local slot. Only the Unix registry provides a route that
        // survives both an absent sender and a different receiver slot.
        if endpoint.0.unix_registration.endpoint_id.get().is_none() {
            return Err(Errno::EOPNOTSUPP);
        }
        Ok(SocketTransfer(endpoint.0.downgrade()))
    }

    /// Name the socket at `idx` without keeping it open.
    pub(crate) fn downgrade(&self, idx: usize) -> Result<SocketTransfer, Errno> {
        let endpoint = self.entries.get(idx).and_then(Option::as_ref).ok_or(Errno::EBADF)?;
        Ok(SocketTransfer(endpoint.0.downgrade()))
    }

    /// Get a reference to socket info at `idx`.
    pub fn get(&self, idx: usize) -> Option<Ref<'_, SocketInfo>> {
        self.entries.get(idx)?.as_ref().map(SocketEndpoint::borrow)
    }

    /// Get a mutable reference to socket info at `idx`.
    pub fn get_mut(&self, idx: usize) -> Option<RefMut<'_, SocketInfo>> {
        self.entries.get(idx)?.as_ref().map(SocketEndpoint::borrow_mut)
    }

    pub(crate) fn mark_unix_bound(&self, index: usize) {
        let endpoint = self.entries[index].as_ref().expect("bound endpoint must have a slot");
        endpoint.0.unix_registration.named.set(true);
    }

    /// Associate two sockets whose slots were published in this table.
    pub(crate) fn link_local_peers(&self, first: usize, second: usize) {
        let first_id = self.get(first).expect("first peer slot is published").endpoint_id;
        let second_id = self.get(second).expect("second peer slot is published").endpoint_id;
        {
            let mut first = self.get_mut(first).expect("first peer slot is published");
            first.peer_idx = Some(second);
            first.peer_endpoint_id = second_id;
            first.peer_owner_pid = None;
        }
        let mut peer = self.get_mut(second).expect("second peer slot is published");
        peer.peer_idx = Some(first);
        peer.peer_endpoint_id = first_id;
        peer.peer_owner_pid = None;
    }

    /// Return the number of slots (for iteration).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Insert a socket at a specific index, growing the table if needed.
    /// Used during fork deserialization to preserve socket indices.
    pub fn try_insert_at(&mut self, idx: usize, info: SocketInfo) -> Result<(), Errno> {
        let length = idx.checked_add(1).ok_or(Errno::ENOMEM)?;
        self.entries.try_reserve(length.saturating_sub(self.entries.len()))?;
        let endpoint = SocketEndpoint::detached(info)?;
        while self.entries.len() <= idx {
            self.entries.push(None);
        }
        self.entries[idx] = Some(endpoint);
        Ok(())
    }

    #[cfg(test)]
    pub fn insert_at(&mut self, idx: usize, info: SocketInfo) { self.try_insert_at(idx, info).unwrap(); }

    /// Decode the negative `-(slot + 1)` stored in a socket OFD.
    pub fn index_from_ofd_handle(host_handle: i64) -> Result<usize, Errno> {
        let index = host_handle
            .checked_add(1)
            .and_then(i64::checked_neg)
            .ok_or(Errno::EBADF)?;
        usize::try_from(index).map_err(|_| Errno::EBADF)
    }

    /// Retain only socket slots owned by inherited OFDs.
    ///
    /// WHY: `peer_idx` is an operational process-local endpoint, not an owning
    /// capability. Following it into a slot with no inherited OFD would create
    /// a fake child-local peer that can accept bytes after the real peer has
    /// closed. Edges between two independently inherited roots remain valid;
    /// all other edges are cleared.
    pub fn retain_inherited_roots(&mut self, roots: &[usize]) -> Result<(), Errno> {
        let mut retained = crate::IoBuffer::try_with_capacity(self.entries.len())?;
        retained.resize(self.entries.len(), false);

        // Validate every owning root before mutating the cloned table so an
        // invalid OFD cannot leave a partially filtered child.
        for &root in roots {
            if self.get(root).is_none() {
                return Err(Errno::EBADF);
            }
            retained[root] = true;
        }

        for (index, slot) in self.entries.iter_mut().enumerate() {
            if !retained[index] {
                *slot = None;
                continue;
            }
            if let Some(endpoint) = slot {
                let mut socket = endpoint.borrow_mut();
                if socket.peer_owner_pid.is_none()
                    && socket
                        .peer_idx
                        .is_some_and(|peer| peer >= retained.len() || !retained[peer])
                {
                    socket.peer_idx = None;
                    socket.peer_endpoint_id = 0;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
impl Clone for SocketInfo { fn clone(&self) -> Self { self.try_clone().unwrap() } }

#[cfg(test)]
impl Clone for SocketTable { fn clone(&self) -> Self { self.try_clone().unwrap() } }

// ── Shared listener backlog (cross-process accept queue) ──
//
// In real Linux, a listening socket inherited via fork() shares a single
// accept queue across parent and children — any process can accept a
// pending connection. Our SocketInfo lives in per-process tables, so a
// naive fork+accept model would give each process its own backlog. To
// match POSIX semantics for AF_INET, AF_INET6, and AF_UNIX listeners (the
// typical pre-fork server pattern), we keep the actual pending queue
// in this global table and reference it by index from each forked
// SocketInfo copy.

/// A pending stream connection waiting in a shared accept queue.
pub struct PendingConnection {
    /// Actual destination IPv4 address selected by the routing backend.
    pub local_addr: [u8;4],
    pub peer_addr: [u8; 4],
    pub peer_addr6: [u8; 16],
    /// True when `peer_addr6` is a native IPv6 source. For an IPv4 peer
    /// accepted by a dual-stack IPv6 listener this is false and `peer_addr`
    /// is converted to an IPv4-mapped address at accept time.
    pub peer_is_ipv6: bool,
    pub peer_port: u16,
    /// AF_UNIX: the connecting process's credentials at `connect()`, which
    /// the accepted socket reports through `SO_PEERCRED`. `None` for INET.
    pub peer_cred: Option<PeerCred>,
    /// Recv pipe index (in the global pipe table). Host writes incoming
    /// TCP data here; the accepting process reads from it.
    pub recv_pipe_idx: usize,
    /// Send pipe index (in the global pipe table). The accepting
    /// process writes outgoing TCP data here; host reads and forwards.
    pub send_pipe_idx: usize,
    pub host_connection_id: u32,
}

/// One slot in the shared backlog table.
pub struct SharedBacklog {
    pub queue: crate::IoBuffer<PendingConnection>,
    /// Number of listener endpoints referencing this slot. Descriptors that
    /// inherit a live listener share its reference to the backlog.
    pub ref_count: u32,
    /// True when the slot is allocated; false when freed and reusable.
    pub in_use: bool,
}

pub struct SharedBacklogTable {
    pub entries: crate::IoBuffer<SharedBacklog>,
}

impl SharedBacklogTable {
    pub const fn new() -> Self {
        SharedBacklogTable {
            entries: crate::IoBuffer::new(),
        }
    }

    /// Allocate a new shared backlog slot, reusing freed slots.
    /// Returns the slot index. The slot starts with ref_count=1.
    pub fn try_alloc(&mut self) -> Result<usize, Errno> {
        for i in 0..self.entries.len() {
            if !self.entries[i].in_use {
                self.entries[i].queue.clear();
                self.entries[i].ref_count = 1;
                self.entries[i].in_use = true;
                return Ok(i);
            }
        }
        let idx = self.entries.len();
        self.entries.try_reserve(1)?;
        self.entries.push(SharedBacklog {
            queue: crate::IoBuffer::new(),
            ref_count: 1,
            in_use: true,
        });
        Ok(idx)
    }

    #[cfg(test)]
    pub fn alloc(&mut self) -> usize { self.try_alloc().unwrap() }

    pub fn prepare_push(&mut self, idx: usize) -> Result<(), Errno> {
        let entry = self.entries.get_mut(idx).filter(|entry| entry.in_use).ok_or(Errno::ECONNREFUSED)?;
        entry.queue.try_reserve(1)
    }

    /// Increment the reference count. Called when a fork-child inherits
    /// a listener that already has a shared backlog.
    pub fn add_ref(&mut self, idx: usize) {
        if let Some(entry) = self.entries.get_mut(idx) {
            if entry.in_use {
                entry.ref_count = entry.ref_count.saturating_add(1);
            }
        }
    }

    /// Decrement the reference count. If it reaches zero, free the slot and
    /// close the server endpoints owned by queued, not-yet-accepted
    /// connections.
    pub fn dec_ref(&mut self, idx: usize) {
        let mut abandoned = crate::IoBuffer::new();
        if let Some(entry) = self.entries.get_mut(idx) {
            if !entry.in_use {
                return;
            }
            entry.ref_count = entry.ref_count.saturating_sub(1);
            if entry.ref_count == 0 {
                abandoned = core::mem::take(&mut entry.queue);
                entry.in_use = false;
                crate::outside_pipes::mark_session();
            }
        }
        if abandoned.is_empty() {
            return;
        }
        let pipes = unsafe { crate::pipe::global_pipe_table() };
        for pending in abandoned {
            if let Some(pipe) = pipes.get_mut(pending.recv_pipe_idx) {
                pipe.close_read_end();
            }
            pipes.free_if_closed(pending.recv_pipe_idx);
            if let Some(pipe) = pipes.get_mut(pending.send_pipe_idx) {
                pipe.close_write_end();
            }
            pipes.free_if_closed(pending.send_pipe_idx);
        }
    }

    /// Push a pending connection. Returns true on success.
    pub fn publish_prepared(&mut self, idx: usize, pc: PendingConnection) -> bool {
        if let Some(entry) = self.entries.get_mut(idx) {
            if entry.in_use {
                entry.queue.push(pc);
                return true;
            }
        }
        false
    }

    #[cfg(test)]
    pub fn push(&mut self, idx: usize, pc: PendingConnection) -> bool {
        self.prepare_push(idx).is_ok() && self.publish_prepared(idx, pc)
    }

    /// Pop the oldest pending connection.
    pub fn pop(&mut self, idx: usize) -> Option<PendingConnection> {
        let entry = self.entries.get_mut(idx)?;
        if entry.in_use && !entry.queue.is_empty() {
            Some(entry.queue.remove(0))
        } else {
            None
        }
    }

    pub fn cancel_injected_connection(
        &mut self,
        pipes: &mut crate::pipe::PipeTable,
        recv: usize,
        send: usize,
        token: u32,
    ) -> bool {
        if token == 0 || recv.checked_add(1) != Some(send) { return false; }
        for entry in &mut self.entries {
            if !entry.in_use { continue; }
            let Some(position) = entry.queue.iter().position(|pending| {
                pending.recv_pipe_idx == recv && pending.send_pipe_idx == send
                    && pending.host_connection_id == token
            }) else { continue; };
            entry.queue.remove(position);
            if let Some(pipe) = pipes.get_mut(recv) {
                if pipe.tcp_connection_id() == token { pipe.close_read_end(); }
            }
            pipes.free_if_closed(recv);
            if let Some(pipe) = pipes.get_mut(send) {
                if pipe.tcp_connection_id() == token { pipe.close_write_end(); }
            }
            pipes.free_if_closed(send);
            return true;
        }
        false
    }

    pub(crate) fn has_host_connections(&self, idx: usize) -> bool {
        self.entries.get(idx).is_some_and(|entry| {
            entry.in_use && entry.queue.iter().any(|pending| pending.host_connection_id != 0)
        })
    }

    /// Returns the number of pending connections, or 0 if the slot is invalid.
    pub fn len(&self, idx: usize) -> usize {
        self.entries
            .get(idx)
            .map(|e| if e.in_use { e.queue.len() } else { 0 })
            .unwrap_or(0)
    }
}

pub struct GlobalSharedBacklogTable(pub UnsafeCell<SharedBacklogTable>);
unsafe impl Sync for GlobalSharedBacklogTable {}

pub static SHARED_LISTENER_BACKLOG_TABLE: GlobalSharedBacklogTable =
    GlobalSharedBacklogTable(UnsafeCell::new(SharedBacklogTable::new()));

/// SAFETY: kernel runs single-threaded; callers must not hold a previous
/// reference across calls.
pub unsafe fn shared_listener_backlog_table() -> &'static mut SharedBacklogTable {
    unsafe { &mut *SHARED_LISTENER_BACKLOG_TABLE.0.get() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue_injected_connection(
        backlogs: &mut SharedBacklogTable,
        pipes: &mut crate::pipe::PipeTable,
        backlog: usize,
        capacity: usize,
    ) -> (usize, usize, u32) {
        backlogs.prepare_push(backlog).unwrap();
        let (recv, send) = pipes.alloc_tcp_pair(capacity).unwrap();
        let token = pipes.get(recv).unwrap().tcp_connection_id();
        assert!(backlogs.publish_prepared(backlog, PendingConnection {
            local_addr: [127, 0, 0, 1], peer_addr: [127, 0, 0, 1], peer_addr6: [0; 16],
            peer_is_ipv6: false, peer_port: 12000,
            peer_cred: None, recv_pipe_idx: recv, send_pipe_idx: send, host_connection_id: token,
        }));
        (recv, send, token)
    }

    fn close_injected_host_ends(pipes: &mut crate::pipe::PipeTable, recv: usize, send: usize) {
        pipes.get_mut(recv).unwrap().close_write_end();
        pipes.free_if_closed(recv);
        pipes.get_mut(send).unwrap().close_read_end();
        pipes.free_if_closed(send);
    }

    #[test]
    fn injected_timeout_waves_release_server_endpoints_without_allocation() {
        let mut backlogs = SharedBacklogTable::new();
        let mut pipes = crate::pipe::PipeTable::new();
        let backlog = backlogs.alloc();
        let (recv, send, token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 65536);
        pipes.reset_tcp_connection(recv, send, token).unwrap();
        assert!(backlogs.cancel_injected_connection(&mut pipes, recv, send, token));
        close_injected_host_ends(&mut pipes, recv, send);
        let retained = crate::io_buffer::IO_MEMORY.usage().0;
        let _limit = crate::io_buffer::test_budget(retained + 4 * 65536);
        for _ in 0..100 {
            let (recv, send, token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 65536);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, retained + 4 * 65536);
            pipes.reset_tcp_connection(recv, send, token).unwrap();
            assert!(backlogs.cancel_injected_connection(&mut pipes, recv, send, token));
            assert_eq!(backlogs.len(backlog), 0);
            assert!(!pipes.get(recv).unwrap().has_readers());
            assert!(!pipes.get(send).unwrap().is_write_end_open());
            close_injected_host_ends(&mut pipes, recv, send);
            assert_eq!(pipes.count_active(), 0);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, retained);
        }
    }

    #[test]
    fn injected_cancellation_preserves_an_already_accepted_socket() {
        let mut backlogs = SharedBacklogTable::new();
        let mut pipes = crate::pipe::PipeTable::new();
        let backlog = backlogs.alloc();
        let (recv, send, token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 8);
        let accepted = backlogs.pop(backlog).unwrap();
        pipes.reset_tcp_connection(recv, send, token).unwrap();
        assert!(!backlogs.cancel_injected_connection(&mut pipes, recv, send, token));
        assert!(pipes.get(recv).unwrap().stream_was_reset());
        assert!(pipes.get(send).unwrap().stream_was_reset());
        close_injected_host_ends(&mut pipes, recv, send);
        assert_eq!(pipes.count_active(), 2);
        assert!(pipes.get(accepted.recv_pipe_idx).unwrap().has_readers());
        assert!(pipes.get(accepted.send_pipe_idx).unwrap().is_write_end_open());
        pipes.get_mut(recv).unwrap().close_read_end();
        pipes.free_if_closed(recv);
        pipes.get_mut(send).unwrap().close_write_end();
        pipes.free_if_closed(send);
        assert_eq!(pipes.count_active(), 0);
    }

    #[test]
    fn delayed_injected_cancellation_does_not_remove_a_reused_pair() {
        let mut backlogs = SharedBacklogTable::new();
        let mut pipes = crate::pipe::PipeTable::new();
        let backlog = backlogs.alloc();
        let (recv, send, old_token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 8);
        assert!(!backlogs.cancel_injected_connection(&mut pipes, recv, send, old_token + 1));
        assert_eq!(backlogs.len(backlog), 1);
        pipes.reset_tcp_connection(recv, send, old_token).unwrap();
        assert!(backlogs.cancel_injected_connection(&mut pipes, recv, send, old_token));
        assert!(!backlogs.cancel_injected_connection(&mut pipes, recv, send, old_token));
        close_injected_host_ends(&mut pipes, recv, send);
        let (new_recv, new_send, new_token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 8);
        assert_eq!((new_recv, new_send), (recv, send));
        assert_ne!(new_token, old_token);
        assert_eq!(pipes.reset_tcp_connection(recv, send, old_token), Err(Errno::ENOTCONN));
        assert!(!backlogs.cancel_injected_connection(&mut pipes, recv, send, old_token));
        assert_eq!(backlogs.len(backlog), 1);
        assert!(!pipes.get(new_recv).unwrap().stream_was_reset());
        assert!(backlogs.cancel_injected_connection(&mut pipes, new_recv, new_send, new_token));
        close_injected_host_ends(&mut pipes, new_recv, new_send);
    }

    #[test]
    fn injected_cancellation_does_not_close_a_recycled_half() {
        let mut backlogs = SharedBacklogTable::new();
        let mut pipes = crate::pipe::PipeTable::new();
        let backlog = backlogs.alloc();
        let (recv, send, token) = queue_injected_connection(&mut backlogs, &mut pipes, backlog, 8);
        pipes.discard_unclaimed(recv);
        let replacement = pipes.alloc(crate::pipe::PipeBuffer::new(8));
        assert_eq!(replacement, recv);
        pipes.get_mut(replacement).unwrap().write(b"safe");
        pipes.reset_tcp_connection(recv, send, token).unwrap();
        assert!(backlogs.cancel_injected_connection(&mut pipes, recv, send, token));
        assert_eq!(backlogs.len(backlog), 0);
        assert!(pipes.get(replacement).unwrap().has_readers());
        assert!(pipes.get(replacement).unwrap().is_write_end_open());
        assert!(!pipes.get(replacement).unwrap().stream_was_reset());
        let mut bytes = [0; 4];
        assert_eq!(pipes.get_mut(replacement).unwrap().read(&mut bytes), 4);
        assert_eq!(&bytes, b"safe");
        pipes.get_mut(send).unwrap().close_read_end();
        pipes.free_if_closed(send);
        pipes.discard_unclaimed(replacement);
    }

    #[test]
    fn socket_clone_admits_nested_metadata_and_rolls_back_on_refusal() {
        let mut socket = SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0);
        socket.set_unix_bind_path(crate::IoBuffer::copy_from(b"socket-name").unwrap()).unwrap();
        socket.bind_device = Some(crate::IoBuffer::copy_from(b"lo").unwrap());
        socket.set_option(1, 2, 3).unwrap();
        socket.ipv4_multicast_memberships.try_reserve(1).unwrap();
        socket.ipv4_multicast_memberships.push(Ipv4MulticastMembership {
            group: [239, 1, 2, 3], interface_addr: [127, 0, 0, 1], any_source: true,
            blocked_sources: crate::IoBuffer::copy_from(&[[127, 0, 0, 2]]).unwrap(),
            included_sources: crate::IoBuffer::new(),
        });
        let mut table = SocketTable::new();
        let index = table.try_alloc(socket).unwrap();
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        let copy = table.try_clone().unwrap();
        let copy_bytes = crate::io_buffer::IO_MEMORY.usage().0 - held;
        assert!(copy_bytes > 0);
        drop(copy);
        for allowance in [0, copy_bytes / 2, copy_bytes - 1] {
            let _limit = crate::io_buffer::test_budget(held + allowance);
            assert!(matches!(table.try_clone(), Err(Errno::ENOMEM)));
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        {
            let _limit = crate::io_buffer::test_budget(held);
            assert!(matches!(SocketInfo::try_new(SocketDomain::Inet, SocketType::Stream, 0), Err(Errno::ENOMEM)));
        }
        let socket = table.get(index).unwrap();
        assert_eq!(socket.unix_bind_path(), Some(b"socket-name".as_slice()));
        assert_eq!(socket.ipv4_multicast_memberships[0].blocked_sources, [[127, 0, 0, 2]]);
        drop(socket);
        let next = PreparedSocketEndpoint::new(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0)).unwrap();
        let next_again = PreparedSocketEndpoint::new(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0)).unwrap();
        table.prepare_additional(2).unwrap();
        let held = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(held);
            table.publish_prepared(next);
            table.publish_prepared(next_again);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn network_reference_plan_groups_handles_and_releases_failed_nodes() {
        let mut table = SocketTable::new();
        let mut roots = Vec::new();
        for handle in [920_001, 920_001, 920_002] {
            let mut socket = SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 6);
            socket.host_net_handle = Some(handle);
            roots.push(table.alloc(socket));
        }
        let baseline = crate::io_buffer::IO_MEMORY.usage().0;
        {
            let _limit = crate::io_buffer::test_budget(baseline);
            assert!(matches!(PreparedNetHandleRefs::prepare(&table, &roots), Err(Errno::ENOMEM)));
        }
        crate::prepared_map::fail_after_allocations(1);
        let result = PreparedNetHandleRefs::prepare(&table, &roots);
        crate::prepared_map::fail_after_allocations(usize::MAX);
        assert!(matches!(result, Err(Errno::ENOMEM)));
        assert_eq!(host_net_handle_ref_count(920_001), 0);
        assert_eq!(host_net_handle_ref_count(920_002), 0);
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
        let prepared = PreparedNetHandleRefs::prepare(&table, &roots).unwrap();
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            prepared.publish();
        }
        for (handle, count) in [(920_001, 3), (920_002, 2)] {
            assert_eq!(host_net_handle_ref_count(handle), count);
            for remaining in (0..count).rev() { assert_eq!(host_net_handle_close_ref(handle), remaining == 0); }
        }
        assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, baseline);
    }

    /// The binding tables name a live socket; these tests need only one.
    fn one_udp_socket() -> SocketTable {
        let mut sockets = SocketTable::new();
        sockets.alloc(SocketInfo::new(SocketDomain::Inet, SocketType::Dgram, 0));
        sockets
    }

    #[test]
    fn binding_refusal_preserves_old_endpoint_and_unpublished_child() {
        const PARENT: u32 = 920_010;
        const CHILD: u32 = 920_011;
        let sockets = one_udp_socket();
        udp_register(PARENT, 1, sockets.downgrade(0).unwrap(), [127, 0, 0, 1], 59001, false).unwrap();
        {
            let held = crate::io_buffer::IO_MEMORY.usage().0;
            let _limit = crate::io_buffer::test_budget(held);
            assert_eq!(udp_register(PARENT, 1, sockets.downgrade(0).unwrap(), [127, 0, 0, 1], 59002, false), Err(Errno::ENOMEM));
            assert_eq!(prepare_inet_binding_owners(PARENT, CHILD, 1), Err(Errno::ENOMEM));
            let mut endpoints = udp_endpoints([127, 0, 0, 1], 59001);
            assert_eq!(endpoints.next().map(|endpoint| (endpoint.pid, endpoint.sock_idx)), Some((PARENT, 1)));
            assert_eq!(endpoints.next(), None);
            assert_eq!(udp_endpoints([127, 0, 0, 1], 59002).next(), None);
            assert_eq!(crate::io_buffer::IO_MEMORY.usage().0, held);
        }
        prepare_inet_binding_owners(PARENT, CHILD, 1).unwrap();
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            publish_inet_binding_owners(PARENT, CHILD, 1);
            assert_eq!(udp_endpoints([127, 0, 0, 1], 59001).count(), 2);
        }
        udp_cleanup_process(PARENT);
        udp_cleanup_process(CHILD);
    }

    #[test]
    fn test_create_socket_info() {
        let sock = SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0);
        assert_eq!(sock.domain, SocketDomain::Unix);
        assert_eq!(sock.sock_type, SocketType::Stream);
        assert_eq!(sock.state, SocketState::Unbound);
        assert_eq!(sock.peer_idx, None);
    }

    #[test]
    fn test_socket_table_alloc() {
        let mut table = SocketTable::new();
        let idx = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        assert_eq!(idx, 0);
        assert!(table.get(idx).is_some());
    }

    #[test]
    fn test_socket_table_free() {
        let mut table = SocketTable::new();
        let idx = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        table.free(idx);
        assert!(table.get(idx).is_none());
    }

    #[test]
    fn socket_transport_retires_after_the_last_endpoint_reference() {
        let mut first = SocketTable::new();
        let (send, recv) = unsafe { crate::pipe::global_pipe_table() }
            .try_alloc_unix_stream_pair()
            .unwrap();
        let mut info = SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0);
        info.send_buf_idx = Some(send);
        info.recv_buf_idx = Some(recv);
        info.global_pipes = true;
        let index = first.alloc(info);
        let mut second = first.share_roots(&[index]).unwrap();

        assert_eq!(first.retire(index), None);
        assert!(first.get(index).is_none());
        let pipes = unsafe { crate::pipe::global_pipe_table() };
        assert!(pipes.get(send).unwrap().is_write_end_open());
        assert!(pipes.get(recv).unwrap().has_readers());

        assert_eq!(second.retire(index), None);
        let pipes = unsafe { crate::pipe::global_pipe_table() };
        assert!(!pipes.get(send).unwrap().is_write_end_open());
        assert!(!pipes.get(recv).unwrap().has_readers());
        pipes.get_mut(send).unwrap().close_read_end();
        pipes.get_mut(recv).unwrap().close_write_end();
        pipes.free_if_closed(send);
        pipes.free_if_closed(recv);
    }

    #[test]
    fn test_socket_table_slot_reuse() {
        let mut table = SocketTable::new();
        let idx0 = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        table.free(idx0);
        let idx1 = table.alloc(SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 0));
        assert_eq!(idx0, idx1);
    }

    #[test]
    fn inherited_socket_roots_drop_non_root_peers_and_clear_dangling_edges() {
        let mut table = SocketTable::new();
        let root = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        let peer = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        let retry_only = table.alloc(SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 0));
        table.get_mut(root).unwrap().peer_idx = Some(peer);
        table.get_mut(peer).unwrap().peer_idx = Some(root);

        table.retain_inherited_roots(&[root]).unwrap();
        assert!(table.get(root).is_some());
        assert_eq!(table.get(root).unwrap().peer_idx, None);
        assert!(table.get(peer).is_none());
        assert!(table.get(retry_only).is_none());
    }

    #[test]
    fn inherited_socket_roots_clear_a_dangling_peer() {
        let mut table = SocketTable::new();
        let root = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0));
        table.get_mut(root).unwrap().peer_idx = Some(9);

        assert_eq!(table.retain_inherited_roots(&[root]), Ok(()));
        assert!(table.get(root).is_some());
        assert_eq!(table.get(root).unwrap().peer_idx, None);
    }

    #[test]
    fn inherited_socket_roots_reject_an_invalid_root_without_partial_filtering() {
        let mut table = SocketTable::new();
        let left = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0));
        let right = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0));
        table.get_mut(left).unwrap().peer_idx = Some(right);

        assert_eq!(
            table.retain_inherited_roots(&[left, 99]),
            Err(Errno::EBADF)
        );
        assert_eq!(table.get(left).unwrap().peer_idx, Some(right));
        assert!(table.get(right).is_some());
    }

    #[test]
    fn inherited_socket_roots_preserve_edges_between_two_owning_roots() {
        let mut table = SocketTable::new();
        let left = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0));
        let right = table.alloc(SocketInfo::new(SocketDomain::Unix, SocketType::Dgram, 0));
        let unrelated = table.alloc(SocketInfo::new(SocketDomain::Inet, SocketType::Stream, 0));
        table.get_mut(left).unwrap().peer_idx = Some(right);
        table.get_mut(right).unwrap().peer_idx = Some(left);

        table.retain_inherited_roots(&[left, right]).unwrap();

        assert_eq!(table.get(left).unwrap().peer_idx, Some(right));
        assert_eq!(table.get(right).unwrap().peer_idx, Some(left));
        assert!(table.get(unrelated).is_none());
    }

    #[test]
    fn socket_ofd_handle_decoding_is_checked() {
        assert_eq!(SocketTable::index_from_ofd_handle(-1), Ok(0));
        assert_eq!(SocketTable::index_from_ofd_handle(-2), Ok(1));
        assert_eq!(
            SocketTable::index_from_ofd_handle(0),
            Err(Errno::EBADF)
        );
        assert_eq!(
            SocketTable::index_from_ofd_handle(i64::MAX),
            Err(Errno::EBADF)
        );
    }

    #[test]
    fn test_socket_state_transitions() {
        let mut sock = SocketInfo::new(SocketDomain::Unix, SocketType::Stream, 0);
        assert_eq!(sock.state, SocketState::Unbound);
        sock.state = SocketState::Connected;
        assert_eq!(sock.state, SocketState::Connected);
    }

    #[test]
    fn inherited_inet_bindings_keep_every_owner_until_final_close() {
        const PARENT: u32 = 910_001;
        const CHILD: u32 = 910_002;
        const CONTENDER: u32 = 910_003;
        const UDP4_IDX: usize = 41;
        const UDP6_IDX: usize = 42;
        const DUAL_STACK_TCP_IDX: usize = 43;
        const UDP4_PORT: u16 = 64_901;
        const UDP6_PORT: u16 = 64_902;
        const TCP_PORT: u16 = 64_903;
        const LOOPBACK6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

        for pid in [PARENT, CHILD, CONTENDER] {
            udp_cleanup_process(pid);
            udp6_cleanup_process(pid);
            tcp_cleanup_process(pid);
            tcp6_cleanup_process(pid);
        }

        let sockets = one_udp_socket();
        udp_register(PARENT, UDP4_IDX, sockets.downgrade(0).unwrap(), [127, 0, 0, 1], UDP4_PORT, false).unwrap();
        udp6_register(PARENT, UDP6_IDX, sockets.downgrade(0).unwrap(), LOOPBACK6, UDP6_PORT, false).unwrap();
        // A dual-stack wildcard listener reserves the same socket identity in
        // both protocol-family tables.
        tcp6_register(PARENT, DUAL_STACK_TCP_IDX, [0; 16], TCP_PORT).unwrap();
        tcp_register(PARENT, DUAL_STACK_TCP_IDX, [0, 0, 0, 0], TCP_PORT).unwrap();

        inherit_inet_binding_owners(PARENT, CHILD, UDP4_IDX);
        inherit_inet_binding_owners(PARENT, CHILD, UDP6_IDX);
        inherit_inet_binding_owners(PARENT, CHILD, DUAL_STACK_TCP_IDX);

        let udp4_targets = udp_lookup([127, 0, 0, 1], UDP4_PORT);
        assert!(
            udp4_targets
                .iter()
                .any(|target| target.pid == PARENT && target.sock_idx == UDP4_IDX)
        );
        assert!(
            udp4_targets
                .iter()
                .any(|target| target.pid == CHILD && target.sock_idx == UDP4_IDX)
        );
        let udp6_targets = udp6_lookup(LOOPBACK6, UDP6_PORT);
        assert!(
            udp6_targets
                .iter()
                .any(|target| target.pid == PARENT && target.sock_idx == UDP6_IDX)
        );
        assert!(
            udp6_targets
                .iter()
                .any(|target| target.pid == CHILD && target.sock_idx == UDP6_IDX)
        );

        // Parent close removes only the parent's process-local identity.
        udp_unregister(PARENT, UDP4_IDX);
        udp6_unregister(PARENT, UDP6_IDX);
        tcp_unregister(PARENT, DUAL_STACK_TCP_IDX);
        tcp6_unregister(PARENT, DUAL_STACK_TCP_IDX);

        let udp4_targets = udp_lookup([127, 0, 0, 1], UDP4_PORT);
        assert_eq!(udp4_targets.len(), 1);
        assert_eq!(
            (udp4_targets[0].pid, udp4_targets[0].sock_idx),
            (CHILD, UDP4_IDX)
        );
        let udp6_targets = udp6_lookup(LOOPBACK6, UDP6_PORT);
        assert_eq!(udp6_targets.len(), 1);
        assert_eq!(
            (udp6_targets[0].pid, udp6_targets[0].sock_idx),
            (CHILD, UDP6_IDX)
        );
        assert!(!udp_can_bind(
            CONTENDER,
            1,
            [127, 0, 0, 1],
            UDP4_PORT,
            false
        ));
        assert!(!udp6_can_bind(CONTENDER, 2, LOOPBACK6, UDP6_PORT, false));
        assert!(!tcp_can_bind(CONTENDER, 3, [0, 0, 0, 0], TCP_PORT));
        assert!(!tcp6_can_bind(CONTENDER, 3, [0; 16], TCP_PORT));

        // Final close drops each logical reservation.
        udp_unregister(CHILD, UDP4_IDX);
        udp6_unregister(CHILD, UDP6_IDX);
        tcp_unregister(CHILD, DUAL_STACK_TCP_IDX);
        tcp6_unregister(CHILD, DUAL_STACK_TCP_IDX);
        assert!(udp_lookup([127, 0, 0, 1], UDP4_PORT).is_empty());
        assert!(udp6_lookup(LOOPBACK6, UDP6_PORT).is_empty());
        assert!(udp_can_bind(CONTENDER, 1, [127, 0, 0, 1], UDP4_PORT, false));
        assert!(udp6_can_bind(CONTENDER, 2, LOOPBACK6, UDP6_PORT, false));
        assert!(tcp_can_bind(CONTENDER, 3, [0, 0, 0, 0], TCP_PORT));
        assert!(tcp6_can_bind(CONTENDER, 3, [0; 16], TCP_PORT));
    }

    #[test]
    fn inherited_udp_owner_does_not_merge_reuseaddr_bindings() {
        const PARENT: u32 = 920_001;
        const CHILD: u32 = 920_002;
        const FIRST_IDX: usize = 51;
        const SECOND_IDX: usize = 52;
        const PORT: u16 = 64_904;

        udp_cleanup_process(PARENT);
        udp_cleanup_process(CHILD);
        let sockets = one_udp_socket();
        udp_register(PARENT, FIRST_IDX, sockets.downgrade(0).unwrap(), [0, 0, 0, 0], PORT, true).unwrap();
        udp_register(PARENT, SECOND_IDX, sockets.downgrade(0).unwrap(), [0, 0, 0, 0], PORT, true).unwrap();

        inherit_inet_binding_owners(PARENT, CHILD, FIRST_IDX);
        let targets = udp_lookup([127, 0, 0, 1], PORT);
        assert_eq!(targets.len(), 3);
        assert!(
            targets
                .iter()
                .any(|target| target.pid == CHILD && target.sock_idx == FIRST_IDX)
        );
        assert!(
            !targets
                .iter()
                .any(|target| target.pid == CHILD && target.sock_idx == SECOND_IDX)
        );

        udp_unregister(PARENT, FIRST_IDX);
        udp_unregister(CHILD, FIRST_IDX);
        let targets = udp_lookup([127, 0, 0, 1], PORT);
        assert_eq!(targets.len(), 1);
        assert_eq!((targets[0].pid, targets[0].sock_idx), (PARENT, SECOND_IDX));

        udp_unregister(PARENT, SECOND_IDX);
    }
}
