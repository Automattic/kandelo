//! The TCP and UDP ports that this computer's sockets hold.
//!
//! A port belongs to its socket, not to a process or a descriptor. It stays
//! taken while anything keeps the socket open: a descriptor in any process, or
//! a message that still carries one. Its last reference releases it.

use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};
use kandelo_shared::Errno;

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
    /// user, so that nobody can take a part of another user's datagrams or
    /// connections.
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

/// Change how `owner` shares the ports it holds, for the sockets that ask for
/// them from now on.
pub(crate) fn share(owner: u64, sharing: impl Fn(&mut Sharing)) {
    fn each<A>(table: &mut Table<A>, owner: u64, sharing: &impl Fn(&mut Sharing)) {
        table.iter_mut().filter(|held| held.owner == owner).for_each(|held| sharing(&mut held.sharing));
    }
    let ports = ports();
    each(&mut ports.tcp4, owner, &sharing);
    each(&mut ports.tcp6, owner, &sharing);
    each(&mut ports.udp4, owner, &sharing);
    each(&mut ports.udp6, owner, &sharing);
}

/// Give up every port that `owner` holds.
fn release(owner: u64) {
    let ports = ports();
    let datagram_ports = ports.udp4.len();
    fn keep<A>(held: &Held<A>, owner: u64) -> bool {
        if held.owner == owner {
            with_ephemeral(|ephemeral| ephemeral.closed(held.port));
        }
        held.owner != owner
    }
    ports.tcp4.retain(|held| keep(held, owner));
    ports.tcp6.retain(|held| keep(held, owner));
    ports.udp4.retain(|held| keep(held, owner));
    ports.udp6.retain(|held| keep(held, owner));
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
const EPHEMERAL_PORTS: usize = u16::MAX as usize + 1 - FIRST_EPHEMERAL as usize;

/// How many of the ports that have gone unused longest may come next.
const CANDIDATES: usize = EPHEMERAL_PORTS / 2;

/// The line in which ports wait to be given out to sockets that ask for any.
///
/// One line serves every process. The next port is a random one of the first
/// [`CANDIDATES`]. A port goes to the end when it is given out, and again when
/// the socket that held it closes. This does two things:
///
/// - Nobody can tell the next port from the last (RFC 6056), not even a program
///   that has watched every port so far. Whoever can guess a port can send to it,
///   or take it first.
/// - A closed socket's port waits until at least as many others have been used,
///   however long the socket was open. A datagram still on its way to that
///   socket, or a retransmission of one, then finds no unrelated new socket in
///   its place. Picking from all ports could give one out again at once. Other
///   systems also keep a closed TCP connection's ports for a while (TIME-WAIT);
///   Kandelo doesn't.
///
/// A connection's own end may have a port that no socket holds here. It waits
/// from when it was given out, because nothing finds such a connection by port.
#[derive(Default)]
struct Ephemeral {
    /// What to add to the first port: the line, as a ring that starts at `next`.
    /// Empty until the computer's first Internet socket, which means numeric order.
    line: alloc::vec::Vec<u16>,
    /// Where the port is that comes next. It is chosen already.
    next: usize,
    /// The host's random numbers, from which every choice follows. A port can be
    /// needed where the host can't be asked, and nobody can work out the secret
    /// from the ports. None: always the first in line.
    secret: Option<[u8; 32]>,
    choices: u64,
}

impl Ephemeral {
    const fn new() -> Self {
        Self { line: alloc::vec::Vec::new(), next: 0, secret: None, choices: 0 }
    }

    fn port(&self) -> u16 {
        FIRST_EPHEMERAL + self.line.get(self.next).copied().unwrap_or(self.next as u16)
    }

    fn start(&mut self, secret: Option<[u8; 32]>) -> Result<(), Errno> {
        self.line.try_reserve_exact(EPHEMERAL_PORTS).map_err(|_| Errno::ENOMEM)?;
        self.line.extend(0..EPHEMERAL_PORTS as u16);
        self.secret = secret;
        self.choose();
        Ok(())
    }

    /// Choose the port that comes next.
    fn choose(&mut self) {
        let Some(secret) = self.secret else { return };
        let digest = Sha256::new().chain_update(secret).chain_update(self.choices.to_le_bytes()).finalize();
        self.choices += 1;
        let ahead = usize::from(u16::from_le_bytes([digest[0], digest[1]])) % CANDIDATES;
        self.line.swap(self.next, (self.next + ahead) % EPHEMERAL_PORTS);
    }

    /// Send the port that comes next to the end of the line, and choose another.
    fn advance(&mut self) {
        self.next = (self.next + 1) % EPHEMERAL_PORTS;
        self.choose();
    }

    /// Send a port to the end of the line. Searches from the end, where the port
    /// of a socket that was open only briefly still is.
    fn closed(&mut self, port: u16) {
        let Some(port) = port.checked_sub(FIRST_EPHEMERAL).filter(|_| !self.line.is_empty()) else { return };
        let was_next = self.line[self.next] == port;
        let mut moved = port;
        for back in 1..=EPHEMERAL_PORTS {
            core::mem::swap(&mut self.line[(self.next + EPHEMERAL_PORTS - back) % EPHEMERAL_PORTS], &mut moved);
            if moved == port {
                break;
            }
        }
        if was_next {
            self.choose();
        }
    }
}

#[cfg(not(test))]
fn with_ephemeral<R>(f: impl FnOnce(&mut Ephemeral) -> R) -> R {
    struct Global(UnsafeCell<Ephemeral>);
    // SAFETY: the caller holds the kernel lock.
    unsafe impl Sync for Global {}
    static EPHEMERAL: Global = Global(UnsafeCell::new(Ephemeral::new()));
    // SAFETY: as above. No `f` comes back here.
    f(unsafe { &mut *EPHEMERAL.0.get() })
}

/// Tests run at the same time, each on a thread of its own.
#[cfg(test)]
fn with_ephemeral<R>(f: impl FnOnce(&mut Ephemeral) -> R) -> R {
    std::thread_local! {
        static EPHEMERAL: core::cell::RefCell<Ephemeral> = const { core::cell::RefCell::new(Ephemeral::new()) };
    }
    EPHEMERAL.with_borrow_mut(f)
}

/// Have [`take_ephemeral`] give out random ports, before the computer's first
/// Internet socket.
pub(crate) fn start_ephemeral(host: &mut dyn HostIO) -> Result<(), Errno> {
    with_ephemeral(|ephemeral| {
        if !ephemeral.line.is_empty() {
            return Ok(());
        }
        // An image build has to do the same each time.
        let secret = (!crate::image_build_determinism::is_enabled()).then(|| {
            let mut secret = [0; 32];
            // Without random numbers anyone can tell the next port, but it works.
            let _ = host.host_getrandom(&mut secret);
            secret
        });
        ephemeral.start(secret)
    })
}

/// The port that [`take_ephemeral`] gives out next.
pub(crate) fn peek_ephemeral() -> u16 {
    with_ephemeral(|ephemeral| ephemeral.port())
}

/// Give out a port for a socket that asked for any, whether or not one holds it.
///
/// The caller holds the kernel lock, so peeking and taking agree.
pub(crate) fn take_ephemeral() -> u16 {
    with_ephemeral(|ephemeral| {
        let port = ephemeral.port();
        ephemeral.advance();
        port
    })
}

/// Give out a port that `is_free` accepts.
pub(crate) fn find_ephemeral(is_free: impl Fn(u16) -> bool) -> Option<u16> {
    (0..EPHEMERAL_PORTS).map(|_| take_ephemeral()).find(|&port| is_free(port))
        // Random turns can miss a port. This matters only when almost none is free.
        .or_else(|| (FIRST_EPHEMERAL..=u16::MAX).find(|&port| is_free(port)))
}

/// Give out this port next, and then the others in numeric order.
#[cfg(test)]
pub(crate) fn set_next_ephemeral(port: u16) {
    with_ephemeral(|ephemeral| {
        *ephemeral = Ephemeral::new();
        ephemeral.start(None).unwrap();
        ephemeral.next = usize::from(port - FIRST_EPHEMERAL);
    });
}

/// The sockets that take what goes to this address and port, in any process.
pub(crate) fn sockets<A: Address>(transport: Transport, to: A, port: u16) -> impl Iterator<Item = SocketEndpoint> {
    (0..)
        .map_while(move |index| A::table(transport).get(index))
        .filter(move |held| held.port == port && (held.address == A::ANY || held.address == to))
        .filter_map(|held| held.socket.retain().ok())
}

/// The server for a connection to this address and port from the port `client`.
/// One that listens at the address comes before one that listens on every
/// address.
pub(crate) fn listener<A: Address>(to: A, port: u16, client: u16) -> Option<SocketEndpoint> {
    one_listening(to, port, client).or_else(|| one_listening(A::ANY, port, client))
}

/// The server for a connection that the host brings. The host opens a port of
/// the host system, not an address of the computer, so a server on that port will
/// do if none listens at the address.
pub(crate) fn listener_for_host(to: Endpoint, client: u16) -> Option<SocketEndpoint> {
    fn on_port<A: Address>(port: u16, client: u16) -> Option<SocketEndpoint> {
        let (address, _) = listening_on::<A>(port).next()?;
        one_listening(address, port, client)
    }
    listener(to.address, to.port, client)
        .or_else(|| on_port::<[u8; 4]>(to.port, client))
        .or_else(|| on_port::<[u8; 16]>(to.port, client))
}

/// The sockets that listen on this port, each with its address.
fn listening_on<A: Address>(port: u16) -> impl Iterator<Item = (A, SocketEndpoint)> {
    A::table(Transport::Tcp).iter().filter(move |held| held.port == port)
        .filter_map(|held| Some((held.address, held.socket.retain().ok()?)))
        .filter(|(_, socket)| socket.borrow().state == SocketState::Listening)
}

/// One of the sockets that listen at exactly this address and port.
///
/// Those that share it with `SO_REUSEPORT` divide its connections by the
/// client's port. Clients' ports can follow a pattern (Linux tries even ones
/// first), so they are mixed.
fn one_listening<A: Address>(address: A, port: u16, client: u16) -> Option<SocketEndpoint> {
    let servers = || listening_on::<A>(port).filter(|&(at, _)| at == address);
    let mixed = u32::from(client).wrapping_mul(0x9e37_79b1);
    let chosen = (u64::from(mixed) * servers().count() as u64) >> u32::BITS;
    servers().nth(chosen as usize).map(|(_, socket)| socket)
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
    use crate::syscalls::{sys_accept, sys_bind, sys_close, sys_connect, sys_getsockname, sys_listen, sys_setsockopt, sys_socket};
    use kandelo_shared::socket::{AF_INET, AF_INET6, SOCK_DGRAM, SOCK_STREAM, SOL_SOCKET, SO_REUSEADDR, SO_REUSEPORT};

    fn automatic_ports(secret: u8, count: usize) -> Vec<u16> {
        let mut ephemeral = Ephemeral::new();
        ephemeral.start(Some([secret; 32])).unwrap();
        (0..count).map(|_| (ephemeral.port(), ephemeral.advance()).0).collect()
    }

    #[test]
    fn automatic_ports_are_random() {
        const ROUNDS: usize = 8;
        let ports = automatic_ports(1, ROUNDS * EPHEMERAL_PORTS);
        assert_eq!(ports, automatic_ports(1, ports.len()));
        assert_eq!(ports.iter().collect::<std::collections::BTreeSet<_>>().len(), EPHEMERAL_PORTS);

        // Having seen one round doesn't tell the next, nor one port the next one.
        let rounds: Vec<_> = ports.chunks(EPHEMERAL_PORTS).collect();
        for pair in rounds.windows(2) {
            assert!(pair[0].iter().zip(pair[1]).filter(|(one, next)| one == next).count() < 20);
            let follows = |round: &[u16]| round.windows(2).map(|pair| (pair[0], pair[1])).collect::<std::collections::BTreeSet<_>>();
            assert!(follows(pair[0]).intersection(&follows(pair[1])).count() < 20);
        }
        assert!(ports.windows(2).filter(|pair| pair[0].wrapping_add(1) == pair[1]).count() < 20 * ROUNDS);
        let other = automatic_ports(2, EPHEMERAL_PORTS);
        assert!(ports.iter().zip(&other).filter(|(one, other)| one == other).count() < 20);
    }

    /// However long their sockets were open, and in whatever order they close.
    #[test]
    fn a_closed_port_waits_until_half_of_the_others_were_used() {
        for secret in [Some([1; 32]), None] {
            let mut ephemeral = Ephemeral::new();
            ephemeral.start(secret).unwrap();
            // The model: when each port was last given out or closed.
            let mut used = vec![0usize; EPHEMERAL_PORTS];
            let mut open = Vec::new();
            let mut random = 1usize;
            for now in 1..60_000 {
                random = random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                let number = random >> 33;
                // Up to 1,000 sockets are open. Some stay so for a long time,
                // and some close just when their port would come next.
                if open.len() == 1000 || (!open.is_empty() && number % 2 == 0) {
                    let at = open.iter().position(|port| *port == ephemeral.port()).unwrap_or(number / 2 % open.len().min(50));
                    let port: u16 = open.remove(open.len() - 1 - at);
                    ephemeral.closed(port);
                    used[usize::from(port - FIRST_EPHEMERAL)] = now;
                }
                let port = ephemeral.port();
                ephemeral.advance();
                let last = std::mem::replace(&mut used[usize::from(port - FIRST_EPHEMERAL)], now);
                if open.contains(&port) {
                    continue;
                }
                if last != 0 && now % 16 == 0 {
                    let since = used.iter().filter(|other| **other > last).count();
                    assert!(since >= CANDIDATES, "port {port} came back after {since} others");
                }
                open.push(port);
            }
            let mut line = ephemeral.line.clone();
            line.sort_unstable();
            assert!(line.into_iter().eq(0..EPHEMERAL_PORTS as u16));
        }
    }

    #[test]
    fn the_port_of_a_socket_that_was_open_long_does_not_come_back_at_once() {
        let mut host = NoopHost;
        let mut process = crate::process::Process::new(9062);
        let fd = sys_socket(&mut process, &mut host, AF_INET, SOCK_DGRAM, 0).unwrap();
        sys_bind(&mut process, &mut host, fd, &sockaddr(LOCAL, 0)).unwrap();
        let mut name = [0; 16];
        sys_getsockname(&process, fd, &mut name).unwrap();
        let port = u16::from_be_bytes([name[2], name[3]]);
        // Until it would be the next to come, were it free.
        while peek_ephemeral() != port {
            take_ephemeral();
        }
        sys_close(&mut process, &mut host, fd).unwrap();
        assert!((0..CANDIDATES).all(|_| take_ephemeral() != port));
    }

    #[test]
    fn only_the_first_internet_socket_starts_the_line() {
        let mut host = NoopHost;
        let mut process = crate::process::Process::new(9061);
        let fd = sys_socket(&mut process, &mut host, AF_INET, SOCK_STREAM, 0).unwrap();
        let taken: Vec<u16> = (0..100).map(|_| take_ephemeral()).collect();
        assert!(!taken.is_sorted());
        let next = peek_ephemeral();
        let other = sys_socket(&mut process, &mut host, AF_INET6, SOCK_DGRAM, 0).unwrap();
        assert_eq!(peek_ephemeral(), next);
        assert_eq!(take_ephemeral(), next);
        sys_close(&mut process, &mut host, fd).unwrap();
        sys_close(&mut process, &mut host, other).unwrap();
    }

    #[test]
    fn the_last_free_automatic_port_is_found() {
        let mut host = NoopHost;
        start_ephemeral(&mut host).unwrap();
        for free in [FIRST_EPHEMERAL, 60_000, u16::MAX] {
            for _ in 0..20 {
                assert_eq!(find_ephemeral(|port| port == free), Some(free));
            }
        }
        assert_eq!(find_ephemeral(|_| false), None);
    }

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
            ids.push(listener(address, PORT, 1).unwrap().borrow().endpoint_id);
        }
        let chosen = |address| {
            listener_for_host(Endpoint { address, port: PORT }, 1).map(|socket| socket.borrow().endpoint_id)
        };
        assert_eq!(chosen(LOCAL), Some(ids[0]));
        assert_eq!(chosen([10, 88, 0, 2]), Some(ids[1]));
        // The computer's port has no address of the computer.
        assert_eq!(chosen([192, 168, 1, 5]), Some(ids[0]));
        table.remove_process(pid).unwrap();
        assert_eq!(chosen(LOCAL), None);
    }

    #[test]
    fn servers_that_share_a_port_divide_its_connections() {
        const PORT: u16 = 64_911;
        let mut host = NoopHost;
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        for (domain, any, own) in [
            (AF_INET, &sockaddr([0; 4], PORT)[..], &sockaddr(LOCAL, PORT)[..]),
            (AF_INET6, &sockaddr6([0; 16], PORT)[..], &sockaddr6(LOCAL6, PORT)[..]),
        ] {
            let mut open = |process: &mut _, option, address: &[u8]| {
                let fd = sys_socket(process, &mut host, domain, SOCK_STREAM, 0).unwrap();
                if option != 0 {
                    sys_setsockopt(process, fd, SOL_SOCKET, option, 1).unwrap();
                }
                sys_bind(process, &mut host, fd, address).map(|()| fd)
            };
            let servers = [0; 4].map(|_| open(process, SO_REUSEPORT, any).unwrap());
            // SO_REUSEADDR doesn't share a TCP port, and a bound socket that
            // doesn't listen gets no connections.
            for option in [0, SO_REUSEADDR] {
                assert_eq!(open(process, option, any), Err(Errno::EADDRINUSE));
            }
            open(process, SO_REUSEPORT, any).unwrap();
            for server in servers {
                sys_listen(process, &mut NoopHost, server, 64).unwrap();
            }
            let mut connect = |process: &mut _, count| for _ in 0..count {
                let client = sys_socket(process, &mut host, domain, SOCK_STREAM, 0).unwrap();
                sys_connect(process, &mut host, client, own).unwrap();
            };
            let accepted = |process: &mut _, server| {
                let mut count = 0;
                while sys_accept(process, &mut NoopHost, server).is_ok() {
                    count += 1;
                }
                count
            };
            connect(process, 200);
            let counts = servers.map(|server| accepted(process, server));
            assert_eq!(counts.iter().sum::<u32>(), 200);
            assert!(counts.iter().all(|&count| count > 10), "{counts:?}");

            // A server at the address itself gets all of its connections.
            let nearer = sys_socket(process, &mut NoopHost, domain, SOCK_STREAM, 0).unwrap();
            sys_setsockopt(process, nearer, SOL_SOCKET, SO_REUSEPORT, 1).unwrap();
            sys_bind(process, &mut NoopHost, nearer, own).unwrap();
            sys_listen(process, &mut NoopHost, nearer, 64).unwrap();
            connect(process, 20);
            assert_eq!(accepted(process, nearer), 20);
            for fd in 0..1024 {
                let _ = sys_close(process, &mut NoopHost, fd);
            }
        }
        // Linux gives a client an even port if one is free.
        let mut sockets = sockets_of(SocketDomain::Inet, SocketType::Stream, 2);
        for index in 0..2 {
            let endpoint = sockets.endpoint(index).unwrap();
            endpoint.borrow_mut().state = SocketState::Listening;
            hold(Transport::Tcp, endpoint, LOCAL, PORT, Sharing { address: false, port_of_user: Some(0) }).unwrap();
        }
        let first = sockets.endpoint(0).unwrap().borrow().endpoint_id;
        let to_first = (40_000..41_000).step_by(2)
            .filter(|&client| listener(LOCAL, PORT, client).unwrap().borrow().endpoint_id == first).count();
        assert!((200..300).contains(&to_first), "{to_first}");
        sockets.retire(0);
        sockets.retire(1);
        table.remove_process(pid).unwrap();
    }

    #[test]
    fn options_set_after_bind_count_for_the_next_socket() {
        const PORT: u16 = 64_912;
        let mut host = NoopHost;
        let mut table = ProcessTable::new();
        let pid = table.create_process().unwrap();
        let process = table.get_mut(pid).unwrap();
        for (kind, option) in [(SOCK_DGRAM, SO_REUSEADDR), (SOCK_DGRAM, SO_REUSEPORT), (SOCK_STREAM, SO_REUSEPORT)] {
            let [first, second] = [0; 2].map(|_| sys_socket(process, &mut host, AF_INET, kind, 0).unwrap());
            sys_bind(process, &mut host, first, &sockaddr(LOCAL, PORT)).unwrap();
            sys_setsockopt(process, second, SOL_SOCKET, option, 1).unwrap();
            for (value, result) in [(0, Err(Errno::EADDRINUSE)), (1, Ok(()))] {
                sys_setsockopt(process, first, SOL_SOCKET, option, value).unwrap();
                assert_eq!(sys_bind(process, &mut host, second, &sockaddr(LOCAL, PORT)), result);
            }
            sys_close(process, &mut host, first).unwrap();
            sys_close(process, &mut host, second).unwrap();
        }
        table.remove_process(pid).unwrap();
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
