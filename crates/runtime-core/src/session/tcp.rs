//! TCP between the machines of a session.
//!
//! Every connection is a pair of kernel pipes, as a connection within one
//! machine is. A program holds one end of the pair and the session the other:
//! it moves what the program writes into frames and what arrives into the
//! pipe. A sender may be [`TCP_WINDOW`] bytes ahead of the reader, which is
//! what a pipe holds, so an arriving frame always fits.
//!
//! What has to be told to the other side follows from the state of the pipes
//! and from what it was told before, so a frame that a full link does not take
//! is simply due again ([`Session::pump`]).

use alloc::vec;
use alloc::vec::Vec;

use wasm_posix_shared::device_notice_wire::KIND_HOST_REQUEST;
use wasm_posix_shared::{Errno, net_readiness as facts};

use super::wire::{self, Broken, Endpoint, StreamId, TCP_WINDOW, TcpFrame, TcpKind};
use super::{FrameKind, Machine, Session};
use crate::pipe::{DEFAULT_PIPE_CAPACITY, PipeBuffer, PipeTable};

const MAX_STREAMS: usize = 64;
/// How long a member may take to answer a connection.
const CONNECT_TIME_NS: i64 = 10_000_000_000;
const FIRST_EPHEMERAL_PORT: u16 = 49152;

/// The two directions of a connection, as the program sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pipes {
    incoming: usize,
    outgoing: usize,
    token: u32,
}

/// A connection to another member, until both sides are done with it.
#[derive(Debug)]
pub(super) struct Stream {
    /// The program's connection, if it was made here and is still open.
    handle: Option<i32>,
    local: Endpoint,
    remote: Endpoint,
    /// `None` once it is reset and only the other side has yet to hear of it.
    pipes: Option<Pipes>,
    /// `Open` or `Accept` is sent.
    introduced: bool,
    connected: bool,
    deadline: Option<i64>,
    /// How much more the other side takes.
    credit: u32,
    /// What arrived and is not yet given back as credit.
    owed: u32,
    fin_sent: bool,
    fin_received: bool,
    read_stop_sent: bool,
    read_stop_received: bool,
    close_sent: bool,
    close_received: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Connecting,
    Open,
    Failed(Errno),
}

/// A connection that a program of this machine made.
#[derive(Debug)]
pub(super) struct Handle {
    state: State,
    local: Endpoint,
    remote: Endpoint,
    pipes: Option<Pipes>,
    /// It goes to this machine itself, so its pipes are the server's, the
    /// other way round.
    own: bool,
    /// The host's request that it carries (`crate::host_request`).
    request: Option<u32>,
}

fn pipes() -> &'static mut PipeTable {
    // SAFETY: the kernel is entered by one caller at a time.
    unsafe { crate::pipe::global_pipe_table() }
}

fn pipe(index: usize) -> &'static mut PipeBuffer {
    pipes().get_mut(index).expect("an end of this pipe is held here")
}

fn watch(held: Pipes) {
    crate::outside_pipes::watch(
        [(held.outgoing, crate::wakeup::WAKE_READABLE), (held.incoming, crate::wakeup::WAKE_WRITABLE)],
        crate::outside_pipes::Owner::Session,
    );
}

/// Give up the ends that the session holds.
fn release(held: Pipes) {
    crate::outside_pipes::unwatch([
        (held.outgoing, crate::wakeup::WAKE_READABLE),
        (held.incoming, crate::wakeup::WAKE_WRITABLE),
    ]);
    pipe(held.incoming).close_write_end();
    pipes().free_if_closed(held.incoming);
    pipe(held.outgoing).close_read_end();
    pipes().free_if_closed(held.outgoing);
}

/// Give up the ends that a program holds.
fn hang_up(held: Pipes) {
    pipe(held.outgoing).close_write_end();
    pipes().free_if_closed(held.outgoing);
    pipe(held.incoming).close_read_end();
    pipes().free_if_closed(held.incoming);
}

impl Handle {
    /// Whoever waits for the connection looks again. A program's waits are the
    /// host's, which cannot see the pipes.
    fn changed(&self) {
        match self.request {
            Some(request) => crate::device_notice::push_once(KIND_HOST_REQUEST, request),
            None => {
                crate::wait_park::with(|parks| parks.note_epoll_ready());
                crate::wakeup::push_device_readable();
            }
        }
    }

