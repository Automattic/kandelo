//! TCP connections whose other end is outside the machine.
//!
//! A program holds one end of a pair of kernel pipes, as it does of a
//! connection within the machine. The other end belongs to whoever carries the
//! data on: the session, for one of its members (`crate::session`), or the
//! host, for any other place and for a client that reached a server here.
//!
//! For the host, the kernel itself moves the data between the pipes and the
//! host's socket, as far as both have room: a program that does not read stops
//! the kernel reading, and then the network. The host says when its socket
//! changed ([`changed`]); a program's changes of the pipes come from
//! [`crate::outside_pipes`].

use alloc::collections::BTreeMap;

use wasm_posix_shared::Errno;

use crate::outside_pipes::{self, Owner};
use crate::pipe::{DEFAULT_PIPE_CAPACITY, PipeBuffer, PipeTable};
use crate::process::HostIO;
use crate::process_table::ProcessTable;
use crate::session::{self, wire::Endpoint};
use crate::socket::PeerCred;
use crate::wakeup::{self, WAKE_READABLE, WAKE_WRITABLE};

/// The two directions of a connection, as the program sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pipes {
    pub incoming: usize,
    pub outgoing: usize,
    /// The connection's number, also for the host.
    pub token: u32,
}

fn pipes() -> &'static mut PipeTable {
    // SAFETY: the kernel is entered by one caller at a time.
    unsafe { crate::pipe::global_pipe_table() }
}

impl Pipes {
    /// The pair whose first pipe is `incoming`.
    pub fn pair(incoming: usize) -> Self {
        let token = pipes().get(incoming).map_or(0, |pipe| pipe.tcp_connection_id());
        Self { incoming, outgoing: incoming + 1, token }
    }

    pub fn incoming(&self) -> &'static mut PipeBuffer {
        pipes().get_mut(self.incoming).expect("an end of this pipe is held here")
    }

    pub fn outgoing(&self) -> &'static mut PipeBuffer {
        pipes().get_mut(self.outgoing).expect("an end of this pipe is held here")
    }

    fn outside_changes(&self) -> [(usize, u8); 2] {
        [(self.outgoing, WAKE_READABLE), (self.incoming, WAKE_WRITABLE)]
    }

    /// Hold the end outside of the machine: `owner` hears what a program does.
    pub fn watch(&self, owner: Owner) {
        outside_pipes::watch(self.outside_changes(), owner);
    }

    /// Give up the end outside of the machine.
    pub fn release(self) {
        outside_pipes::unwatch(self.outside_changes());
        self.incoming().close_write_end();
        pipes().free_if_closed(self.incoming);
        self.outgoing().close_read_end();
        pipes().free_if_closed(self.outgoing);
    }

    /// Give up a program's end.
    pub fn hang_up(self) {
        self.outgoing().close_write_end();
        pipes().free_if_closed(self.outgoing);
        self.incoming().close_read_end();
        pipes().free_if_closed(self.incoming);
    }

    /// The outside is gone. What arrived can still be read.
    pub fn reset(&self) {
        let _ = pipes().report_tcp_peer_reset(self.incoming, self.outgoing, self.token, true);
    }

    /// No program holds the connection any more.
    pub fn deserted(&self) -> bool {
        !self.incoming().has_readers() && !self.outgoing().is_write_end_open()
    }
}

/// How a program's `connect` is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Connecting,
    /// Connected, from this address.
    Open(Endpoint),
    Failed(Errno),
}

/// A connection that the host carries.
#[derive(Debug)]
struct Carried {
    pipes: Pipes,
    open: bool,
    /// Where the program sends from: zeros for what nobody chose yet.
    from: Endpoint,
    /// The outside has sent all it will.
    arrived: bool,
    /// The host knows that the program reads no more.
    unread: bool,
    /// The host knows that the program writes no more.
    written: bool,
}

#[derive(Debug, Default)]
struct Streams {
    outcomes: BTreeMap<u32, Outcome>,
    carried: BTreeMap<u32, Carried>,
}

static STREAMS: spin::Mutex<Streams> =
    spin::Mutex::new(Streams { outcomes: BTreeMap::new(), carried: BTreeMap::new() });

