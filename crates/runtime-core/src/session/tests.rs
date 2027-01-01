use super::*;
use crate::pipe::DEFAULT_PIPE_CAPACITY;
use std::collections::{BTreeMap as Map, VecDeque};
use std::{vec, vec::Vec};
use crate::net_stream::{self, Outcome, Pipes};

/// The pipes and what waits for them are the kernel's, for all tests at once.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

const LIMITS: (u32, u32) = (1200, 16384);
const SERVER: Endpoint = Endpoint { address: [0; 4], port: 80 };

fn at(member: u8, port: u16) -> Endpoint {
    Endpoint { address: wire::address(member), port }
}

fn pipes() -> &'static mut crate::pipe::PipeTable {
    unsafe { crate::pipe::global_pipe_table() }
}

/// A server's end of a connection.
#[derive(Clone, Copy, Debug)]
struct Accepted {
    incoming: usize,
    from: Endpoint,
}

impl Accepted {
    fn read(self) -> Vec<u8> {
        let mut out = vec![0; DEFAULT_PIPE_CAPACITY];
        let count = pipes().get_mut(self.incoming).unwrap().recv_plain(&mut out, false).bytes_read;
        out.truncate(count);
        out
    }
    fn write(self, data: &[u8]) -> usize {
        pipes().get_mut(self.incoming + 1).unwrap().try_write(data).unwrap()
    }
    fn at_end(self) -> bool {
        let pipe = pipes().get(self.incoming).unwrap();
        pipe.available() == 0 && pipe.read_end_has_eof()
    }
    fn close(self) {
        pipes().get_mut(self.incoming + 1).unwrap().close_write_end();
        pipes().free_if_closed(self.incoming + 1);
        pipes().get_mut(self.incoming).unwrap().close_read_end();
        pipes().free_if_closed(self.incoming);
    }
}

/// A program's end of a connection that it made.
#[derive(Clone, Copy, Debug)]
struct Client(Pipes);

impl Client {
    fn status(self) -> Result<(), Errno> {
        match net_stream::outcome(self.0.token) {
            Outcome::Connecting => Err(Errno::EAGAIN),
            Outcome::Open(_) => Ok(()),
            Outcome::Failed(error) => Err(error),
        }
    }
    fn send(self, data: &[u8]) -> usize {
        self.0.outgoing().try_write(data).unwrap()
    }
    fn read(self) -> Result<Vec<u8>, Errno> {
        let mut out = vec![0; DEFAULT_PIPE_CAPACITY];
        let incoming = self.0.incoming();
        let count = incoming.recv_plain(&mut out, false).bytes_read;
        if count == 0 {
            if let Some(error) = incoming.take_stream_error() {
                return Err(error);
            }
            if !incoming.read_end_has_eof() {
                return Err(Errno::EAGAIN);
            }
        }
        out.truncate(count);
        Ok(out)
    }
    fn close(self, reset: bool) {
        net_stream::forget(self.0.token);
        if reset {
            pipes().reset_host_tcp(self.0.outgoing, self.0.incoming);
        }
        self.0.hang_up();
    }
}

#[derive(Default)]
struct Outside {
    sent: VecDeque<(u32, FrameKind, Vec<u8>)>,
    /// Links that take nothing more.
    full: Vec<u32>,
    closed: Vec<(u32, String)>,
    accepted: Vec<Accepted>,
    delivered: Vec<(Endpoint, Endpoint, Vec<u8>, Cast)>,
    /// Ports with a socket for datagrams.
    udp: Vec<u16>,
    now: i64,
}