    fn state(&self) -> State {
        match (self.state, self.pipes) {
            (State::Open, Some(held)) if self.own && pipe(held.incoming).was_reset_by_owner() => {
                State::Failed(Errno::ECONNRESET)
            }
            (state, _) => state,
        }
    }

    fn unread(&self) -> usize {
        self.pipes.map_or(0, |held| pipe(held.incoming).available())
    }
}

impl Session {
    pub fn has(&self, handle: i32) -> bool {
        self.handles.contains_key(&handle)
    }

    /// Start a connection of a program to a member. It fails at once only for
    /// what is wrong on this side.
    pub fn connect(
        &mut self,
        handle: i32,
        to: Endpoint,
        source: Option<Endpoint>,
        request: Option<u32>,
        machine: &mut dyn Machine,
    ) -> Result<(), Errno> {
        let me = self.me.ok_or(Errno::ENETUNREACH)?;
        if self.handles.contains_key(&handle) {
            return Err(Errno::EALREADY);
        }
        let mut failed = None;
        let member = wire::member(to.address).filter(|member| self.members.contains_key(member));
        match member {
            None => failed = Some(Errno::EHOSTUNREACH),
            Some(member) if member != me && self.max_tcp_data(member) == 0 => {
                failed = Some(Errno::EOPNOTSUPP)
            }
            Some(_) => {}
        }
        if source.is_some_and(|source| !wire::owns(me, source.address)) {
            failed = Some(Errno::EADDRNOTAVAIL);
        }
        let own = member == Some(me);
        let asked = source.map_or(0, |source| source.port);
        let port = match failed {
            None => self.local_port(asked).unwrap_or_else(|error| {
                failed = Some(error);
                0
            }),
            Some(_) => 0,
        };
        if !own && failed.is_none() && (self.streams.len() >= MAX_STREAMS || self.serial == u32::MAX) {
            failed = Some(Errno::ENOBUFS);
        }
        let local = Endpoint { address: wire::address(me), port };
        let mut held = None;
        if !own && failed.is_none() {
            let (incoming, outgoing) = pipes().alloc_tcp_pair(DEFAULT_PIPE_CAPACITY)?;
            let made = Pipes { incoming, outgoing, token: pipe(incoming).tcp_connection_id() };
            watch(made);
            held = Some(made);
            self.serial += 1;
            let deadline = Some(machine.now_ns().saturating_add(CONNECT_TIME_NS));
            self.streams.insert(
                StreamId { origin: me, serial: self.serial },
                Stream::new(Some(handle), local, to, made, 0, deadline),
            );
        }
        let state = failed.map_or(State::Connecting, State::Failed);
        self.handles.insert(handle, Handle { state, local, remote: to, pipes: held, own, request });
        crate::outside_pipes::mark_session();
        Ok(())
    }

    /// The port that a new connection leaves from.
    fn local_port(&mut self, asked: u16) -> Result<u16, Errno> {
        let taken = |session: &Self, port| {
            session.streams.values().any(|stream| stream.local.port == port)
                || session.announced_tcp.iter().any(|binding| binding.port == port)
        };
        if asked != 0 {
            return if taken(self, asked) { Err(Errno::EADDRINUSE) } else { Ok(asked) };
        }
        for _ in FIRST_EPHEMERAL_PORT..=u16::MAX {
            let port = self.next_port;
            self.next_port = port.checked_add(1).unwrap_or(FIRST_EPHEMERAL_PORT);
            if !taken(self, port) {
                return Ok(port);
            }
        }
        Err(Errno::EADDRNOTAVAIL)
    }

    /// `EAGAIN` while the other side has not answered.
    pub fn status(&self, handle: i32) -> Result<(), Errno> {
        match self.handle(handle)?.state() {
            State::Connecting => Err(Errno::EAGAIN),
            State::Open => Ok(()),
            State::Failed(error) => Err(error),
        }
    }

    pub fn local_endpoint(&self, handle: i32) -> Result<Endpoint, Errno> {
        self.handle(handle).map(|handle| handle.local)
    }

    fn handle(&self, handle: i32) -> Result<&Handle, Errno> {
        self.handles.get(&handle).ok_or(Errno::ENOTCONN)
    }

    /// The pipes of a connection that is not broken.
    fn open_pipes(&self, handle: i32) -> Result<Pipes, Errno> {
        self.status(handle)?;
        self.handle(handle)?.pipes.ok_or(Errno::ENOTCONN)
    }