/// The pipes of a connection that a program begins.
pub(crate) fn begin() -> Result<Pipes, Errno> {
    let (incoming, _) = pipes().alloc_tcp_pair(DEFAULT_PIPE_CAPACITY)?;
    let made = Pipes::pair(incoming);
    STREAMS.lock().outcomes.insert(made.token, Outcome::Connecting);
    Ok(made)
}

/// Start a program's connection. Its pipes say when there is an outcome.
pub fn connect(
    host: &mut dyn HostIO,
    to: Endpoint,
    source: Option<Endpoint>,
    peer: PeerCred,
) -> Result<Pipes, Errno> {
    let made = begin()?;
    let asked = if session::with(|session| session.reaches(to.address)) {
        session::with_machine(host, None, |session, machine| session.connect(made, to, source, machine))
    } else {
        let asked = match source {
            Some(from) if from.address != [0; 4] && !can_leave_from(from.address, host) => {
                Err(Errno::EADDRNOTAVAIL)
            }
            Some(Endpoint { address, port }) => {
                host.host_net_connect_from(made.token as i32, &to.address, to.port, address, port, peer)
            }
            None => host.host_net_connect(made.token as i32, &to.address, to.port, peer),
        };
        if asked.is_ok() {
            carry(made, false, source.unwrap_or_default());
            pump(made.token, host);
        }
        asked
    };
    if let Err(error) = asked {
        forget(made.token);
        made.hang_up();
        made.release();
        return Err(error);
    }
    Ok(made)
}

/// Queue a client of the host at the server on `to`'s port. Returns the
/// connection's number, by which the kernel then asks for its data.
pub fn accept(table: &mut ProcessTable, to: Endpoint, from: Endpoint) -> Result<u32, Errno> {
    let (pid, fd) = table.pick_tcp_listener_target(to.port, 0)?.ok_or(Errno::ECONNREFUSED)?;
    let incoming = table.inject_connection(pid, fd, (from.address, from.port), to.address)?;
    let made = Pipes::pair(incoming);
    carry(made, true, Endpoint::default());
    Ok(made.token)
}

/// Whether a connection that leaves the machine can come from `address`. That
/// is what eth0 has. In a session that is the session's address, and a program
/// may still have the one of the link that leads out.
fn can_leave_from(address: [u8; 4], host: &mut dyn HostIO) -> bool {
    crate::netif::is_own_address(address, host)
        || crate::netif::outside_link().is_some_and(|link| link.address == address)
}

fn carry(pipes: Pipes, open: bool, from: Endpoint) {
    pipes.watch(Owner::Host(pipes.token));
    let carried = Carried { pipes, open, from, arrived: false, unread: false, written: false };
    STREAMS.lock().carried.insert(pipes.token, carried);
}

/// A port that no connection of these has.
fn free_port() -> u16 {
    const FIRST: u16 = 49152;
    static NEXT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(0);
    let streams = STREAMS.lock();
    loop {
        let port = FIRST + NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed) % (u16::MAX - FIRST + 1);
        // There are more ports than a process table can have connections.
        if streams.carried.values().all(|carried| carried.from.port != port) {
            return port;
        }
    }
}

/// How a connection that a program made is going.
pub fn outcome(token: u32) -> Outcome {
    STREAMS.lock().outcomes.get(&token).copied().unwrap_or(Outcome::Failed(Errno::ENOTCONN))
}

/// The program knows the outcome, or does not want to any more. Returns
/// whether this was new.
pub fn forget(token: u32) -> bool {
    STREAMS.lock().outcomes.remove(&token).is_some()
}

/// Whoever carries a connection has its outcome.
pub fn settled(pipes: &Pipes, outcome: Outcome) {
    // Without an entry, no program waits for it.
    if let Some(known) = STREAMS.lock().outcomes.get_mut(&pipes.token) {
        *known = outcome;
    }
    for (pipe, change) in [(pipes.outgoing, WAKE_WRITABLE), (pipes.incoming, WAKE_READABLE)] {
        crate::epoll::notify(crate::epoll::Source::Pipe(pipe as u32, change), 0x1f);
        wakeup::push(pipe as u32, change);
    }
}

