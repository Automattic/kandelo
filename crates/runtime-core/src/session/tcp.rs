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

use alloc::vec::Vec;

use wasm_posix_shared::Errno;

use super::wire::{self, Broken, Endpoint, StreamId, TCP_WINDOW, TcpFrame, TcpKind};
use super::{FrameKind, Machine, Session};
use crate::net_stream::{self, Outcome, Pipes};
use crate::outside_pipes::Owner;

const MAX_STREAMS: usize = 64;
/// How long a member may take to answer a connection.
const CONNECT_TIME_NS: i64 = 10_000_000_000;
const FIRST_EPHEMERAL_PORT: u16 = 49152;

/// A connection to another member, until both sides are done with it.
#[derive(Debug)]
pub(super) struct Stream {
    local: Endpoint,
    remote: Endpoint,
    /// `None` once it is reset and only the other side has yet to hear of it.
    pipes: Option<Pipes>,
    /// `Open` or `Accept` is sent.
    introduced: bool,
    connected: bool,
    /// Until when the other side may answer a connection that was made here.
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

impl Session {
    /// Whether a connection to `address` is one to another member, or would
    /// be if there were one.
    pub fn reaches(&self, address: [u8; 4]) -> bool {
        self.me.is_some() && wire::member(address).is_some()
    }

    /// Start a program's connection to a member. How it goes on is told with
    /// [`net_stream::settled`].
    pub fn connect(
        &mut self,
        pipes: Pipes,
        to: Endpoint,
        source: Option<Endpoint>,
        machine: &mut dyn Machine,
    ) -> Result<(), Errno> {
        let me = self.me.ok_or(Errno::ENETUNREACH)?;
        let member = wire::member(to.address)
            .filter(|member| self.members.contains_key(member))
            .ok_or(Errno::EHOSTUNREACH)?;
        if self.max_tcp_data(member) == 0 {
            return Err(Errno::EOPNOTSUPP);
        }
        if source.is_some_and(|source| !wire::owns(me, source.address)) {
            return Err(Errno::EADDRNOTAVAIL);
        }
        if self.streams.len() >= MAX_STREAMS || self.serial == u32::MAX {
            return Err(Errno::ENOBUFS);
        }
        let port = self.local_port(source.map_or(0, |source| source.port))?;
        let local = Endpoint { address: wire::address(me), port };
        self.serial += 1;
        let id = StreamId { origin: me, serial: self.serial };
        let deadline = Some(machine.now_ns().saturating_add(CONNECT_TIME_NS));
        pipes.watch(Owner::Session);
        self.streams.insert(id, Stream::new(local, to, pipes, 0, deadline));
        // The call may go on to wait for the answer.
        self.pump(id, machine);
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
        match frame.kind {
            TcpKind::Reset => {
                self.break_stream(frame.id, Errno::ECONNRESET);
                return Ok(());
            }
            TcpKind::Refuse => {
                let error = Errno::from_u32(frame.value).unwrap_or(Errno::ECONNREFUSED);
                self.break_stream(frame.id, error);
                return Ok(());
            }
            TcpKind::Accept => {
                if stream.connected || frame.id.origin != self.me.unwrap_or(0) {
                    return Err(Broken("an unexpected TCP accept"));
                }
                (stream.connected, stream.credit, stream.deadline) = (true, frame.value, None);
                net_stream::settled(&held, Outcome::Open(stream.local));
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
                let incoming = held.incoming();
                if incoming.has_readers() && !incoming.read_shutdown() {
                    // It has room, but perhaps the machine has no memory.
                    if incoming.try_write(frame.data) != Ok(frame.data.len()) {
                        stream.pipes = None;
                        held.reset();
                        held.release();
                    }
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
                held.incoming().shutdown_write();
            }
            TcpKind::ReadStop => {
                stream.read_stop_received = true;
                held.outgoing().shutdown_read();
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
                let held = Pipes::pair(incoming);
                held.watch(Owner::Session);
                crate::outside_pipes::mark_session();
                let stream = Stream::new(frame.to, frame.from, held, frame.value, None);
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

    /// A connection failed, or was never made.
    fn break_stream(&mut self, id: StreamId, error: Errno) {
        let Some(stream) = self.streams.remove(&id) else { return };
        let Some(held) = stream.pipes else { return };
        if !stream.connected {
            net_stream::settled(&held, Outcome::Failed(error));
            held.incoming().shutdown_read();
        }
        held.reset();
        held.release();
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
                held.outgoing().shutdown_read();
                self.streams.remove(&id);
                held.release();
            } else {
                let error = if stream.connected { Errno::ECONNRESET } else { Errno::EHOSTUNREACH };
                self.break_stream(id, error);
            }
        }
    }

    pub(super) fn next_connect_deadline(&self) -> Option<i64> {
        self.streams.values().filter_map(|stream| stream.deadline).min()
    }

    pub(super) fn expire_connects(&mut self, now: i64) {
        for stream in self.streams.values_mut() {
            if stream.deadline.is_some_and(|deadline| deadline <= now) {
                stream.deadline = None;
                // The other side still has to hear of it.
                if let Some(held) = stream.pipes.take() {
                    net_stream::settled(&held, Outcome::Failed(Errno::ETIMEDOUT));
                    held.release();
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

    /// Tell the other side what is due, as far as the link takes it.
    fn pump(&mut self, id: StreamId, machine: &mut dyn Machine) {
        let Some(mut stream) = self.streams.remove(&id) else { return };
        let remote = stream.remote;
        let max_data = wire::member(remote.address).map_or(0, |member| self.max_tcp_data(member));
        let mut send = |stream: &Stream, kind, value, data: &[u8]| {
            let frame = TcpFrame { kind, id, from: stream.local, to: stream.remote, value, data };
            self.transmit(remote, FrameKind::Tcp, &frame.encode(), machine)
        };
        let over = stream.tell(max_data, &mut send);
        if !over {
            self.streams.insert(id, stream);
        } else if let Some(held) = stream.pipes {
            held.release();
        }
    }
}

impl Stream {
    fn new(
        local: Endpoint,
        remote: Endpoint,
        held: Pipes,
        credit: u32,
        deadline: Option<i64>,
    ) -> Self {
        Self {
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
        // Nobody waits for the answer any more.
        let given_up = self.deadline.is_some() && held.deserted();
        if given_up || held.outgoing().was_reset_by_owner() {
            self.pipes = None;
            held.release();
            return !self.introduced || send(self, TcpKind::Reset, reset, &[]);
        }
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
        let (incoming, outgoing) = (held.incoming(), held.outgoing());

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