    pub fn send(&mut self, handle: i32, data: &[u8]) -> Result<usize, Errno> {
        let held = self.open_pipes(handle)?;
        let outgoing = pipe(held.outgoing);
        if outgoing.write_shutdown() || !outgoing.is_read_end_open() {
            return Err(Errno::EPIPE);
        }
        match outgoing.try_write(data)? {
            0 if !data.is_empty() => Err(Errno::EAGAIN),
            sent => Ok(sent),
        }
    }

    /// What arrived before a connection broke can still be read.
    pub fn receive(&mut self, handle: i32, out: &mut [u8], peek: bool) -> Result<usize, Errno> {
        let connection = self.handle(handle)?;
        if connection.unread() == 0 {
            self.status(handle)?;
        }
        let held = connection.pipes.ok_or(Errno::ENOTCONN)?;
        let incoming = pipe(held.incoming);
        if out.is_empty() || incoming.read_shutdown() {
            return Ok(0);
        }
        let count = incoming.recv_plain(out, peek).bytes_read;
        if count == 0 && !incoming.read_end_has_eof() {
            return Err(Errno::EAGAIN);
        }
        Ok(count)
    }

    /// Facts for `crate::net_readiness`.
    pub fn readiness(&self, handle: i32) -> Result<u32, Errno> {
        let connection = self.handle(handle)?;
        let unread = if connection.unread() != 0 { facts::RECV_READY } else { 0 };
        let held = match (connection.state(), connection.pipes) {
            (State::Connecting, _) => return Ok(0),
            (State::Open, Some(held)) => held,
            (State::Failed(error), _) => {
                let ended = facts::ERROR | facts::RECV_EOF | facts::SEND_CLOSED | facts::HANGUP;
                return Ok(facts::with_errno(unread | ended, error as u32));
            }
            (State::Open, None) => return Err(Errno::ENOTCONN),
        };
        let (incoming, outgoing) = (pipe(held.incoming), pipe(held.outgoing));
        let mut found = unread;
        if incoming.read_shutdown() || incoming.read_end_has_eof() {
            found |= facts::RECV_EOF;
        }
        if outgoing.write_shutdown() || !outgoing.is_read_end_open() {
            found |= facts::SEND_CLOSED;
        } else if outgoing.free_space() != 0 {
            found |= facts::SEND_READY;
        }
        // One finished direction is only the end of a stream.
        if incoming.read_end_has_eof() && outgoing.write_shutdown() {
            found |= facts::HANGUP;
        }
        Ok(found)
    }

    /// A number that grows with everything new in a direction (0 is reading),
    /// so that an edge-triggered wait sees each piece once.
    pub fn generation(&self, handle: i32, direction: u32) -> Option<u64> {
        let connection = self.handles.get(&handle)?;
        let held = match (connection.state(), connection.pipes) {
            (State::Connecting, _) => return Some(0),
            (State::Open, Some(held)) => held,
            _ => return Some(i64::MAX as u64),
        };
        let moved = |index: usize, unread: bool| {
            let pipe = pipe(index);
            let ended = if unread { pipe.read_end_has_eof() } else { !pipe.is_read_end_open() };
            pipe.stream_position() + if unread { pipe.available() as u64 } else { 0 } + u64::from(ended) + 1
        };
        Some(if direction == 0 { moved(held.incoming, true) } else { moved(held.outgoing, false) })
    }

    pub fn shutdown(&mut self, handle: i32, how: u32) -> Result<(), Errno> {
        let held = self.open_pipes(handle)?;
        if how == 0 || how == 2 {
            pipe(held.incoming).shutdown_read();
        }
        if how == 1 || how == 2 {
            pipe(held.outgoing).shutdown_write();
        }
        crate::outside_pipes::mark_session();
        Ok(())
    }

    /// The program is done with its connection. What it wrote still goes out,
    /// unless it asks for a reset.
    pub fn close(&mut self, handle: i32, reset: bool, machine: &mut dyn Machine) {
        let Some(connection) = self.handles.remove(&handle) else { return };
        let mut stream = self.streams.iter_mut().find(|(_, stream)| stream.handle == Some(handle));
        if let Some((_, stream)) = &mut stream {
            stream.handle = None;
            let held = stream.pipes.expect("a stream with a handle is not reset");
            // Once both ends have ended their data, a reset tells nothing.
            let over = stream.fin_received && pipe(held.outgoing).write_shutdown();
            if !stream.connected || (reset && !over) {
                stream.pipes = None;
                release(held);
            }
        } else if let (true, true, Some(held)) = (connection.own, reset, connection.pipes) {
            let _ = pipes().reset_tcp_connection(held.outgoing, held.incoming, held.token);
        }
        let stream = stream.map(|(&id, _)| id);
        if let Some(held) = connection.pipes {
            hang_up(held);
        }
        if let Some(id) = stream {
            self.pump(id, machine);
        }
    }