/// The host's end of a connection has data, room, an end or an error that it
/// did not have. 0 is the host's names: a lookup has an answer.
pub fn changed(token: u32) {
    if token == 0 {
        crate::wait_park::note_readiness();
    } else {
        outside_pipes::mark_host(token);
    }
}

/// Move what can be moved, for the connections of which something changed.
pub fn settle(host: &mut dyn HostIO) {
    for token in outside_pipes::take_host_due() {
        pump(token, host);
    }
}

pub(crate) fn pump(token: u32, host: &mut dyn HostIO) {
    // Not locked while the host works.
    let Some(mut carried) = STREAMS.lock().carried.remove(&token) else { return };
    if carried.advance(host) {
        STREAMS.lock().carried.insert(token, carried);
    } else {
        carried.pipes.release();
    }
}

impl Carried {
    /// Returns whether there is more to come.
    fn advance(&mut self, host: &mut dyn HostIO) -> bool {
        let (pipes, handle) = (self.pipes, self.pipes.token as i32);
        if pipes.outgoing().was_reset_by_owner() || (!self.open && pipes.deserted()) {
            let _ = host.host_net_close(handle, true);
            return false;
        }
        if !self.open {
            match host.host_net_connect_status(handle) {
                Err(Errno::EAGAIN) => return true,
                Ok(()) => {
                    self.open = true;
                    let from = self.source(host);
                    settled(&pipes, Outcome::Open(from));
                }
                Err(error) => {
                    settled(&pipes, Outcome::Failed(error));
                    let _ = host.host_net_close(handle, false);
                    return false;
                }
            }
        }
        if self.receive(host).is_err() {
            pipes.reset();
            let _ = host.host_net_close(handle, true);
            return false;
        }
        if self.send(host).is_err() {
            // The outside takes no more. What it has sent can still come, and
            // then the reason.
            pipes.outgoing().shutdown_read();
            self.written = true;
        }
        if self.written && pipes.deserted() {
            let _ = host.host_net_close(handle, false);
            return false;
        }
        true
    }

    /// Where the connection comes from, as the program sees it. An address that
    /// the program chose stays. For the rest the host says what it knows: the
    /// port of a real socket, or all of it for a service of its own. What is
    /// still open then is this side of the gateway.
    fn source(&mut self, host: &mut dyn HostIO) -> Endpoint {
        let (address, port) = host.host_net_local_endpoint(self.pipes.token as i32).unwrap_or_default();
        self.from.port = match (port, self.from.port) {
            (0, 0) => free_port(),
            (0, chosen) => chosen,
            (port, _) => port,
        };
        self.from.address = [self.from.address, address, crate::netif::OUTSIDE_LINK.address]
            .into_iter()
            .find(|address| *address != [0; 4])
            .unwrap_or_default();
        self.from
    }

    fn receive(&mut self, host: &mut dyn HostIO) -> Result<(), Errno> {
        let handle = self.pipes.token as i32;
        let incoming = self.pipes.incoming();
        if !incoming.has_readers() || incoming.read_shutdown() {
            if !core::mem::replace(&mut self.unread, true) {
                let _ = host.host_net_shutdown(handle, wasm_posix_shared::socket::SHUT_RD);
            }
            return Ok(());
        }
        while !self.arrived {
            let room = incoming.back()?;
            if room.is_empty() {
                break;
            }
            match host.host_net_recv(handle, room) {
                Ok(0) => {
                    self.arrived = true;
                    incoming.shutdown_write();
                }
                Ok(count) => incoming.add_back(count),
                Err(Errno::EAGAIN) => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn send(&mut self, host: &mut dyn HostIO) -> Result<(), Errno> {
        let handle = self.pipes.token as i32;
        let outgoing = self.pipes.outgoing();
        while !self.written && outgoing.available() != 0 {
            match host.host_net_send(handle, outgoing.front()) {
                Ok(0) | Err(Errno::EAGAIN) => return Ok(()),
                Ok(count) => outgoing.take_front(count),
                Err(error) => return Err(error),
            }
        }
        if !self.written && !outgoing.is_write_end_open() {
            self.written = true;
            host.host_net_shutdown(handle, wasm_posix_shared::socket::SHUT_WR)?;
        }
        Ok(())
    }
}