impl SessionComputer for Outside {
    fn send(&mut self, link: u32, kind: FrameKind, frame: &[u8]) -> bool {
        if self.full.contains(&link) {
            return false;
        }
        self.sent.push_back((link, kind, frame.to_vec()));
        true
    }
    fn close_link(&mut self, link: u32, reason: &str) {
        self.closed.push((link, reason.into()));
    }
    fn accept(&mut self, _to: Endpoint, from: Endpoint) -> Result<usize, Errno> {
        let (incoming, _) = pipes().alloc_tcp_pair(DEFAULT_PIPE_CAPACITY)?;
        self.accepted.push(Accepted { incoming, from });
        Ok(incoming)
    }
    fn deliver(&mut self, datagram: &Datagram, cast: Cast) -> bool {
        self.delivered.push((datagram.from, datagram.to, datagram.data.to_vec(), cast));
        self.udp.contains(&datagram.to.port)
    }
    fn udp_bound(&mut self) -> Vec<Endpoint> {
        self.udp.iter().map(|&port| Endpoint { address: [0; 4], port }).collect()
    }
    fn now_ns(&mut self) -> i64 {
        self.now
    }
}

#[derive(Default)]
struct Computer {
    session: Session,
    outside: Outside,
    tcp: Vec<Endpoint>,
}

/// Computer 0 hosts. Link `n` joins it with computer `n`, on both sides.
struct Room {
    computers: Vec<Computer>,
    _alone: std::sync::MutexGuard<'static, ()>,
}

impl Room {
    fn new(joiners: u32) -> Self {
        let alone = ALONE.lock().unwrap_or_else(|error| error.into_inner());
        let mut room = Self { computers: vec![Computer::default()], _alone: alone };
        room.computers[0].session = Session::new();
        room.computers[0].session.host().unwrap();
        for link in 1..=joiners {
            let mut joiner = Computer { session: Session::new(), ..Default::default() };
            joiner.session.join(link, LIMITS, &mut joiner.outside).unwrap();
            room.computers.push(joiner);
            assert_eq!(room.computers[0].session.attach(link, LIMITS), Ok(link as u8 + 1));
        }
        room.run();
        for (number, joiner) in room.computers.iter().enumerate().skip(1) {
            assert_eq!(joiner.session.address(), Some(wire::address(number as u8 + 1)));
        }
        room
    }

    /// Settle and carry frames until nothing moves.
    fn run(&mut self) {
        loop {
            let mut moved = false;
            for number in 0..self.computers.len() {
                let Computer { session, outside, tcp } = &mut self.computers[number];
                session.settle(tcp, outside);
                while let Some((link, kind, frame)) = self.computers[number].outside.sent.pop_front() {
                    moved = true;
                    let other = if number == 0 { link as usize } else { 0 };
                    let Computer { session, outside, .. } = &mut self.computers[other];
                    session.take_frame(link, kind, &frame, outside);
                }
            }
            if !moved {
                return;
            }
        }
    }

    fn connect(&mut self, from: usize, to: Endpoint) -> Result<Client, Errno> {
        let Computer { session, outside, .. } = &mut self.computers[from];
        let made = net_stream::begin().unwrap();
        if let Err(error) = session.connect(made, to, None, outside) {
            made.hang_up();
            return Err(error);
        }
        self.run();
        Ok(Client(made))
    }

    /// A connection between two computers.
    fn connected(&mut self, from: usize, to: usize) -> (Client, Accepted) {
        self.computers[to].tcp = vec![SERVER];
        self.run();
        let client = self.connect(from, at(to as u8 + 1, 80)).unwrap();
        assert_eq!(client.status(), Ok(()));
        (client, self.computers[to].outside.accepted.pop().unwrap())
    }

    fn session(&mut self, number: usize) -> &mut Session {
        &mut self.computers[number].session
    }

    fn datagram(&mut self, from: usize, to: Endpoint, data: &[u8]) -> Result<(), Errno> {
        let Computer { session, outside, .. } = &mut self.computers[from];
        let source = Endpoint { address: [0; 4], port: 5000 };
        let sent = session.send_datagram(&Datagram { from: source, to, data }, outside);
        self.run();
        sent
    }