    /// Make the connections of this machine to itself.
    pub(super) fn connect_own(&mut self, machine: &mut dyn Machine) {
        let waiting: Vec<i32> = self
            .handles
            .iter()
            .filter(|(_, handle)| handle.own && handle.state == State::Connecting)
            .map(|(&number, _)| number)
            .collect();
        for number in waiting {
            let (local, remote) = {
                let handle = &self.handles[&number];
                (handle.local, handle.remote)
            };
            let made = if self.announces_tcp(remote.port) {
                machine.accept(remote, local)
            } else {
                Err(Errno::ECONNREFUSED)
            };
            let handle = self.handles.get_mut(&number).expect("still there");
            match made {
                Ok(outgoing) => {
                    let token = pipe(outgoing).tcp_connection_id();
                    handle.pipes = Some(Pipes { incoming: outgoing + 1, outgoing, token });
                    handle.state = State::Open;
                }
                Err(error) => handle.state = State::Failed(error),
            }
            handle.changed();
        }
    }

    /// Take a frame for this machine. The caller has checked where it is from.
    pub(super) fn receive_tcp(
        &mut self,
        frame: &TcpFrame,
        machine: &mut dyn Machine,
    ) -> Result<(), Broken> {
        let Some(stream) = self.streams.get_mut(&frame.id) else {
            return match frame.kind {
                TcpKind::Open => self.receive_open(frame, machine),
                // Late, for a connection that is over.
                _ => Ok(()),
            };
        };
        if (stream.local, stream.remote) != (frame.to, frame.from) {
            return Err(Broken("a TCP connection that moved"));
        }
        let Some(held) = stream.pipes else { return Ok(()) };
        crate::outside_pipes::mark_session();
        if let Some(handle) = stream.handle.and_then(|handle| self.handles.get(&handle)) {
            handle.changed();
        }
        match frame.kind {
            TcpKind::Reset => {
                let connected = stream.connected;
                self.break_stream(frame.id, Errno::ECONNRESET, connected);
                return Ok(());
            }
            TcpKind::Refuse => {
                let error = Errno::from_u32(frame.value).unwrap_or(Errno::ECONNREFUSED);
                self.break_stream(frame.id, error, false);
                return Ok(());
            }
            TcpKind::Accept => {
                if stream.connected || frame.id.origin != self.me.unwrap_or(0) {
                    return Err(Broken("an unexpected TCP accept"));
                }
                (stream.connected, stream.credit, stream.deadline) = (true, frame.value, None);
                if let Some(handle) = stream.handle.and_then(|handle| self.handles.get_mut(&handle)) {
                    handle.state = State::Open;
                }
                return Ok(());
            }
            _ if !stream.connected => return Err(Broken("TCP data before the connection")),
            TcpKind::Open => return Err(Broken("a second TCP open")),
            TcpKind::Data => {
                let length = frame.data.len() as u32;
                if stream.fin_received || length > TCP_WINDOW - stream.owed {
                    return Err(Broken("more TCP data than was asked for"));
                }
                stream.owed += length;
                let incoming = pipe(held.incoming);
                if incoming.has_readers() && !incoming.read_shutdown() {
                    let taken = incoming.try_write(frame.data);
                    debug_assert_eq!(taken, Ok(frame.data.len()));
                }
            }
            TcpKind::Credit => {
                if frame.value > TCP_WINDOW - stream.credit {
                    return Err(Broken("more TCP credit than was used"));
                }
                stream.credit += frame.value;
            }
            TcpKind::Fin => {
                if core::mem::replace(&mut stream.fin_received, true) {
                    return Err(Broken("a second TCP end"));
                }
                pipe(held.incoming).shutdown_write();
            }
            TcpKind::ReadStop => {
                stream.read_stop_received = true;
                pipe(held.outgoing).shutdown_read();
            }
            TcpKind::Close => {
                if !stream.fin_received || core::mem::replace(&mut stream.close_received, true) {
                    return Err(Broken("a TCP close without an end"));
                }
            }
        }
        Ok(())
    }

