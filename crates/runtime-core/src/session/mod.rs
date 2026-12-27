//! The network of a session: a few Kandelo machines on one link.
//!
//! The link is 10.89.0.0/24. One computer hosts the session as 10.89.0.1 and
//! gives every joiner an address. Joiners have a link to the host alone, which
//! passes on what they send each other. The host of each machine only carries
//! frames ([`Machine`]); who has which address, name and port, and where a
//! datagram or a connection goes, is decided here. The frames are in [`wire`],
//! connections in [`tcp`], and what the kernel does for it is in [`link`].

mod link;
mod tcp;
pub mod wire;

pub use link::{expire, hosts, next_deadline, settle, with, with_machine};

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use serde::Serialize;
use wasm_posix_shared::Errno;

use tcp::{Handle, Stream};
use wire::{Binding, Broken, Control, Datagram, Endpoint, HOST, MAX_BINDINGS, MAX_MEMBERS, Member, StreamId};

const EVERYONE: [u8; 4] = [255; 4];
const LINK_BROADCAST: [u8; 4] = wire::address(255);
pub const NETMASK: [u8; 4] = [255, 255, 255, 0];

/// The host copies a member's broadcast to every other member, so it meters
/// what each may originate: a burst, refilled per second. The rest is lost, as
/// on a congested link, and counted.
const BROADCASTS: i64 = 64;
const SECOND_NS: i64 = 1_000_000_000;

/// How long a joiner waits for its address.
const JOIN_TIME_NS: i64 = 30 * SECOND_NS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FrameKind {
    Control = 0,
    Udp = 1,
    Tcp = 2,
}

/// Which sockets of a machine a datagram is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cast {
    /// The first one that takes it.
    One,
    /// All that are bound to every address.
    Broadcast,
    /// All that joined the group on the interface with this address.
    Multicast([u8; 4]),
}

/// What a session needs of its machine.
pub trait Machine {
    /// Hand a frame to a link. `false` if the link is full; the host then
    /// reports when it has room.
    fn send(&mut self, link: u32, kind: FrameKind, frame: &[u8]) -> bool;
    fn close_link(&mut self, link: u32, reason: &str);
    /// Queue a connection at the server on `to`'s port. Returns the pipe that
    /// carries what the client sends; the next one carries the answers.
    fn accept(&mut self, to: Endpoint, from: Endpoint) -> Result<usize, Errno>;
    /// Give a datagram to this machine's sockets. Returns whether one is there.
    fn deliver(&mut self, datagram: &Datagram, cast: Cast) -> bool;
    /// Where this machine's programs receive datagrams.
    fn udp_bound(&mut self) -> Vec<Endpoint>;
    fn now_ns(&mut self) -> i64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    #[default]
    Offline,
    Hosting,
    /// Has no address yet.
    Joining,
    Joined,
}

/// The way to one member. A joiner has one, to the host.
#[derive(Debug)]
struct Link {
    /// The number the machine's host knows it by.
    number: u32,
    max_payload: u32,
    max_tcp_data: u32,
    /// It has yet to get the current directory.
    directory_due: bool,
}

#[derive(Debug)]
struct Budget {
    /// In billionths of a broadcast.
    left: i64,
    at: i64,
}

#[derive(Debug, Default)]
pub struct Session {
    role: Role,
    me: Option<u8>,
    members: BTreeMap<u8, Member>,
    links: BTreeMap<u8, Link>,
    next_member: u8,
    join_deadline: Option<i64>,
    /// Why the last session ended by itself.
    ended: Option<String>,

    /// The other members' ports, and what this machine has told of its own.
    remote_udp: Vec<Binding>,
    remote_tcp: Vec<Binding>,
    announced_udp: Vec<Binding>,
    announced_tcp: Vec<Binding>,

    streams: BTreeMap<StreamId, Stream>,
    handles: BTreeMap<i32, Handle>,
    serial: u32,
    next_port: u16,
    /// The last connection number of each member.
    last_serials: BTreeMap<u8, u32>,

