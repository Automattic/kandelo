//! This computer's session, and what it needs of the kernel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_shared::Errno;

use super::wire::{Datagram, Endpoint};
use super::{Cast, FrameKind, SessionComputer, Session};
use crate::process::HostIO;

static SESSION: spin::Mutex<Session> = spin::Mutex::new(Session::new());

/// Look at the session, or do what needs neither its links nor the processes.
pub fn with<R>(f: impl FnOnce(&mut Session) -> R) -> R {
    f(&mut SESSION.lock())
}

/// Do something that may send or deliver.
pub fn with_computer<R>(
    host: &mut dyn HostIO,
    f: impl FnOnce(&mut Session, &mut dyn SessionComputer) -> R,
) -> R {
    f(&mut SESSION.lock(), &mut Kernel { host })
}

struct Kernel<'a> {
    host: &'a mut dyn HostIO,
}

impl SessionComputer for Kernel<'_> {
    fn send(&mut self, link: u32, kind: FrameKind, frame: &[u8]) -> bool {
        self.host.host_link_send(link, kind as u32, frame)
    }

    fn close_link(&mut self, link: u32, reason: &str) {
        self.host.host_link_close(link, reason);
    }

    fn accept(&mut self, to: Endpoint, from: Endpoint) -> Result<usize, Errno> {
        crate::net_stream::queue_client(to, from)
    }

    fn deliver(&mut self, datagram: &Datagram, cast: Cast) -> bool {
        crate::syscalls::deliver_outside_udp(datagram, cast)
    }

    fn udp_bound(&mut self) -> Vec<Endpoint> {
        crate::ports::udp_bound()
    }

    fn now_ns(&mut self) -> i64 {
        crate::wait_park::now_ns(self.host).unwrap_or(0)
    }
}

/// Do what the session has due. Returns whether there was anything.
pub fn settle(host: &mut dyn HostIO) -> bool {
    if !crate::outside_pipes::take_session_due() {
        return false;
    }
    let tcp: Vec<Endpoint> = crate::ports::listening().map(|(_, endpoint)| endpoint).collect();
    with_computer(host, |session, computer| session.settle(&tcp, computer));
    true
}

pub fn next_deadline() -> Option<i64> {
    with(|session| session.next_deadline())
}

pub fn expire(host: &mut dyn HostIO, now: i64) {
    if next_deadline().is_some_and(|deadline| deadline <= now) {
        with_computer(host, |session, computer| session.expire(now, computer));
    }
}

/// The session's names as `hosts` lines, for `/run/kandelo/hosts-connected`.
pub fn hosts() -> String {
    let mut lines: Vec<String> = with(|session| {
        let names = session.names();
        names.map(|(name, [a, b, c, d])| format!("{a}.{b}.{c}.{d}\t{name}\n")).collect()
    });
    lines.sort();
    lines.concat()
}
