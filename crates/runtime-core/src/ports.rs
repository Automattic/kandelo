//! The TCP and UDP ports that this machine's sockets hold.
//!
//! A port belongs to its socket, not to a process or a descriptor. It stays
//! taken while anything keeps the socket open: a descriptor in any process, or
//! a message that still carries one. Its last reference releases it.

use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use wasm_posix_shared::Errno;

use crate::process::HostIO;
use crate::session::wire::Endpoint;
use crate::socket::{SocketDomain, SocketEndpoint, SocketState, SocketTransfer};
use crate::IoBuffer;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Tcp,
    Udp,
}

pub(crate) struct Held<A> {
    /// `SocketInfo::endpoint_id` of `socket`.
    owner: u64,
    socket: SocketTransfer,
    address: A,
    port: u16,
    sharing: Sharing,
}

/// With which other sockets a socket shares its port. Both have to agree.
#[derive(Clone, Copy, Default)]
pub(crate) struct Sharing {
    /// `SO_REUSEADDR`: with any other that set it.
    pub address: bool,
    /// `SO_REUSEPORT`: with any other that set it and is of the same effective
    /// user, so that nobody can take a part of another user's datagrams.
    pub port_of_user: Option<u32>,
}

impl Sharing {
    fn agrees(self, other: Self) -> bool {
        (self.address && other.address) || (self.port_of_user.is_some() && self.port_of_user == other.port_of_user)
    }
}

pub(crate) type Table<A> = IoBuffer<Held<A>>;

struct Ports {
    tcp4: Table<[u8; 4]>,
    tcp6: Table<[u8; 16]>,
    udp4: Table<[u8; 4]>,
    udp6: Table<[u8; 16]>,
    /// The UDP sockets that the host also has, by the numbers it knows.
    hosted: IoBuffer<(i32, u64)>,
}

struct GlobalPorts(UnsafeCell<Option<Ports>>);
// SAFETY: Sockets and their ports are accessed under the kernel lock.
unsafe impl Sync for GlobalPorts {}
static PORTS: GlobalPorts = GlobalPorts(UnsafeCell::new(None));

fn ports() -> &'static mut Ports {
    // SAFETY: as above. No borrow outlives the function that takes it.
    unsafe { &mut *PORTS.0.get() }.get_or_insert_with(|| Ports {
        tcp4: IoBuffer::new(),
        tcp6: IoBuffer::new(),
        udp4: IoBuffer::new(),
        udp6: IoBuffer::new(),
        hosted: IoBuffer::new(),
    })
}

pub(crate) trait Address: Copy + Eq + 'static {
    const ANY: Self;
    fn table(transport: Transport) -> &'static mut Table<Self>;
}

impl Address for [u8; 4] {
    const ANY: Self = [0; 4];
    fn table(transport: Transport) -> &'static mut Table<Self> {
        match transport {
            Transport::Tcp => &mut ports().tcp4,
            Transport::Udp => &mut ports().udp4,
        }
    }
}

impl Address for [u8; 16] {
    const ANY: Self = [0; 16];
    fn table(transport: Transport) -> &'static mut Table<Self> {
        match transport {
            Transport::Tcp => &mut ports().tcp6,
            Transport::Udp => &mut ports().udp6,
        }
    }
}

/// Part of a socket's state. Dropping it releases the socket's ports.
#[derive(Default)]
pub(crate) struct Holder(Cell<Option<u64>>);

impl Drop for Holder {
    fn drop(&mut self) {
        if let Some(owner) = self.0.get() {
            release(owner);
        }
    }
}

pub(crate) fn is_free<A: Address>(transport: Transport, address: A, port: u16, sharing: Sharing) -> bool {
    A::table(transport).iter().all(|held| {
        held.port != port
            || held.sharing.agrees(sharing)
            || (held.address != A::ANY && address != A::ANY && held.address != address)
    })
}

pub(crate) fn hold<A: Address>(
    transport: Transport,
    socket: &SocketEndpoint,
    address: A,
    port: u16,
    sharing: Sharing,
) -> Result<(), Errno> {
    if port == 0 {
        return Err(Errno::EINVAL);
    }
    if !is_free(transport, address, port, sharing) {
        return Err(Errno::EADDRINUSE);
    }
    let owner = socket.borrow().endpoint_id;
    A::table(transport).try_reserve(1)?;
    A::table(transport).push(Held { owner, socket: socket.downgrade(), address, port, sharing });
    socket.port_holder().0.set(Some(owner));
    if transport == Transport::Udp {
        crate::outside_pipes::mark_session();
    }
    Ok(())
}