    budgets: BTreeMap<u8, Budget>,
    dropped_broadcasts: u32,
}

/// What a person may see of the session, as JSON for the host.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    state: &'static str,
    last_disconnect: Option<String>,
    address: Option<String>,
    members: Vec<SeenMember>,
    bindings: Vec<SeenPort>,
    tcp_listeners: Vec<SeenPort>,
    /// Broadcasts that this host dropped for exceeding a member's budget.
    dropped_broadcasts: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SeenMember {
    address: String,
    hostname: String,
    max_payload: u32,
}

#[derive(Serialize)]
struct SeenPort {
    address: String,
    port: u16,
    endpoint: String,
}

fn dotted([a, b, c, d]: [u8; 4]) -> String {
    format!("{a}.{b}.{c}.{d}")
}

fn name(member: u8) -> String {
    if member == HOST { "host".to_string() } else { format!("peer-{member}") }
}

pub fn is_broadcast(address: [u8; 4]) -> bool {
    address == EVERYONE || address == LINK_BROADCAST
}

fn is_multicast(address: [u8; 4]) -> bool {
    (224..=239).contains(&address[0])
}

impl Session {
    pub const fn new() -> Self {
        Self {
            role: Role::Offline,
            me: None,
            members: BTreeMap::new(),
            links: BTreeMap::new(),
            next_member: HOST + 1,
            join_deadline: None,
            ended: None,
            remote_udp: Vec::new(),
            remote_tcp: Vec::new(),
            announced_udp: Vec::new(),
            announced_tcp: Vec::new(),
            streams: BTreeMap::new(),
            handles: BTreeMap::new(),
            serial: 0,
            next_port: 49152,
            last_serials: BTreeMap::new(),
            budgets: BTreeMap::new(),
            dropped_broadcasts: 0,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    /// This machine's address, while it is in a session.
    pub fn address(&self) -> Option<[u8; 4]> {
        self.me.map(wire::address)
    }

    /// Whether the session, and not the machine's way to the internet, carries
    /// what goes to `address`.
    pub fn routes(&self, address: [u8; 4]) -> bool {
        wire::member(address).is_some()
            || self.me.is_some() && (address == EVERYONE || is_multicast(address))
    }

    pub fn names(&self) -> impl Iterator<Item = (String, [u8; 4])> + '_ {
        let members = self.me.map(|_| self.members.keys()).into_iter().flatten();
        members.map(|&member| (name(member), wire::address(member)))
    }

    pub fn resolve(&self, asked: &[u8]) -> Option<[u8; 4]> {
        self.names().find(|(name, _)| name.as_bytes() == asked).map(|(_, address)| address)
    }

    pub fn snapshot(&self) -> Vec<u8> {
        let seen = |own: &[Binding], others: &[Binding]| {
            let all = own.iter().chain(others);
            all.map(|binding| SeenPort {
                address: dotted(wire::address(binding.owner)),
                port: binding.port,
                endpoint: binding.id.clone(),
            })
            .collect()
        };
        let members = self.me.map(|_| self.members.values()).into_iter().flatten();
        let snapshot = Snapshot {
            state: match self.role {
                Role::Offline => "offline",
                Role::Hosting => "hosting",
                Role::Joining => "joining",
                Role::Joined => "joined",
            },
            last_disconnect: self.ended.clone(),
            address: self.address().map(dotted),
            members: members
                .map(|member| SeenMember {
                    address: dotted(wire::address(member.id)),
                    hostname: name(member.id),
                    max_payload: member.max_payload,
                })
                .collect(),
            bindings: seen(&self.announced_udp, &self.remote_udp),
            tcp_listeners: seen(&self.announced_tcp, &self.remote_tcp),
            dropped_broadcasts: self.dropped_broadcasts,
        };
        serde_json::to_vec(&snapshot).expect("plain data")
    }

    /// Start a session with this machine as its host.
    pub fn host(&mut self) -> Result<(), Errno> {
        if self.role != Role::Offline {
            return Err(Errno::EISCONN);
        }
        self.begin(Role::Hosting);
        self.me = Some(HOST);
        let max_payload = wire::MAX_UDP_PAYLOAD as u32;
        let max_tcp_data = wire::MAX_TCP_DATA as u32;
        self.members.insert(HOST, Member { id: HOST, max_payload, max_tcp_data });
        Ok(())
    }

    /// Join the session at the other end of a link. The host's directory
    /// brings the address.
    pub fn join(
        &mut self,
        link: u32,
        (max_payload, max_tcp_data): (u32, u32),
        machine: &mut dyn Machine,
    ) -> Result<(), Errno> {
        if self.role != Role::Offline {
            return Err(Errno::EISCONN);
        }
        self.begin(Role::Joining);
        self.join_deadline = Some(machine.now_ns().saturating_add(JOIN_TIME_NS));
        self.links.insert(HOST, Link { number: link, max_payload, max_tcp_data, directory_due: false });
        if !self.control(HOST, &Control::Hello, machine) {
            self.drop_link(HOST, "the link takes no control message", false, machine);
            return Err(Errno::ENETUNREACH);
        }
        Ok(())
    }

    fn begin(&mut self, role: Role) {
        let handles = core::mem::take(&mut self.handles);
        // A number is never used again, so that a late frame of an earlier
        // session cannot meet a connection of this one.
        *self = Self { role, handles, serial: self.serial, next_port: self.next_port, ..Self::new() };
        crate::outside_pipes::begin_session();
    }

    /// Give a new joiner an address. Returns its member number.
    pub fn attach(
        &mut self,
        link: u32,
        (max_payload, max_tcp_data): (u32, u32),
    ) -> Result<u8, Errno> {
        if self.role != Role::Hosting {
            return Err(Errno::EOPNOTSUPP);
        }
        // Addresses are not used twice in a session.
        if self.members.len() >= MAX_MEMBERS || self.next_member > 254 {
            return Err(Errno::ENOBUFS);
        }
        let id = self.next_member;
        self.next_member += 1;
        self.members.insert(id, Member { id, max_payload, max_tcp_data });
        self.links.insert(id, Link { number: link, max_payload, max_tcp_data, directory_due: true });
        self.directory_changed();
        Ok(id)
    }

    /// Leave the session. A host that leaves ends it for everyone.
    pub fn leave(&mut self, machine: &mut dyn Machine) {
        for member in self.links.keys().copied().collect::<Vec<_>>() {
            if let Some(link) = self.links.remove(&member) {
                machine.close_link(link.number, "the local segment closed");
            }
        }
        self.end(None);
    }

    fn end(&mut self, reason: Option<&str>) {
        self.cut_streams(None, false);
        self.cut_own();
        self.begin(Role::Offline);
        self.ended = reason.map(String::from);
    }

    fn drop_link(&mut self, member: u8, reason: &str, force: bool, machine: &mut dyn Machine) {
        let Some(link) = self.links.remove(&member) else { return };
        machine.close_link(link.number, reason);
        if self.role == Role::Hosting {
            self.cut_streams(Some(member), force);
            self.members.remove(&member);
            self.budgets.remove(&member);
            self.remote_udp.retain(|binding| binding.owner != member);
            self.remote_tcp.retain(|binding| binding.owner != member);
            self.directory_changed();
        } else {
            self.cut_streams(None, force);
            self.end(Some(reason));
        }
    }

    fn link_member(&self, number: u32) -> Option<u8> {
        self.links.iter().find(|(_, link)| link.number == number).map(|(&member, _)| member)
    }

    /// The host lost a link.
    pub fn link_closed(&mut self, number: u32, reason: &str, machine: &mut dyn Machine) {
        if let Some(member) = self.link_member(number) {
            self.drop_link(member, reason, false, machine);
        }
    }

    /// Take a frame from a link. A link that breaks the protocol is closed.
    pub fn take_frame(
        &mut self,
        number: u32,
        kind: FrameKind,
        frame: &[u8],
        machine: &mut dyn Machine,
    ) {
        let Some(from) = self.link_member(number) else { return };
        let taken = match kind {
            FrameKind::Control => Control::decode(frame).and_then(|control| {
                if self.role == Role::Hosting {
                    self.control_from_joiner(from, control)
                } else {
                    self.control_from_host(control)
                }
            }),
            FrameKind::Udp => self.udp_from(from, frame, machine),
            FrameKind::Tcp => self.tcp_from(from, frame, machine),
        };
        if let Err(Broken(reason)) = taken {
            self.drop_link(from, reason, true, machine);
        }
    }

    fn control_from_joiner(&mut self, from: u8, control: Control) -> Result<(), Broken> {
        let (ports, id, bound) = match control {
            Control::Hello => {
                if let Some(link) = self.links.get_mut(&from) {
                    link.directory_due = true;
                }
                crate::outside_pipes::mark_session();
                return Ok(());
            }
            Control::Directory { .. } => return Err(Broken("a joiner cannot assign addresses")),
            Control::Bind { id, addr, port } => (&mut self.remote_udp, id, Some((addr, port))),
            Control::Unbind { id } => (&mut self.remote_udp, id, None),
            Control::Listen { id, addr, port } => (&mut self.remote_tcp, id, Some((addr, port))),
            Control::Unlisten { id } => (&mut self.remote_tcp, id, None),
        };
        ports.retain(|binding| binding.owner != from || binding.id != id);
        if let Some((addr, port)) = bound {
            if !wire::owns(from, addr) {
                return Err(Broken("a joiner cannot bind another member's address"));
            }
            ports.push(Binding { owner: from, id, addr, port });
            let of_member = |ports: &[Binding]| ports.iter().filter(|port| port.owner == from).count();
            if of_member(&self.remote_udp) + of_member(&self.remote_tcp) > MAX_BINDINGS {
                return Err(Broken("too many ports of one member"));
            }
        }
        self.directory_changed();
        Ok(())
    }

    fn control_from_host(&mut self, control: Control) -> Result<(), Broken> {
        let Control::Directory { receiver, members, bindings, tcp_bindings } = control else {
            return Err(Broken("the host must send a directory"));
        };
        if self.me.is_some_and(|me| me != receiver) {
            return Err(Broken("the host changed this machine's address"));
        }
        let link = self.links.get(&HOST).ok_or(Broken("no link"))?;
        let this = members.iter().find(|member| member.id == receiver).expect("checked");
        if (this.max_payload, this.max_tcp_data) != (link.max_payload, link.max_tcp_data) {
            return Err(Broken("the host has other limits for this link"));
        }
        let gone: Vec<u8> = self
            .members
            .keys()
            .copied()
            .filter(|id| !members.iter().any(|member| member.id == *id))
            .collect();
        for member in gone {
            self.cut_streams(Some(member), false);
        }
        self.members = members.into_iter().map(|member| (member.id, member)).collect();
        let others = |mut ports: Vec<Binding>| {
            ports.retain(|binding| binding.owner != receiver);
            ports
        };
        self.remote_udp = others(bindings);
        self.remote_tcp = others(tcp_bindings);
        self.me = Some(receiver);
        self.role = Role::Joined;
        self.join_deadline = None;
        crate::outside_pipes::mark_session();
        Ok(())
    }

    fn directory_changed(&mut self) {
        for link in self.links.values_mut() {
            link.directory_due = true;
        }
        crate::outside_pipes::mark_session();
    }

    fn control(&self, member: u8, control: &Control, machine: &mut dyn Machine) -> bool {
        self.links
            .get(&member)
            .is_some_and(|link| machine.send(link.number, FrameKind::Control, &control.encode()))
    }

    /// The link that leads to a member.
    fn link_to(&self, member: u8) -> Option<&Link> {
        self.links.get(if self.role == Role::Hosting { &member } else { &HOST })
    }

    fn transmit(
        &self,
        to: Endpoint,
        kind: FrameKind,
        frame: &[u8],
        machine: &mut dyn Machine,
    ) -> bool {
        wire::member(to.address)
            .and_then(|member| self.link_to(member))
            .is_some_and(|link| machine.send(link.number, kind, frame))
    }

    /// The most data that a TCP frame to a member may have.
    fn max_tcp_data(&self, member: u8) -> usize {
        let limit = self.members.get(&member).map_or(0, |member| member.max_tcp_data);
        self.link_to(member).map_or(0, |link| link.max_tcp_data).min(limit) as usize
    }

    fn max_payload(&self, member: u8) -> usize {
        let limit = self.members.get(&member).map_or(0, |member| member.max_payload);
        self.link_to(member).map_or(0, |link| link.max_payload).min(limit) as usize
    }

    fn tcp_from(&mut self, from: u8, frame: &[u8], machine: &mut dyn Machine) -> Result<(), Broken> {
        let decoded = wire::TcpFrame::decode(frame)?;
        let known = |address| wire::member(address).filter(|id| self.members.contains_key(id));
        let (Some(me), Some(source), Some(target)) =
            (self.me, known(decoded.from.address), wire::member(decoded.to.address))
        else {
            return Err(Broken("a TCP frame between strangers"));
        };
        if !self.members.contains_key(&decoded.id.origin)
            || (self.role == Role::Hosting && source != from)
            || (self.role == Role::Joined && target != me)
        {
            return Err(Broken("a TCP frame from another member's address"));
        }
        if target == me {
            return self.receive_tcp(&decoded, machine);
        }
        // The host keeps nothing for the members, so what it cannot pass on
        // would be lost inside a connection.
        if self.transmit(decoded.to, FrameKind::Tcp, frame, machine) {
            Ok(())
        } else {
            Err(Broken("a TCP frame that could not be passed on"))
        }
    }

    fn udp_from(&mut self, from: u8, frame: &[u8], machine: &mut dyn Machine) -> Result<(), Broken> {
        let limit = self.links.get(&from).map_or(0, |link| link.max_payload) as usize;
        let datagram = Datagram::decode(frame, limit)?;
        let (Some(me), Some(source)) = (
            self.me,
            wire::member(datagram.from.address).filter(|id| self.members.contains_key(id)),
        ) else {
            return Err(Broken("a datagram from a stranger"));
        };
        let to = datagram.to.address;
        let to_all = is_broadcast(to) || is_multicast(to);
        if (self.role == Role::Hosting && source != from)
            || (self.role == Role::Joined && !to_all && to != wire::address(me))
        {
            return Err(Broken("a datagram from another member's address"));
        }
        if !to_all {
            let _ = self.send_to_one(&datagram, machine);
        } else if self.role == Role::Joined || self.admit_broadcast(source, machine) {
            self.send_to_all(&datagram, Some(source), machine);
        }
        Ok(())
    }

    /// Send a datagram of one of this machine's programs.
    pub fn send_datagram(
        &mut self,
        datagram: &Datagram,
        machine: &mut dyn Machine,
    ) -> Result<(), Errno> {
        let me = self.me.ok_or(Errno::ENETUNREACH)?;
        if !wire::owns(me, datagram.from.address) {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if !self.announced_udp.iter().any(|binding| binding.port == datagram.from.port) {
            // An answer may come before the kernel next settles.
            self.announce_udp(machine);
            self.publish_directory(machine);
        }
        let from = Endpoint { address: wire::address(me), ..datagram.from };
        let datagram = Datagram { from, ..*datagram };
        let to = datagram.to.address;
        if !is_broadcast(to) && !is_multicast(to) {
            return self.send_to_one(&datagram, machine);
        }
        if self.role == Role::Hosting {
            if self.admit_broadcast(me, machine) {
                // The sender's own copy of a multicast is the kernel's to make
                // (`IP_MULTICAST_LOOP`).
                self.send_to_all(&datagram, is_multicast(to).then_some(me), machine);
            }
            return Ok(());
        }
        // A joiner has its own copy of a broadcast, and one goes to the host.
        if datagram.data.len() > self.max_payload(me) {
            return Err(Errno::EMSGSIZE);
        }
        if is_broadcast(to) {
            machine.deliver(&datagram, Cast::Broadcast);
        }
        self.forward(HOST, &datagram, machine)
    }

    fn send_to_one(&self, datagram: &Datagram, machine: &mut dyn Machine) -> Result<(), Errno> {
        let member = wire::member(datagram.to.address)
            .filter(|id| self.members.contains_key(id))
            .ok_or(Errno::EHOSTUNREACH)?;
        if Some(member) == self.me {
            let taken = machine.deliver(datagram, Cast::One);
            return if taken { Ok(()) } else { Err(Errno::ECONNREFUSED) };
        }
        if !self.remote_udp.iter().any(|port| port.owner == member && port.port == datagram.to.port) {
            return Err(Errno::ECONNREFUSED);
        }
        self.forward(member, datagram, machine)
    }

    fn forward(
        &self,
        member: u8,
        datagram: &Datagram,
        machine: &mut dyn Machine,
    ) -> Result<(), Errno> {
        if datagram.data.len() > self.max_payload(member) {
            return Err(Errno::EMSGSIZE);
        }
        let link = self.link_to(member).ok_or(Errno::ENETUNREACH)?;
        let taken = machine.send(link.number, FrameKind::Udp, &datagram.encode());
        if taken { Ok(()) } else { Err(Errno::EAGAIN) }
    }

    /// Deliver a broadcast or a multicast here and, on the host, to every
    /// member that listens on its port, except to `without`.
    fn send_to_all(&self, datagram: &Datagram, without: Option<u8>, machine: &mut dyn Machine) {
        let to = datagram.to.address;
        let multicast = is_multicast(to);
        let me = self.me.expect("in a session");
        if without != Some(me) {
            let here = Cast::Multicast(wire::address(me));
            machine.deliver(datagram, if multicast { here } else { Cast::Broadcast });
        }
        if self.role != Role::Hosting {
            return;
        }
        for &member in self.links.keys().filter(|&&member| without != Some(member)) {
            let listens = self.remote_udp.iter().any(|port| {
                port.owner == member && port.port == datagram.to.port && port.addr == [0; 4]
            });
            if listens {
                let _ = self.forward(member, datagram, machine);
            }
        }
    }

    fn admit_broadcast(&mut self, member: u8, machine: &mut dyn Machine) -> bool {
        let now = machine.now_ns();
        let full = BROADCASTS * SECOND_NS;
        let budget = self.budgets.entry(member).or_insert(Budget { left: full, at: now });
        let since = now.saturating_sub(budget.at).clamp(0, SECOND_NS);
        budget.left = (budget.left + since * BROADCASTS).min(full);
        budget.at = now;
        if budget.left < SECOND_NS {
            self.dropped_broadcasts = self.dropped_broadcasts.saturating_add(1);
            return false;
        }
        budget.left -= SECOND_NS;
        true
    }

    fn announces_tcp(&self, port: u16) -> bool {
        self.announced_tcp.iter().any(|binding| binding.port == port)
    }

    /// Whether one more port of this machine fits in the directory.
    pub fn has_room_for(&self, tcp: bool, port: u16) -> bool {
        let known = if tcp { &self.announced_tcp } else { &self.announced_udp };
        known.iter().any(|binding| binding.port == port)
            || self.announced_udp.len() + self.announced_tcp.len() < MAX_BINDINGS
    }

    fn announce_udp(&mut self, machine: &mut dyn Machine) {
        let bound = machine.udp_bound();
        self.announce(false, &bound, machine);
    }

    /// Tell the members which ports this machine's programs have now.
    fn announce(&mut self, tcp: bool, bound: &[Endpoint], machine: &mut dyn Machine) {
        let me = self.me.expect("in a session");
        let mut wanted: Vec<Binding> = Vec::new();
        for endpoint in bound.iter().filter(|endpoint| wire::owns(me, endpoint.address)) {
            // One message per port. Every address includes the session's.
            match wanted.iter_mut().find(|binding| binding.port == endpoint.port) {
                Some(binding) if endpoint.address == [0; 4] => binding.addr = endpoint.address,
                Some(_) => {}
                None => wanted.push(Binding {
                    owner: me,
                    id: endpoint.port.to_string(),
                    addr: endpoint.address,
                    port: endpoint.port,
                }),
            }
        }
        let known = core::mem::take(if tcp { &mut self.announced_tcp } else { &mut self.announced_udp });
        let mut told = Vec::new();
        let mut changed = false;
        for binding in known {
            let kept = wanted.iter().any(|wanted| *wanted == binding);
            let moved = wanted.iter().any(|wanted| wanted.id == binding.id);
            let id = binding.id.clone();
            // A binding that only moved is replaced below.
            let gone = !kept && !moved && self.tell_host(
                if tcp { Control::Unlisten { id } } else { Control::Unbind { id } },
                machine,
            );
            changed |= gone;
            if !gone {
                told.push(binding);
            }
        }
        let others = if tcp { &self.announced_udp } else { &self.announced_tcp }.len();
        for binding in wanted {
            let at = told.iter().position(|told| told.id == binding.id);
            if at.is_some_and(|at| told[at] == binding) || (at.is_none() && told.len() + others >= MAX_BINDINGS) {
                continue;
            }
            let (id, addr, port) = (binding.id.clone(), binding.addr, binding.port);
            if self.tell_host(
                if tcp { Control::Listen { id, addr, port } } else { Control::Bind { id, addr, port } },
                machine,
            ) {
                changed = true;
                match at {
                    Some(at) => told[at] = binding,
                    None => told.push(binding),
                }
            }
        }
        *(if tcp { &mut self.announced_tcp } else { &mut self.announced_udp }) = told;
        if changed && self.role == Role::Hosting {
            self.directory_changed();
        }
    }

    /// The host of a session has nobody to tell.
    fn tell_host(&self, control: Control, machine: &mut dyn Machine) -> bool {
        self.role == Role::Hosting || self.control(HOST, &control, machine)
    }

    /// Do what is due: announce ports, answer the links and move the data of
    /// connections. `tcp` is where this machine's programs listen.
    pub fn settle(&mut self, tcp: &[Endpoint], machine: &mut dyn Machine) {
        if self.me.is_none() {
            return;
        }
        self.announce_udp(machine);
        self.announce(true, tcp, machine);
        self.connect_own(machine);
        self.publish_directory(machine);
        self.pump_streams(machine);
    }

    fn publish_directory(&mut self, machine: &mut dyn Machine) {
        let all = |own: &[Binding], others: &[Binding]| own.iter().chain(others).cloned().collect();
        for (&receiver, link) in self.links.iter_mut().filter(|(_, link)| link.directory_due) {
            let directory = Control::Directory {
                receiver,
                members: self.members.values().cloned().collect(),
                bindings: all(&self.announced_udp, &self.remote_udp),
                tcp_bindings: all(&self.announced_tcp, &self.remote_tcp),
            };
            // A full link gets the then current one when it has room.
            link.directory_due = !machine.send(link.number, FrameKind::Control, &directory.encode());
        }
    }

    /// When something is due only because time passes.
    pub fn next_deadline(&self) -> Option<i64> {
        [self.join_deadline, self.next_connect_deadline()].into_iter().flatten().min()
    }

    pub fn expire(&mut self, now: i64, machine: &mut dyn Machine) {
        if self.join_deadline.is_some_and(|deadline| deadline <= now) {
            let reason = "the hosting computer did not assign an address within 30 seconds";
            self.drop_link(HOST, reason, false, machine);
        }
        self.expire_connects(now);
    }
}

#[cfg(test)]
mod tests;
