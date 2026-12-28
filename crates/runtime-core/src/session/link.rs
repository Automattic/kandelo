//! This machine's session, and what it needs of the kernel.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use wasm_posix_shared::Errno;

use super::wire::{Datagram, Endpoint};
use super::{Cast, FrameKind, Machine, Session};
use crate::process::HostIO;
use crate::process_table::ProcessTable;

static SESSION: spin::Mutex<Session> = spin::Mutex::new(Session::new());

/// Look at the session, or do what needs neither its links nor the processes.
pub fn with<R>(f: impl FnOnce(&mut Session) -> R) -> R {
    f(&mut SESSION.lock())
}

/// Do something that may send or deliver. `table` is needed only where a
/// connection arrives; a system call, which holds its process, has none.
pub fn with_machine<R>(
    host: &mut dyn HostIO,
    table: Option<&mut ProcessTable>,
    f: impl FnOnce(&mut Session, &mut dyn Machine) -> R,
) -> R {
    f(&mut SESSION.lock(), &mut Kernel { host, table })
}

struct Kernel<'a> {
    host: &'a mut dyn HostIO,
    table: Option<&'a mut ProcessTable>,
}

impl Machine for Kernel<'_> {
    fn send(&mut self, link: u32, kind: FrameKind, frame: &[u8]) -> bool {
        self.host.host_link_send(link, kind as u32, frame)
    }

    fn close_link(&mut self, link: u32, reason: &str) {
        self.host.host_link_close(link, reason);
    }

    fn accept(&mut self, to: Endpoint, from: Endpoint) -> Result<usize, Errno> {
        let table = self.table.as_mut().ok_or(Errno::EIO)?;
        let (pid, fd) = table.pick_tcp_listener_target(to.port, 0)?.ok_or(Errno::ECONNREFUSED)?;
        table.inject_connection(pid, fd, (from.address, from.port), to.address)
    }

    fn deliver(&mut self, datagram: &Datagram, cast: Cast) -> bool {
        crate::syscalls::deliver_session_udp(datagram, cast)
    }

    fn udp_bound(&mut self) -> Vec<Endpoint> {
        crate::socket::udp_bound()
    }

    fn now_ns(&mut self) -> i64 {
        crate::wait_park::now_ns(self.host).unwrap_or(0)
    }
}

/// Do what the session has due. Returns whether there was anything.
pub fn settle(table: &mut ProcessTable, host: &mut dyn HostIO) -> bool {
    if !crate::outside_pipes::take_session_due() {
        return false;
    }
    let tcp: Vec<Endpoint> = table.tcp_listening().into_iter().map(|(_, endpoint)| endpoint).collect();
    with_machine(host, Some(table), |session, machine| session.settle(&tcp, machine));
    true
}

pub fn next_deadline() -> Option<i64> {
    with(|session| session.next_deadline())
}

pub fn expire(host: &mut dyn HostIO, now: i64) {
    if next_deadline().is_some_and(|deadline| deadline <= now) {
        with_machine(host, None, |session, machine| session.expire(now, machine));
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