/// Give up every port that `owner` holds.
fn release(owner: u64) {
    let ports = ports();
    let datagram_ports = ports.udp4.len();
    ports.tcp4.retain(|held| held.owner != owner);
    ports.tcp6.retain(|held| held.owner != owner);
    ports.udp4.retain(|held| held.owner != owner);
    ports.udp6.retain(|held| held.owner != owner);
    if ports.udp4.len() != datagram_ports {
        crate::outside_pipes::mark_session();
    }
    if ports.hosted.iter().any(|&(_, hosted)| hosted == owner) && !HOST_IS_BEHIND.swap(true, Ordering::Relaxed) {
        crate::wakeup::push_device_notice();
    }
}

/// Undo a `hold` of which a later step failed.
pub(crate) fn give_up(socket: &SocketEndpoint) {
    if let Some(owner) = socket.port_holder().0.take() {
        release(owner);
    }
}

/// The first of the ports a socket gets when it asks for any: the dynamic ports
/// of RFC 6335, which end at 65535.
const FIRST_EPHEMERAL: u16 = 49152;

#[cfg(not(test))]
fn with_next_ephemeral<R>(f: impl FnOnce(&AtomicU16) -> R) -> R {
    static NEXT: AtomicU16 = AtomicU16::new(FIRST_EPHEMERAL);
    f(&NEXT)
}

/// Tests run at the same time, each on a thread of its own.
#[cfg(test)]
fn with_next_ephemeral<R>(f: impl FnOnce(&AtomicU16) -> R) -> R {
    std::thread_local! {
        static NEXT: AtomicU16 = const { AtomicU16::new(FIRST_EPHEMERAL) };
    }
    NEXT.with(f)
}

/// The port that [`take_ephemeral`] gives out next.
pub(crate) fn peek_ephemeral() -> u16 {
    with_next_ephemeral(|next| next.load(Ordering::Relaxed))
}

/// Give out a port for a socket that asked for any, whether or not one holds it.
///
/// One counter serves every process, so a closed socket's port comes round
/// again only after all the others. A datagram still on its way to that socket,
/// or a retransmission of one, then finds no unrelated new socket in its place.
/// Linux, FreeBSD and macOS pick at random for the same effect.
///
/// The caller holds the kernel lock, so peeking and taking agree.
pub(crate) fn take_ephemeral() -> u16 {
    with_next_ephemeral(|next| {
        let port = next.load(Ordering::Relaxed);
        next.store(port.checked_add(1).unwrap_or(FIRST_EPHEMERAL), Ordering::Relaxed);
        port
    })
}

#[cfg(test)]
pub(crate) fn set_next_ephemeral(port: u16) {
    with_next_ephemeral(|next| next.store(port, Ordering::Relaxed));
}

/// The sockets that take what goes to this address and port, in any process.
pub(crate) fn sockets<A: Address>(transport: Transport, to: A, port: u16) -> impl Iterator<Item = SocketEndpoint> {
    (0..)
        .map_while(move |index| A::table(transport).get(index))
        .filter(move |held| held.port == port && (held.address == A::ANY || held.address == to))
        .filter_map(|held| held.socket.retain().ok())
}

/// The server that listens at this address and port.
pub(crate) fn listener<A: Address>(to: A, port: u16) -> Option<SocketEndpoint> {
    sockets(Transport::Tcp, to, port).find(|socket| socket.borrow().state == SocketState::Listening)
}

/// The server for a connection that the host brings. The host opens a port of
/// the computer, not an address of the machine, so a server on that port will
/// do if none listens at the address.
pub(crate) fn listener_for_host(to: Endpoint) -> Option<SocketEndpoint> {
    fn on_port<A: Address>(port: u16) -> Option<SocketEndpoint> {
        let table = A::table(Transport::Tcp);
        table.iter().filter(|held| held.port == port).filter_map(|held| held.socket.retain().ok())
            .find(|socket| socket.borrow().state == SocketState::Listening)
    }
    listener(to.address, to.port)
        .or_else(|| on_port::<[u8; 4]>(to.port))
        .or_else(|| on_port::<[u8; 16]>(to.port))
}