    fn receive_open(&mut self, frame: &TcpFrame, machine: &mut dyn Machine) -> Result<(), Broken> {
        let last = self.last_serials.entry(frame.id.origin).or_default();
        if Some(frame.id.origin) != wire::member(frame.from.address) || frame.id.serial <= *last {
            return Err(Broken("a TCP connection that was there before"));
        }
        *last = frame.id.serial;
        let accepted = if !self.announces_tcp(frame.to.port) {
            Err(Errno::ECONNREFUSED)
        } else if self.streams.len() >= MAX_STREAMS {
            Err(Errno::ENOBUFS)
        } else {
            machine.accept(frame.to, frame.from)
        };
        match accepted {
            Ok(incoming) => {
                let token = pipe(incoming).tcp_connection_id();
                let held = Pipes { incoming, outgoing: incoming + 1, token };
                watch(held);
                crate::outside_pipes::mark_session();
                let stream = Stream::new(None, frame.to, frame.from, held, frame.value, None);
                self.streams.insert(frame.id, stream);
                Ok(())
            }
            Err(error) => {
                let refusal = TcpFrame {
                    kind: TcpKind::Refuse,
                    from: frame.to,
                    to: frame.from,
                    value: error as u32,
                    data: &[],
                    ..*frame
                };
                if self.transmit(frame.from, FrameKind::Tcp, &refusal.encode(), machine) {
                    Ok(())
                } else {
                    Err(Broken("a TCP refusal that could not be sent"))
                }
            }
        }
    }

    /// A connection failed. What arrived stays readable if it was connected.
    fn break_stream(&mut self, id: StreamId, error: Errno, keep: bool) {
        let Some(stream) = self.streams.remove(&id) else { return };
        let Some(held) = stream.pipes else { return };
        if !keep {
            pipe(held.incoming).shutdown_read();
        }
        let _ = pipes().report_tcp_peer_reset(held.incoming, held.outgoing, held.token, true);
        if let Some(handle) = stream.handle.and_then(|handle| self.handles.get_mut(&handle)) {
            handle.state = State::Failed(error);
            handle.changed();
        }
        release(held);
    }

    /// The way to some members, or to all, is gone. A connection that the
    /// other side had already closed in order ends in order.
    pub(super) fn cut_streams(&mut self, member: Option<u8>, force: bool) {
        let cut: Vec<StreamId> = self
            .streams
            .iter()
            .filter(|(_, stream)| {
                member.is_none_or(|member| stream.remote.address == wire::address(member))
            })
            .map(|(&id, _)| id)
            .collect();
        for id in cut {
            let stream = &self.streams[&id];
            if let (false, true, Some(held)) = (force, stream.close_received, stream.pipes) {
                pipe(held.outgoing).shutdown_read();
                self.streams.remove(&id);
                release(held);
            } else {
                let connected = stream.connected;
                let error = if connected { Errno::ECONNRESET } else { Errno::EHOSTUNREACH };
                self.break_stream(id, error, connected);
            }
        }
    }

    /// End the connections of this machine to itself, as its address goes.
    pub(super) fn cut_own(&mut self) {
        for handle in self.handles.values_mut().filter(|handle| handle.own) {
            if let Some(held) = handle.pipes {
                let _ = pipes().reset_tcp_connection(held.outgoing, held.incoming, held.token);
            }
            handle.state = State::Failed(Errno::ECONNRESET);
            handle.changed();
        }
    }

    pub(super) fn next_connect_deadline(&self) -> Option<i64> {
        self.streams.values().filter_map(|stream| stream.deadline).min()
    }

    pub(super) fn expire_connects(&mut self, now: i64) {
        for stream in self.streams.values_mut() {
            if stream.deadline.is_some_and(|deadline| deadline <= now) {
                stream.deadline = None;
                if let Some(handle) = stream.handle.take().and_then(|handle| self.handles.get_mut(&handle)) {
                    handle.state = State::Failed(Errno::ETIMEDOUT);
                    handle.changed();
                }
                // The other side still has to hear of it.
                if let Some(held) = stream.pipes.take() {
                    release(held);
                }
                crate::outside_pipes::mark_session();
            }
        }
    }

    pub(super) fn pump_streams(&mut self, machine: &mut dyn Machine) {
        let all: Vec<StreamId> = self.streams.keys().copied().collect();
        for id in all {
            self.pump(id, machine);
        }
    }