    fn delivered(&mut self, number: usize) -> Vec<(Endpoint, Endpoint, Vec<u8>, Cast)> {
        core::mem::take(&mut self.computers[number].outside.delivered)
    }
}

#[test]
fn everyone_learns_addresses_names_and_ports() {
    let mut room = Room::new(2);
    room.computers[1].outside.udp = vec![53];
    room.computers[2].tcp =
        vec![Endpoint { address: [127, 0, 0, 1], port: 22 }, at(3, 80), SERVER];
    room.run();
    for number in 0..3 {
        let session = room.session(number);
        let names: Vec<_> = session.names().collect();
        let known = ["host", "peer-2", "peer-3"];
        let expected = known.iter().enumerate();
        let expected = expected.map(|(at, name)| (name.to_string(), wire::address(at as u8 + 1)));
        assert_eq!(names, expected.collect::<Vec<_>>());
        assert_eq!(session.resolve(b"peer-3"), Some([10, 89, 0, 3]));
        let seen = String::from_utf8(session.snapshot()).unwrap();
        assert!(seen.contains(r#""bindings":[{"address":"10.89.0.2","port":53,"endpoint":"53"}]"#), "{seen}");
        // A port at one address and at all of them is one port.
        assert!(seen.contains(r#""tcpListeners":[{"address":"10.89.0.3","port":80,"endpoint":"80"}]"#), "{seen}");
    }
    room.computers[2].tcp.clear();
    room.run();
    assert!(!String::from_utf8(room.session(1).snapshot()).unwrap().contains(r#""port":80"#));

    // One joiner leaves; its address is not used again.
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.leave(outside);
    assert_eq!((session.role(), session.address()), (Role::Offline, None));
    assert!(!session.routes([255; 4]) && session.names().next().is_none());
    let Computer { session, outside, .. } = &mut room.computers[0];
    session.link_closed(1, "gone", outside);
    room.run();
    assert_eq!(room.session(2).resolve(b"peer-2"), None);
    assert_eq!(room.session(0).attach(9, LIMITS), Ok(4));
}

#[test]
fn a_joiner_hears_why_its_session_ended() {
    let mut room = Room::new(1);
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.link_closed(1, "the host left", outside);
    let seen = String::from_utf8(session.snapshot()).unwrap();
    assert!(seen.starts_with(r#"{"state":"offline","lastDisconnect":"the host left","address":null"#), "{seen}");

    let mut outside = Outside::default();
    session.join(5, LIMITS, &mut outside).unwrap();
    assert_eq!(session.join(6, LIMITS, &mut outside), Err(Errno::EISCONN));
    let deadline = session.next_deadline().unwrap();
    session.expire(deadline - 1, &mut outside);
    assert_eq!(session.role(), Role::Joining);
    session.expire(deadline, &mut outside);
    assert_eq!((session.role(), outside.closed[0].0), (Role::Offline, 5));
}

#[test]
fn datagrams_reach_the_computer_they_are_for() {
    let mut room = Room::new(2);
    room.computers[2].outside.udp = vec![53];
    room.run();
    for from in [0, 1, 2] {
        assert_eq!(room.datagram(from, at(3, 53), b"hi"), Ok(()));
        let from = at(from as u8 + 1, 5000);
        assert_eq!(room.delivered(2), [(from, at(3, 53), b"hi".to_vec(), Cast::One)]);
    }
    for (to, data, error) in [
        (at(3, 54), 1, Errno::ECONNREFUSED),
        (at(9, 53), 1, Errno::EHOSTUNREACH),
        (at(3, 53), 1201, Errno::EMSGSIZE),
    ] {
        assert_eq!(room.datagram(1, to, &vec![0; data]), Err(error));
    }
    assert_eq!(room.datagram(1, at(2, 53), b""), Err(Errno::ECONNREFUSED));
    room.computers[1].outside.full = vec![1];
    assert_eq!(room.datagram(1, at(3, 53), b"hi"), Err(Errno::EAGAIN));
}

#[test]
fn a_datagram_can_be_answered_at_once() {
    for sender in [0, 1] {
        let mut room = Room::new(1);
        room.computers[1 - sender].outside.udp = vec![53];
        room.run();
        // Its port is new, as when the first datagram of a socket binds it.
        let Computer { session, outside, .. } = &mut room.computers[sender];
        outside.udp = vec![5000];
        let from = Endpoint { address: [0; 4], port: 5000 };
        session.send_datagram(&Datagram { from, to: at(2 - sender as u8, 53), data: b"ask" }, outside).unwrap();
        let kinds: Vec<_> = outside.sent.iter().map(|(_, kind, _)| *kind).collect();
        assert_eq!(kinds, [FrameKind::Control, FrameKind::Udp]);
        room.run();
        assert_eq!(room.datagram(1 - sender, at(sender as u8 + 1, 5000), b"answer"), Ok(()));
        assert_eq!(room.delivered(sender).len(), 1);
    }
}

#[test]
fn a_broadcast_reaches_everyone_and_a_multicast_everyone_else() {
    for sender in [0, 1] {
        let mut room = Room::new(2);
        for computer in &mut room.computers {
            computer.outside.udp = vec![53];
        }
        room.run();
        let from = at(sender as u8 + 1, 5000);
        for (address, loops) in [([255; 4], true), ([10, 89, 0, 255], true), ([224, 0, 0, 9], false)] {
            let to = Endpoint { address, port: 53 };
            assert_eq!(room.datagram(sender, to, b"all"), Ok(()));
            for number in 0..3 {
                let here = wire::address(number as u8 + 1);
                let cast = if loops { Cast::Broadcast } else { Cast::Multicast(here) };
                let copies = usize::from(loops || number != sender);
                assert_eq!(room.delivered(number), vec![(from, to, b"all".to_vec(), cast); copies]);
            }
        }
    }
}

#[test]
fn the_host_meters_broadcasts() {
    let mut room = Room::new(1);
    room.computers[0].outside.udp = vec![53];
    let to = Endpoint { address: [255; 4], port: 53 };
    let heard = |room: &mut Room, count| {
        for _ in 0..count {
            room.datagram(1, to, b"x").unwrap();
        }
        room.delivered(0).len()
    };
    assert_eq!(heard(&mut room, 70), 64);
    room.computers[0].outside.now += SECOND_NS / 2;
    assert_eq!(heard(&mut room, 70), 32);
    assert!(String::from_utf8(room.session(0).snapshot()).unwrap().ends_with(r#""droppedBroadcasts":44}"#));
}

#[test]
fn connections_carry_data_both_ways_and_end_in_order() {
    for (from, to) in [(0, 1), (1, 0), (1, 2)] {
        let mut room = Room::new(2);
        let (client, server) = room.connected(from, to);
        assert_eq!(server.from.address, wire::address(from as u8 + 1));
        assert_eq!(net_stream::outcome(client.0.token), Outcome::Open(server.from));
        assert_eq!(client.read(), Err(Errno::EAGAIN));
        assert_eq!(client.send(b"ping"), 4);
        room.run();
        assert_eq!(server.read(), b"ping");
        server.write(b"pong");
        room.run();
        assert_eq!(client.read().unwrap(), b"pong");

        // One end finishes, the other still answers.
        assert_eq!(client.send(b"last"), 4);
        client.0.outgoing().shutdown_write();
        room.run();
        assert_eq!(server.read(), b"last");
        assert!(server.at_end());
        server.write(b"bye");
        server.close();
        room.run();
        assert_eq!(client.read().unwrap(), b"bye");
        assert_eq!(client.read().unwrap(), b"");
        client.close(false);
        room.run();
        assert!(room.computers.iter().all(|computer| computer.session.streams.is_empty()));
    }
}

#[test]
fn a_slow_reader_holds_the_sender_back() {
    let mut room = Room::new(1);
    let (client, server) = room.connected(1, 0);
    let data: Vec<u8> = (0..400_000u32).map(|at| (at * 7 + (at >> 8)) as u8).collect();
    let mut sent = 0;
    loop {
        let count = client.send(&data[sent..]);
        if count == 0 {
            break;
        }
        sent += count;
        room.run();
    }
    // One window there and one pipe here.
    assert_eq!(sent, 2 * DEFAULT_PIPE_CAPACITY);
    let mut arrived = Vec::new();
    while arrived.len() < data.len() {
        let piece = server.read();
        assert!(!piece.is_empty());
        arrived.extend(piece);
        room.run();
        sent += client.send(&data[sent..]);
        room.run();
    }
    assert!(arrived == data);
    (client.close(false), server.close());
}

#[test]
fn a_full_link_only_delays() {
    let mut room = Room::new(1);
    room.computers[0].tcp = vec![SERVER];
    room.run();
    room.computers[1].outside.full = vec![1];
    let client = room.connect(1, at(1, 80)).unwrap();
    assert_eq!(client.status(), Err(Errno::EAGAIN));
    room.computers[1].outside.full.clear();
    room.run();
    assert_eq!(client.status(), Ok(()));
    let server = room.computers[0].outside.accepted.pop().unwrap();

    // Everything written before the close arrives, also when it has to wait.
    room.computers[1].outside.full = vec![1];
    assert_eq!(client.send(b"farewell"), 8);
    client.close(false);
    room.run();
    assert_eq!(server.read(), b"");
    room.computers[1].outside.full.clear();
    room.run();
    assert_eq!(server.read(), b"farewell");
    assert!(server.at_end());
    server.close();
}

#[test]
fn a_connection_fails_for_the_reason_there_is() {
    let mut room = Room::new(1);
    for to in [at(1, 81), at(1, 82)] {
        let client = room.connect(1, to).unwrap();
        assert_eq!(client.status(), Err(Errno::ECONNREFUSED));
        client.close(false);
    }
    assert_eq!(room.connect(1, at(7, 80)).unwrap_err(), Errno::EHOSTUNREACH);
    room.computers[0].tcp = vec![SERVER];
    room.run();
    room.computers[1].outside.full = vec![1];
    let client = room.connect(1, at(1, 80)).unwrap();
    // Its program goes before there is an answer.
    let left = room.connect(1, at(1, 80)).unwrap();
    left.close(false);
    room.run();
    let deadline = room.session(1).next_deadline().unwrap();
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.expire(deadline, outside);
    assert_eq!(client.status(), Err(Errno::ETIMEDOUT));
    client.close(false);
    let source = Some(Endpoint { address: [1, 2, 3, 4], port: 0 });
    let made = net_stream::begin().unwrap();
    assert_eq!(session.connect(made, at(1, 80), source, outside), Err(Errno::EADDRNOTAVAIL));
    outside.full.clear();
    room.run();
    assert!(room.session(1).streams.is_empty());
}

#[test]
fn a_reset_is_heard_after_the_data_before_it() {
    let mut room = Room::new(1);
    let (client, server) = room.connected(1, 0);
    server.write(b"first");
    room.run();
    pipes().reset_host_tcp(server.incoming + 1, server.incoming);
    server.close();
    room.run();
    assert_eq!(client.read().unwrap(), b"first");
    assert_eq!(client.read(), Err(Errno::ECONNRESET));
    client.close(false);

    let (client, server) = room.connected(1, 0);
    client.close(true);
    room.run();
    let ended = pipes().get_mut(server.incoming).unwrap().take_stream_error();
    assert_eq!(ended, Some(Errno::ECONNRESET));
    server.close();

    // The link goes: what the other side had not closed is reset.
    let (client, server) = room.connected(1, 0);
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.link_closed(1, "gone", outside);
    assert_eq!(client.read(), Err(Errno::ECONNRESET));
    assert!(session.streams.is_empty());
    (client.close(false), server.close());
}

#[test]
fn a_member_that_breaks_the_rules_is_dropped() {
    let udp = |from, to| {
        let datagram = Datagram { from, to, data: b"x" };
        (FrameKind::Udp, datagram.encode())
    };
    let tcp = |kind, origin, serial, from, value| {
        let id = StreamId { origin, serial };
        let frame = wire::TcpFrame { kind, id, from, to: at(1, 80), value, data: &[] };
        (FrameKind::Tcp, frame.encode())
    };
    use wire::TcpKind::{Accept, Credit, Open};
    let directory = Control::Directory {
        receiver: 2,
        members: vec![
            Member { id: 1, max_payload: 1, max_tcp_data: 1 },
            Member { id: 2, max_payload: 1, max_tcp_data: 1 },
        ],
        bindings: vec![],
        tcp_bindings: vec![],
    };
    let bind = |addr| Control::Bind { id: "a".into(), addr, port: 5 }.encode();
    for frames in [
        vec![udp(at(3, 1), at(1, 53))],
        vec![udp(at(9, 1), at(1, 53))],
        vec![(FrameKind::Udp, vec![1])],
        vec![tcp(Open, 3, 1, at(3, 1), 9)],
        vec![tcp(Open, 2, 5, at(2, 1), 9), tcp(Open, 2, 5, at(2, 2), 9)],
        vec![tcp(Open, 2, 5, at(2, 1), 9), tcp(Open, 2, 4, at(2, 2), 9)],
        vec![tcp(Open, 2, 5, at(2, 1), 9), tcp(Accept, 2, 5, at(2, 1), 9)],
        vec![tcp(Open, 2, 5, at(2, 1), 65536), tcp(Credit, 2, 5, at(2, 1), 1)],
        vec![(FrameKind::Control, directory.encode())],
        vec![(FrameKind::Control, bind(wire::address(3)))],
        vec![(FrameKind::Control, b"{".to_vec())],
        (0..17)
            .map(|id| {
                let bind = Control::Bind { id: id.to_string(), addr: [0; 4], port: 5 + id };
                (FrameKind::Control, bind.encode())
            })
            .collect(),
    ] {
        let mut room = Room::new(2);
        room.computers[0].tcp = vec![SERVER];
        room.run();
        let last = frames.len() - 1;
        for (number, (kind, frame)) in frames.iter().enumerate() {
            let Computer { session, outside, .. } = &mut room.computers[0];
            assert!(outside.closed.is_empty(), "{number} of {frames:?}");
            session.take_frame(1, *kind, frame, outside);
            session.settle(&[SERVER], outside);
            outside.sent.clear();
            assert_eq!(outside.closed.len(), usize::from(number == last), "{number} of {frames:?}");
        }
        assert_eq!(room.session(0).resolve(b"peer-2"), None);
        assert!(room.session(0).resolve(b"peer-3").is_some());
    }
}

#[test]
fn only_as_many_ports_are_announced_as_fit() {
    let mut room = Room::new(1);
    room.computers[1].tcp = (1..=20).map(|port| Endpoint { address: [0; 4], port }).collect();
    room.run();
    assert_eq!(room.session(0).remote_tcp.len(), MAX_BINDINGS);
    assert!(room.session(1).has_room_for(true, 16));
    assert!(!room.session(1).has_room_for(true, 17) && !room.session(1).has_room_for(false, 16));
    // A port that goes makes room for another.
    room.computers[1].tcp.remove(0);
    room.run();
    let ports: Map<u16, ()> = room.session(0).remote_tcp.iter().map(|port| (port.port, ())).collect();
    assert_eq!((ports.len(), ports.contains_key(&1)), (MAX_BINDINGS, false));
}
