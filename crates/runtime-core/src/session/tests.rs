use super::*;
use crate::pipe::DEFAULT_PIPE_CAPACITY;
use std::collections::{BTreeMap as Map, VecDeque};
use std::{vec, vec::Vec};
use wasm_posix_shared::net_readiness as facts;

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

impl Machine for Outside {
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

    fn connect(&mut self, from: usize, handle: i32, to: Endpoint) {
        let Computer { session, outside, .. } = &mut self.computers[from];
        session.connect(handle, to, None, None, outside).unwrap();
        self.run();
    }

    /// A connection between two computers. Returns the server's end.
    fn connected(&mut self, from: usize, handle: i32, to: usize) -> Accepted {
        self.computers[to].tcp = vec![SERVER];
        self.run();
        self.connect(from, handle, at(to as u8 + 1, 80));
        assert_eq!(self.session(from).status(handle), Ok(()));
        self.computers[to].outside.accepted.pop().unwrap()
    }

    fn close(&mut self, number: usize, handle: i32, reset: bool) {
        let Computer { session, outside, .. } = &mut self.computers[number];
        session.close(handle, reset, outside);
    }

    fn session(&mut self, number: usize) -> &mut Session {
        &mut self.computers[number].session
    }

    fn read(&mut self, number: usize, handle: i32) -> Result<Vec<u8>, Errno> {
        let mut out = vec![0; DEFAULT_PIPE_CAPACITY];
        let count = self.session(number).receive(handle, &mut out, false)?;
        out.truncate(count);
        Ok(out)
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
fn datagrams_reach_the_machine_they_are_for() {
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
        let server = room.connected(from, 5, to);
        assert_eq!(server.from.address, wire::address(from as u8 + 1));
        assert_eq!(room.session(from).local_endpoint(5), Ok(server.from));
        assert_eq!(room.read(from, 5), Err(Errno::EAGAIN));
        assert_eq!(room.session(from).readiness(5), Ok(facts::SEND_READY));
        assert_eq!(room.session(from).send(5, b"ping"), Ok(4));
        room.run();
        assert_eq!(server.read(), b"ping");
        let before = room.session(from).generation(5, 0);
        server.write(b"pong");
        room.run();
        assert_ne!(room.session(from).generation(5, 0), before);
        assert_eq!(room.session(from).readiness(5), Ok(facts::RECV_READY | facts::SEND_READY));
        let mut peeked = [0; 2];
        assert_eq!(room.session(from).receive(5, &mut peeked, true), Ok(2));
        assert_eq!(room.read(from, 5).unwrap(), b"pong");

        // One end finishes, the other still answers.
        assert_eq!(room.session(from).send(5, b"last"), Ok(4));
        room.session(from).shutdown(5, 1).unwrap();
        assert_eq!(room.session(from).send(5, b"x"), Err(Errno::EPIPE));
        room.run();
        assert_eq!(server.read(), b"last");
        assert!(server.at_end());
        server.write(b"bye");
        server.close();
        room.run();
        assert_eq!(room.read(from, 5).unwrap(), b"bye");
        assert_eq!(room.read(from, 5).unwrap(), b"");
        let over = facts::RECV_EOF | facts::SEND_CLOSED | facts::HANGUP;
        assert_eq!(room.session(from).readiness(5), Ok(over));
        room.close(from, 5, false);
        room.run();
        for computer in &room.computers {
            assert!(computer.session.streams.is_empty() && computer.session.handles.is_empty());
        }
    }
}

#[test]
fn a_slow_reader_holds_the_sender_back() {
    let mut room = Room::new(1);
    let server = room.connected(1, 5, 0);
    let data: Vec<u8> = (0..400_000u32).map(|at| (at * 7 + (at >> 8)) as u8).collect();
    let mut sent = 0;
    loop {
        match room.session(1).send(5, &data[sent..]) {
            Ok(count) => sent += count,
            Err(error) => {
                assert_eq!(error, Errno::EAGAIN);
                break;
            }
        }
        room.run();
    }
    // One window there and one pipe here.
    assert_eq!(sent, 2 * DEFAULT_PIPE_CAPACITY);
    assert_eq!(room.session(1).readiness(5), Ok(0));
    let mut arrived = Vec::new();
    while arrived.len() < data.len() {
        let piece = server.read();
        assert!(!piece.is_empty());
        arrived.extend(piece);
        room.run();
        if sent < data.len() {
            sent += room.session(1).send(5, &data[sent..]).unwrap_or(0);
            room.run();
        }
    }
    assert!(arrived == data);
}

#[test]
fn a_full_link_only_delays() {
    let mut room = Room::new(1);
    room.computers[0].tcp = vec![SERVER];
    room.run();
    room.computers[1].outside.full = vec![1];
    room.connect(1, 5, at(1, 80));
    assert_eq!(room.session(1).status(5), Err(Errno::EAGAIN));
    room.computers[1].outside.full.clear();
    room.run();
    assert_eq!(room.session(1).status(5), Ok(()));
    let server = room.computers[0].outside.accepted.pop().unwrap();

    // Everything written before the close arrives, also when it has to wait.
    room.computers[1].outside.full = vec![1];
    assert_eq!(room.session(1).send(5, b"farewell"), Ok(8));
    room.close(1, 5, false);
    room.run();
    assert_eq!(server.read(), b"");
    room.computers[1].outside.full.clear();
    room.run();
    assert_eq!(server.read(), b"farewell");
    assert!(server.at_end());
}

#[test]
fn a_connection_fails_for_the_reason_there_is() {
    let mut room = Room::new(1);
    for (handle, to, error) in [
        (1, at(1, 81), Errno::ECONNREFUSED),
        (2, at(7, 80), Errno::EHOSTUNREACH),
        (3, at(2, 81), Errno::ECONNREFUSED),
    ] {
        room.connect(1, handle, to);
        assert_eq!(room.session(1).status(handle), Err(error), "{to:?}");
        let ended = facts::ERROR | facts::RECV_EOF | facts::SEND_CLOSED | facts::HANGUP;
        assert_eq!(room.session(1).readiness(handle), Ok(facts::with_errno(ended, error as u32)));
    }
    room.computers[0].tcp = vec![SERVER];
    room.run();
    room.computers[1].outside.full = vec![1];
    room.connect(1, 4, at(1, 80));
    let deadline = room.session(1).next_deadline().unwrap();
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.expire(deadline, outside);
    assert_eq!(session.status(4), Err(Errno::ETIMEDOUT));
    session.close(4, false, outside);
    let source = Some(Endpoint { address: [1, 2, 3, 4], port: 0 });
    session.connect(6, at(1, 80), source, None, outside).unwrap();
    assert_eq!(session.status(6), Err(Errno::EADDRNOTAVAIL));
    outside.full.clear();
    room.run();
    assert!(room.session(1).streams.is_empty());
}

#[test]
fn a_reset_is_heard_after_the_data_before_it() {
    let mut room = Room::new(1);
    let server = room.connected(1, 5, 0);
    server.write(b"first");
    room.run();
    pipes().reset_host_tcp(server.incoming + 1, server.incoming);
    server.close();
    room.run();
    assert_eq!(room.read(1, 5).unwrap(), b"first");
    assert_eq!(room.read(1, 5), Err(Errno::ECONNRESET));

    room.close(1, 5, false);

    let server = room.connected(1, 6, 0);
    room.close(1, 6, true);
    room.run();
    let ended = pipes().get_mut(server.incoming).unwrap().take_stream_error();
    assert_eq!(ended, Some(Errno::ECONNRESET));
    server.close();

    // The link goes: what the other side had not closed is reset.
    let _server = room.connected(1, 7, 0);
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.link_closed(1, "gone", outside);
    assert_eq!(session.status(7), Err(Errno::ECONNRESET));
    assert_eq!(session.send(7, b"x"), Err(Errno::ECONNRESET));
    session.close(7, false, outside);
    assert!(session.handles.is_empty());
}

#[test]
fn a_machine_reaches_itself_at_its_session_address() {
    let mut room = Room::new(1);
    let server = room.connected(1, 5, 1);
    assert_eq!(server.from.address, wire::address(2));
    assert_eq!(room.session(1).send(5, b"me"), Ok(2));
    assert_eq!(server.read(), b"me");
    server.write(b"too");
    assert_eq!(room.read(1, 5).unwrap(), b"too");
    server.close();
    assert_eq!(room.read(1, 5).unwrap(), b"");
    room.close(1, 5, false);

    let _server = room.connected(1, 6, 1);
    let Computer { session, outside, .. } = &mut room.computers[1];
    session.leave(outside);
    assert_eq!(session.status(6), Err(Errno::ECONNRESET));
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