/// Where servers listen for IPv4 clients, with their sockets' endpoint ids.
/// One that listens on every IPv6 address takes them, too, unless it asked not
/// to; it then holds the IPv4 port as well.
pub fn listening() -> impl Iterator<Item = (u64, Endpoint)> {
    <[u8; 4]>::table(Transport::Tcp).iter().filter_map(|held| {
        let socket = held.socket.retain().ok()?;
        let info = socket.borrow();
        let takes_ipv4 = info.domain == SocketDomain::Inet || crate::syscalls::takes_ipv4(&info);
        (info.state == SocketState::Listening && takes_ipv4)
            .then_some((held.owner, Endpoint { address: held.address, port: held.port }))
    })
}

/// Where IPv4 datagram sockets are bound.
pub fn udp_bound() -> alloc::vec::Vec<Endpoint> {
    let table = <[u8; 4]>::table(Transport::Udp);
    table.iter().map(|held| Endpoint { address: held.address, port: held.port }).collect()
}

/// Whether the host still has sockets for datagram ports that were released.
static HOST_IS_BEHIND: AtomicBool = AtomicBool::new(false);

pub fn host_is_behind() -> bool {
    HOST_IS_BEHIND.load(Ordering::Relaxed)
}

/// Have the host receive datagrams for a port that `socket` holds.
pub(crate) fn host_udp(host: &mut dyn HostIO, socket: &SocketEndpoint, address: [u8; 4], port: u16) -> Result<(), Errno> {
    // The host may still have the port's previous socket.
    settle(host);
    let owner = socket.borrow().endpoint_id;
    ports().hosted.try_reserve(1)?;
    let number = crate::socket::allocate_host_net_handle()?;
    host.host_udp_bind(number, &address, port)?;
    ports().hosted.push((number, owner));
    Ok(())
}

