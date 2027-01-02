//! The TCP ports on which this computer's programs listen, as the host knows
//! them.
//!
//! The listening sockets themselves are the only record. Whenever one begins
//! or ends to listen, the kernel compares them with what it last told the
//! host, which opens or closes its ports accordingly.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::process::HostIO;
use crate::process_table::ProcessTable;

static CHANGED: AtomicBool = AtomicBool::new(false);

/// From where a port is to be reached on the host system, if the host opens ports
/// for programs at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Reach {
    /// From nowhere: it is not open on the host system.
    Closed = 0,
    /// From the host system itself. A server on a computer's loopback address
    /// did not ask for more.
    Loopback = 1,
    /// From the networks of the host system, too.
    Networks = 2,
}

/// A port on which programs listen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    pub reach: Reach,
    /// One of the programs. None has the socket while it is on its way from
    /// one to another.
    pub pid: Option<u32>,
}

static TOLD: spin::Mutex<BTreeMap<u16, Port>> = spin::Mutex::new(BTreeMap::new());

/// A socket began or ended to listen, or the computer's addresses changed.
pub fn mark() {
    if !CHANGED.swap(true, Ordering::Relaxed) {
        crate::wakeup::push_device_notice();
    }
    crate::outside_pipes::mark_session();
}

pub fn is_due() -> bool {
    CHANGED.load(Ordering::Relaxed)
}

/// Tell the host what is new.
pub fn settle(table: &ProcessTable, host: &mut dyn HostIO) {
    for (port, news) in news(table) {
        host.host_net_port(port, news);
    }
}

/// What is new of each port: `None` if nobody listens on it any more.
fn news(table: &ProcessTable) -> Vec<(u16, Option<Port>)> {
    let mut news = Vec::new();
    if !CHANGED.swap(false, Ordering::Relaxed) {
        return news;
    }
    let session = crate::session::with(|session| session.address());
    let mut now: BTreeMap<u16, Port> = BTreeMap::new();
    for (socket, listener) in crate::ports::listening() {
        // A session has ports of its own. On the host system's, its computers
        // would compete, and whoever can reach that could connect.
        let of_session = session.is_some_and(|own| [[0; 4], own].contains(&listener.address));
        let reach = match listener.address {
            _ if of_session => Reach::Closed,
            [127, ..] => Reach::Loopback,
            _ => Reach::Networks,
        };
        let port = now.entry(listener.port)
            .or_insert_with(|| Port { reach, pid: table.process_with_socket(socket) });
        // WHY the narrowest: a connection to the host system's port goes to any
        // server on that port here, also to one on the loopback address.
        if port.reach == Reach::Closed || (Reach::Loopback..port.reach).contains(&reach) {
            port.reach = reach;
        }
    }
    let mut told = TOLD.lock();
    news.extend(told.keys().filter(|port| !now.contains_key(port)).map(|&port| (port, None)));
    let known = |port: &u16, reach: Reach| told.get(port).is_some_and(|told| told.reach == reach);
    news.extend(now.iter().filter(|(port, now)| !known(port, now.reach)).map(|(&port, &now)| (port, Some(now))));
    *told = now;
    news
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscalls::{sys_bind, sys_close, sys_listen, sys_setsockopt, sys_socket};
    use wasm_posix_shared::socket::{AF_INET, AF_INET6, IPPROTO_IPV6, IPV6_V6ONLY, SOCK_STREAM};

    #[test]
    fn the_host_hears_of_each_port_once() {
        let mut host = crate::process::test_host::GuestMemoryHost::new(0, 0x1000);
        host.network_interface = crate::netif::InterfaceConfig::validated([10, 88, 0, 2], [255, 255, 255, 0]);
        let mut table = ProcessTable::new();
        let parent = table.create_process().unwrap();
        let mut listen = |table: &mut ProcessTable, domain: u32, port: u16, only6: bool, host_part: [u8; 4]| {
            let process = table.get_mut(parent).unwrap();
            let fd = sys_socket(process, &mut host, domain, SOCK_STREAM, 0).unwrap();
            let mut address = [0; 28];
            address[0] = domain as u8;
            address[2..4].copy_from_slice(&port.to_be_bytes());
            address[4..8].copy_from_slice(&host_part);
            if domain == AF_INET6 {
                sys_setsockopt(process, fd, IPPROTO_IPV6, IPV6_V6ONLY, u32::from(only6)).unwrap();
            }
            sys_bind(process, &mut host, fd, &address[..if domain == AF_INET { 16 } else { 28 }]).unwrap();
            sys_listen(process, &mut host, fd, 1).unwrap();
            fd
        };
        let first = listen(&mut table, AF_INET, 21000, false, [0; 4]);
        listen(&mut table, AF_INET6, 21001, false, [0; 4]);
        listen(&mut table, AF_INET6, 21002, true, [0; 4]);
        let local = listen(&mut table, AF_INET, 21003, false, [127, 0, 0, 1]);

        let open = Some(Port { reach: Reach::Networks, pid: Some(parent) });
        let to_loopback = Some(Port { reach: Reach::Loopback, pid: Some(parent) });
        assert_eq!(news(&table), [(21000, open), (21001, open), (21003, to_loopback)]);
        // Another server on the port must not let networks reach the first one.
        let own = listen(&mut table, AF_INET, 21003, false, [10, 88, 0, 2]);
        assert_eq!(news(&table), []);
        sys_close(table.get_mut(parent).unwrap(), &mut crate::process::test_host::NoopHost, own).unwrap();
        sys_close(table.get_mut(parent).unwrap(), &mut crate::process::test_host::NoopHost, local).unwrap();
        mark();
        assert_eq!(news(&table), [(21003, None)]);
        // A child that shares the socket keeps the port.
        let child = table.fork_process_for_caller(parent, parent).unwrap();
        let mut closer = crate::process::test_host::NoopHost;
        sys_close(table.get_mut(parent).unwrap(), &mut closer, first).unwrap();
        mark();
        assert_eq!(news(&table), []);
        table.remove_process(child).unwrap();
        assert_eq!(news(&table), [(21000, None)]);
        table.remove_process(parent).unwrap();
        assert_eq!(news(&table), [(21001, None)]);
        assert_eq!(news(&table), []);
    }
}