    /// Tell the other side at once what a program's call has made due. The call
    /// may go on to wait for the answer.
    pub fn pump_handle(&mut self, handle: i32, machine: &mut dyn Machine) {
        let stream = self.streams.iter().find(|(_, stream)| stream.handle == Some(handle));
        if let Some(id) = stream.map(|(&id, _)| id) {
            self.pump(id, machine);
        }
    }

    /// Tell the other side what is due, as far as the link takes it.
    fn pump(&mut self, id: StreamId, machine: &mut dyn Machine) {
        let Some(mut stream) = self.streams.remove(&id) else { return };
        let remote = stream.remote;
        let max_data = wire::member(remote.address).map_or(0, |member| self.max_tcp_data(member));
        let mut send = |stream: &Stream, kind, value, data: &[u8]| {
            let frame = TcpFrame { kind, id, from: stream.local, to: stream.remote, value, data };
            self.transmit(remote, FrameKind::Tcp, &frame.encode(), machine)
        };
        let unsent = |stream: &Stream| {
            stream.pipes.filter(|_| stream.handle.is_some()).map(|held| pipe(held.outgoing).available())
        };
        let before = unsent(&stream);
        let over = stream.tell(max_data, &mut send);
        if unsent(&stream) != before {
            // There is room to write again.
            if let Some(handle) = stream.handle.and_then(|handle| self.handles.get(&handle)) {
                handle.changed();
            }
        }
        if !over {
            self.streams.insert(id, stream);
        } else if let Some(held) = stream.pipes {
            release(held);
        }
    }
}

impl Stream {
    fn new(
        handle: Option<i32>,
        local: Endpoint,
        remote: Endpoint,
        held: Pipes,
        credit: u32,
        deadline: Option<i64>,
    ) -> Self {
        Self {
            handle,
            local,
            remote,
            pipes: Some(held),
            introduced: false,
            connected: false,
            deadline,
            credit,
            owed: 0,
            fin_sent: false,
            fin_received: false,
            read_stop_sent: false,
            read_stop_received: false,
            close_sent: false,
            close_received: false,
        }
    }

    /// Send what is due until `send` refuses. Returns whether both sides are
    /// done with the connection.
    fn tell(
        &mut self,
        max_data: usize,
        send: &mut dyn FnMut(&Self, TcpKind, u32, &[u8]) -> bool,
    ) -> bool {
        let reset = Errno::ECONNRESET as u32;
        let Some(held) = self.pipes else {
            // Without an introduction there is nobody to tell.
            return !self.introduced || send(self, TcpKind::Reset, reset, &[]);
        };
        if !self.introduced {
            let kind = if self.deadline.is_some() { TcpKind::Open } else { TcpKind::Accept };
            if !send(self, kind, TCP_WINDOW, &[]) {
                return false;
            }
            (self.introduced, self.connected) = (true, kind == TcpKind::Accept);
        }
        if !self.connected {
            return false;
        }
        let (incoming, outgoing) = (pipe(held.incoming), pipe(held.outgoing));
        if outgoing.was_reset_by_owner() {
            self.pipes = None;
            release(held);
            return send(self, TcpKind::Reset, reset, &[]);
        }

        let mut piece = Vec::new();
        while !self.read_stop_received {
            let size = outgoing.available().min(self.credit as usize).min(max_data);
            if size == 0 {
                break;
            }
            piece.resize(size, 0);
            outgoing.recv_plain(&mut piece, true);
            if !send(self, TcpKind::Data, 0, &piece) {
                return false;
            }
            outgoing.recv_plain(&mut piece, false);
            self.credit -= size as u32;
        }
        let written = !outgoing.is_write_end_open()
            && (self.read_stop_received || outgoing.available() == 0);
        if written && !self.fin_sent {
            if !send(self, TcpKind::Fin, 0, &[]) {
                return false;
            }
            self.fin_sent = true;
        }

        let closed = !incoming.has_readers();
        if incoming.read_shutdown() && !closed && !self.read_stop_sent {
            if !send(self, TcpKind::ReadStop, 0, &[]) {
                return false;
            }
            self.read_stop_sent = true;
        }
        let unread = if closed { 0 } else { incoming.available() as u32 };
        let read = self.owed - unread;
        if read != 0 && !self.read_stop_sent {
            if !send(self, TcpKind::Credit, read, &[]) {
                return false;
            }
            self.owed -= read;
        }
        if closed && self.fin_sent && !self.close_sent {
            if !send(self, TcpKind::Close, 0, &[]) {
                return false;
            }
            self.close_sent = true;
        }
        self.close_sent && self.fin_received
    }
}