/// Tell the host which datagram ports were released.
pub fn settle(host: &mut dyn HostIO) {
    if !HOST_IS_BEHIND.swap(false, Ordering::Relaxed) {
        return;
    }
    let is_held = |owner: u64| ports().udp4.iter().any(|held| held.owner == owner);
    while let Some(index) = ports().hosted.iter().position(|&(_, owner)| !is_held(owner)) {
        let (number, _) = ports().hosted.swap_remove(index);
        let _ = host.host_udp_unbind(number);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::NoopHost;
    use crate::process_table::ProcessTable;
    use crate::socket::{SocketInfo, SocketTable, SocketType};
    use crate::syscalls::{sys_accept, sys_bind, sys_close, sys_connect, sys_getsockname, sys_listen, sys_socket};
    use wasm_posix_shared::socket::{AF_INET, AF_INET6, SOCK_DGRAM, SOCK_STREAM};

    const ALONE: Sharing = Sharing { address: false, port_of_user: None };
    const REUSE_ADDRESS: Sharing = Sharing { address: true, port_of_user: None };
    const LOCAL: [u8; 4] = [127, 0, 0, 1];
    const LOCAL6: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

    fn sockaddr(address: [u8; 4], port: u16) -> [u8; 16] {
        let mut out = [0; 16];
        out[0] = AF_INET as u8;
        out[2..4].copy_from_slice(&port.to_be_bytes());
        out[4..8].copy_from_slice(&address);
        out
    }

    fn sockaddr6(address: [u8; 16], port: u16) -> [u8; 28] {
        let mut out = [0; 28];
        out[0] = AF_INET6 as u8;
        out[2..4].copy_from_slice(&port.to_be_bytes());
        out[8..24].copy_from_slice(&address);
        out
    }

    fn sockets_of(domain: SocketDomain, sock_type: SocketType, count: usize) -> SocketTable {
        let mut table = SocketTable::new();
        for _ in 0..count {
            table.alloc(SocketInfo::new(domain, sock_type, 0));
        }
        table
    }

    #[test]
    fn a_port_stays_taken_until_the_last_reference_to_its_socket() {
        const PORT: u16 = 64_901;
        let mut parent = sockets_of(SocketDomain::Inet6, SocketType::Stream, 1);
        // A server for IPv4 and IPv6 holds the port in both.
        hold(Transport::Tcp, parent.endpoint(0).unwrap(), [0; 16], PORT, ALONE).unwrap();
        hold(Transport::Tcp, parent.endpoint(0).unwrap(), [0; 4], PORT, ALONE).unwrap();
        let mut child = parent.share_roots(&[0]).unwrap();
        // A decoded copy of the state is no reference.
        drop(parent.try_clone().unwrap());
        parent.retire(0);
        assert!(!is_free(Transport::Tcp, LOCAL6, PORT, ALONE));
        assert!(!is_free(Transport::Tcp, LOCAL, PORT, ALONE));
        assert!(is_free(Transport::Udp, LOCAL, PORT, ALONE));
        child.retire(0);
        assert!(is_free(Transport::Tcp, LOCAL6, PORT, ALONE));
        assert!(is_free(Transport::Tcp, LOCAL, PORT, ALONE));
    }

    #[test]
    fn sockets_that_share_a_port_hold_it_separately() {
        const PORT: u16 = 64_904;
        let mut table = sockets_of(SocketDomain::Inet, SocketType::Dgram, 2);
        hold(Transport::Udp, table.endpoint(0).unwrap(), [0; 4], PORT, REUSE_ADDRESS).unwrap();
        hold(Transport::Udp, table.endpoint(1).unwrap(), LOCAL, PORT, REUSE_ADDRESS).unwrap();
        assert_eq!(sockets(Transport::Udp, LOCAL, PORT).count(), 2);
        assert_eq!(sockets(Transport::Udp, [10, 0, 0, 1], PORT).count(), 1);
        table.retire(0);
        assert_eq!(sockets(Transport::Udp, LOCAL, PORT).count(), 1);
        assert!(!is_free(Transport::Udp, LOCAL, PORT, ALONE));
        table.retire(1);
    }

    #[test]
    fn sockets_share_a_port_if_both_asked_in_the_same_way() {
        const PORT: u16 = 64_905;
        let reuse_port = |uid| Sharing { address: false, port_of_user: Some(uid) };
        let both = Sharing { address: true, port_of_user: Some(1000) };
        let mut table = sockets_of(SocketDomain::Inet, SocketType::Dgram, 1);
        for (held, wanted, shares) in [
            (reuse_port(1000), reuse_port(1000), true),
            (reuse_port(1000), reuse_port(1001), false),
            (reuse_port(1000), ALONE, false),
            (reuse_port(1000), REUSE_ADDRESS, false),
            (both, reuse_port(1000), true),
            (both, REUSE_ADDRESS, true),
        ] {
            hold(Transport::Udp, table.endpoint(0).unwrap(), LOCAL, PORT, held).unwrap();
            assert_eq!(is_free(Transport::Udp, [0; 4], PORT, wanted), shares);
            give_up(table.endpoint(0).unwrap());
        }
        table.retire(0);
    }

    #[test]
    fn a_refused_hold_changes_nothing() {
        const PORT: u16 = 59_001;
        let mut table = sockets_of(SocketDomain::Inet, SocketType::Dgram, 2);
        hold(Transport::Udp, table.endpoint(0).unwrap(), LOCAL, PORT, ALONE).unwrap();
        assert_eq!(hold(Transport::Udp, table.endpoint(1).unwrap(), [0; 4], PORT, REUSE_ADDRESS), Err(Errno::EADDRINUSE));
        let udp = <[u8; 4]>::table(Transport::Udp);
        while udp.capacity() > udp.len() {
            udp.push(Held { owner: 0, socket: table.endpoint(0).unwrap().downgrade(), address: LOCAL, port: 0, sharing: ALONE });
        }
        {
            let _limit = crate::io_buffer::test_budget(crate::io_buffer::IO_MEMORY.usage().0);
            assert_eq!(hold(Transport::Udp, table.endpoint(1).unwrap(), LOCAL, PORT + 1, ALONE), Err(Errno::ENOMEM));
        }
        release(0);
        assert_eq!(sockets(Transport::Udp, LOCAL, PORT).count(), 1);
        assert_eq!(sockets(Transport::Udp, LOCAL, PORT + 1).count(), 0);
        table.retire(0);
        table.retire(1);
    }

    #[test]
    fn a_client_finds_a_server_in_any_process() {
        let mut host = NoopHost;
        let mut table = ProcessTable::new();
        let (server, client) = (table.create_process().unwrap(), table.create_process().unwrap());
        let cases: [(u32, &[u8], &[u8]); 2] = [
            (AF_INET, &sockaddr([0; 4], 64_907), &sockaddr(LOCAL, 64_907)),
            (AF_INET6, &sockaddr6([0; 16], 64_908), &sockaddr6(LOCAL6, 64_908)),
        ];
        for (domain, bind, connect) in cases {
            let process = table.get_mut(server).unwrap();
            let listener = sys_socket(process, &mut host, domain, SOCK_STREAM, 0).unwrap();
            sys_bind(process, &mut host, listener, bind).unwrap();
            let process = table.get_mut(client).unwrap();
            let fd = sys_socket(process, &mut host, domain, SOCK_STREAM, 0).unwrap();
            // A bound port that nobody listens on refuses.
            assert_eq!(sys_connect(process, &mut host, fd, connect), Err(Errno::ECONNREFUSED));
            sys_listen(table.get_mut(server).unwrap(), &mut host, listener, 1).unwrap();
            sys_connect(table.get_mut(client).unwrap(), &mut host, fd, connect).unwrap();
            let process = table.get_mut(server).unwrap();
            let accepted = sys_accept(process, &mut host, listener).unwrap();
            if domain == AF_INET {
                let mut name = [0; 16];
                sys_getsockname(process, accepted, &mut name).unwrap();
                assert_eq!(name, connect, "the address that the client used");
            }
        }
        table.remove_process(server).unwrap();
        table.remove_process(client).unwrap();
    }

    #[test]
    fn a_connection_from_the_host_prefers_the_server_at_its_address() {
        const PORT: u16 = 64_909;
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        host.network_interface = crate::netif::InterfaceConfig::validated([10, 88, 0, 2], [255, 255, 255, 0]);
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        let mut ids = alloc::vec::Vec::new();
        for address in [LOCAL, [10, 88, 0, 2]] {
            let fd = sys_socket(process, &mut host, AF_INET, SOCK_STREAM, 0).unwrap();
            sys_bind(process, &mut host, fd, &sockaddr(address, PORT)).unwrap();
            sys_listen(process, &mut host, fd, 1).unwrap();
            ids.push(listener(address, PORT).unwrap().borrow().endpoint_id);
        }
        let chosen = |address| {
            listener_for_host(Endpoint { address, port: PORT }).map(|socket| socket.borrow().endpoint_id)
        };
        assert_eq!(chosen(LOCAL), Some(ids[0]));
        assert_eq!(chosen([10, 88, 0, 2]), Some(ids[1]));
        // The computer's port has no address of the machine.
        assert_eq!(chosen([192, 168, 1, 5]), Some(ids[0]));
        table.remove_process(pid).unwrap();
        assert_eq!(chosen(LOCAL), None);
    }

    #[test]
    fn the_host_keeps_a_datagram_port_until_its_socket_ends() {
        const PORT: u16 = 64_910;
        settle(&mut NoopHost);
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let process = table.get_mut(parent).unwrap();
        let fd = sys_socket(process, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
        sys_bind(process, &mut host, fd, &sockaddr([0; 4], PORT)).unwrap();
        let [(first, true)] = host.udp_ports[..] else { panic!("one port was bound") };
        let child = table.fork_process_for_caller(parent, parent).unwrap();
        sys_close(table.get_mut(parent).unwrap(), &mut host, fd).unwrap();
        settle(&mut host);
        assert_eq!(host.udp_ports.len(), 1, "the child still receives");
        let process = table.get_mut(child).unwrap();
        sys_close(process, &mut host, fd).unwrap();
        // The port can be bound again at once, so the host must free it first.
        let fd = sys_socket(process, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
        sys_bind(process, &mut host, fd, &sockaddr([0; 4], PORT)).unwrap();
        let [_, (freed, false), (second, true)] = host.udp_ports[..] else { panic!("the port moved: {:?}", host.udp_ports) };
        assert_eq!(freed, first);
        assert_ne!(second, first);
        table.remove_process(parent).unwrap();
        table.remove_process(child).unwrap();
        settle(&mut host);
        assert_eq!(host.udp_ports.last(), Some(&(second, false)));
    }
}
