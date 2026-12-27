//! HTTP requests from the host to a server in the machine, or in another one of
//! its session: a page's requests that a service worker passes on, or an
//! embedder's.
//!
//! The kernel is the server's client. It puts a connection in the accept queue
//! of a listening socket, or makes one to the other machine
//! ([`crate::session`]), writes the request, and reads the response as the
//! server sends it ([`kandelo_net::http`]). The host hands over the request in
//! pieces and takes the response in pieces, so the kernel never holds more of
//! either than a pipe does. Layouts: [`wasm_posix_shared::host_request_wire`].
//!
//! The kernel raises a [`KIND_HOST_REQUEST`] notice when the server has taken
//! or sent something, so the host has nothing to poll. The host only measures
//! how long a request takes, and closes one that takes too long.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use kandelo_net::http::{self, Response, ResponseHead};
use wasm_posix_shared::Errno;
use wasm_posix_shared::device_notice_wire::KIND_HOST_REQUEST;
use wasm_posix_shared::host_request_wire as wire;

use crate::outside_pipes;
use crate::process::HostIO;
use crate::process_table::ProcessTable;
use crate::session::{self, wire::Endpoint};

/// Requests that have a connection at one time. Each holds two pipes.
const MAX_CONNECTED: usize = 16;
/// Requests that wait for one of those to end.
const MAX_WAITING: usize = 128;
/// The memory for pipes and file data that allows one more connection.
const IO_BYTES_PER_CONNECTION: usize = 1024 * 1024;

#[derive(Clone, Copy)]
enum Connection {
    /// To a server in this machine, by its pipes.
    Here {
        /// Carries the request to the server.
        outgoing: usize,
        /// Carries the response.
        incoming: usize,
        token: u32,
    },
    /// To a member of the session, by its number there.
    Member(i32),
}

struct Request {
    /// The member that the server is on, or 0.0.0.0 for this machine.
    address: [u8; 4],
    port: u16,
    /// The host's description, until all of it is there.
    description: Vec<u8>,
    description_len: usize,
    body_len: u64,
    /// The request's head, and how much of it the server's pipe has taken.
    head: Vec<u8>,
    sent: usize,
    /// A server that ends a connection without an answer is asked once more,
    /// if asking twice does no harm.
    may_retry: bool,
    to_head: bool,
    connection: Option<Connection>,
    response: Response,
    /// The response's description, until the host has all of it.
    described: Option<Vec<u8>>,
    failed: Option<Errno>,
}

static REQUESTS: spin::Mutex<HostRequests> = spin::Mutex::new(HostRequests::new());

pub fn with<R>(f: impl FnOnce(&mut HostRequests) -> R) -> R {
    f(&mut REQUESTS.lock())
}

/// The changes that a request to this machine waits for.
fn changes(outgoing: usize, incoming: usize) -> [(usize, u8); 2] {
    [(outgoing, crate::wakeup::WAKE_WRITABLE), (incoming, crate::wakeup::WAKE_READABLE)]
}

fn pipes() -> &'static mut crate::pipe::PipeTable {
    // SAFETY: the kernel is entered by one caller at a time.
    unsafe { crate::pipe::global_pipe_table() }
}

pub struct HostRequests {
    last_id: u32,
    /// In the order they came.
    requests: BTreeMap<u32, Request>,
}

impl HostRequests {
    const fn new() -> Self {
        Self { last_id: 0, requests: BTreeMap::new() }
    }

    /// Take on a request to the server on `port`, which the host describes
    /// with the next `description_len` bytes it writes, and `body_len` bytes
    /// of body behind those.
    pub fn start(
        &mut self,
        (address, port): ([u8; 4], u16),
        description_len: usize,
        body_len: u64,
    ) -> Result<u32, Errno> {
        if self.requests.len() >= MAX_CONNECTED + MAX_WAITING {
            return Err(Errno::ENOBUFS);
        }
        if description_len == 0 {
            return Err(Errno::EINVAL);
        }
        if description_len > wire::MAX_DESCRIPTION {
            return Err(Errno::E2BIG);
        }
        self.last_id = self.last_id % i32::MAX as u32 + 1;
        self.requests.insert(
            self.last_id,
            Request {
                address,
                port,
                description: Vec::new(),
                description_len,
                body_len,
                head: Vec::new(),
                sent: 0,
                may_retry: false,
                to_head: false,
                connection: None,
                response: Response::new(false),
                described: None,
                failed: None,
            },
        );
        Ok(self.last_id)
    }

    /// Take the next bytes of the request. Returns how many; after fewer than
    /// `data` has, a notice says when to go on.
    pub fn write(
        &mut self,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        id: u32,
        data: &[u8],
    ) -> Result<usize, Errno> {
        let may_connect = self.may_connect(id);
        let request = self.requests.get_mut(&id).ok_or(Errno::EBADF)?;
        if request.failed.is_some() || request.response.done() {
            // The host learns more from `read`.
            return Ok(data.len());
        }
        let missing = request.description_len - request.description.len();
        if missing != 0 {
            let taken = missing.min(data.len());
            request.description.try_reserve(taken).map_err(|_| Errno::ENOMEM)?;
            request.description.extend_from_slice(&data[..taken]);
            if taken == missing {
                let described = request.describe();
                request.fail_on(described);
            }
            return Ok(taken);
        }
        let connected = request.connect(table, host, id, may_connect);
        request.fail_on(connected);
        if request.sent < request.head.len() {
            return Ok(0);
        }
        request.send(data)
    }

    /// Give the host the next bytes of the response: its description, then its
    /// body. 0 is the end of it, and `EAGAIN` asks to wait for a notice.
    pub fn read(
        &mut self,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        id: u32,
        out: &mut [u8],
    ) -> Result<usize, Errno> {
        let may_connect = self.may_connect(id);
        let request = self.requests.get_mut(&id).ok_or(Errno::EBADF)?;
        let connected = request.connect(table, host, id, may_connect);
        request.fail_on(connected);
        loop {
            if let Some(error) = request.failed {
                return Err(error);
            }
            let given = request.give(out);
            if given != 0 || request.response.done() {
                return Ok(given);
            }
            let received = request.receive(host, out, id);
            if received == Err(Errno::EAGAIN) {
                return Err(Errno::EAGAIN);
            }
            request.fail_on(received);
        }
    }

    /// End a request, whether or not the response is complete.
    pub fn close(&mut self, host: &mut dyn HostIO, id: u32) -> Result<(), Errno> {
        let next = self.requests.keys().nth(max_connected()).copied();
        let mut request = self.requests.remove(&id).ok_or(Errno::EBADF)?;
        request.disconnect(host);
        if let Some(next) = next {
            crate::device_notice::push_once(KIND_HOST_REQUEST, next);
        }
        Ok(())
    }

    fn may_connect(&self, id: u32) -> bool {
        self.requests.keys().take(max_connected()).any(|&other| other == id)
    }
}

fn max_connected() -> usize {
    (crate::io_buffer::IO_MEMORY.usage().1 / IO_BYTES_PER_CONNECTION).clamp(1, MAX_CONNECTED)
}

impl Request {
    fn fail_on<T>(&mut self, result: Result<T, Errno>) {
        if let Err(error) = result {
            self.failed = Some(error);
        }
    }

    /// Write the head that the host's description asks for.
    fn describe(&mut self) -> Result<(), Errno> {
        let description = core::mem::take(&mut self.description);
        let mut parts = description.split(|&byte| byte == 0);
        let mut part = || parts.next().ok_or(Errno::EINVAL);
        let (method, target) = (part()?, part()?);
        let mut headers = Vec::new();
        loop {
            let name = part()?;
            if name.is_empty() {
                break;
            }
            headers.push((name, part()?));
        }
        if parts.next().is_some() {
            return Err(Errno::EINVAL);
        }
        http::write_request_head(&mut self.head, method, target, &headers, self.body_len)
            .map_err(|_| Errno::EINVAL)?;
        self.to_head = method == b"HEAD";
        self.may_retry = self.body_len == 0 && (self.to_head || method == b"GET");
        self.response = Response::new(self.to_head);
        // `description_len` bytes have come; none are missing any more.
        self.description_len = 0;
        Ok(())
    }

    /// Connect once the request's turn has come, and send its head.
    fn connect(
        &mut self,
        table: &mut ProcessTable,
        host: &mut dyn HostIO,
        id: u32,
        may_connect: bool,
    ) -> Result<(), Errno> {
        if self.failed.is_some() || self.head.is_empty() {
            return Ok(());
        }
        if self.connection.is_none() {
            if !may_connect || self.response.done() {
                return Ok(());
            }
            self.connection = Some(if self.address == [0; 4] {
                self.connect_here(table, id)?
            } else {
                let handle = crate::socket::allocate_host_net_handle()?;
                let to = Endpoint { address: self.address, port: self.port };
                session::with_machine(host, None, |session, machine| {
                    session.connect(handle, to, None, Some(id), machine)
                })?;
                Connection::Member(handle)
            });
        }
        if self.sent < self.head.len() {
            let head = core::mem::take(&mut self.head);
            let sent = self.send(&head[self.sent..]);
            self.head = head;
            self.sent += sent?;
        }
        Ok(())
    }

    fn connect_here(&self, table: &mut ProcessTable, id: u32) -> Result<Connection, Errno> {
        let (pid, fd) = table.pick_tcp_listener_target(self.port, 0)?.ok_or(Errno::ECONNREFUSED)?;
        // From the ports that clients use, one that no other request has.
        let peer = ([127, 0, 0, 1], 49152 + (id % 16384) as u16);
        let outgoing = table.inject_connection(pid, fd, peer, [127, 0, 0, 1])?;
        let incoming = outgoing + 1;
        let token = pipes().get(outgoing).map_or(0, |pipe| pipe.tcp_connection_id());
        outside_pipes::watch(changes(outgoing, incoming), outside_pipes::Owner::Request(id));
        Ok(Connection::Here { outgoing, incoming, token })
    }

    fn send(&mut self, data: &[u8]) -> Result<usize, Errno> {
        let outgoing = match self.connection {
            None => return Ok(0),
            Some(Connection::Here { outgoing, .. }) => outgoing,
            Some(Connection::Member(handle)) => {
                return match session::with(|session| session.send(handle, data)) {
                    Err(Errno::EAGAIN) => Ok(0),
                    // The server reads no more. It may still answer.
                    Err(Errno::EPIPE) => Ok(data.len()),
                    sent => sent,
                };
            }
        };
        let pipe = pipes().get_mut(outgoing).ok_or(Errno::EIO)?;
        if !pipe.is_read_end_open() {
            // The server reads no more. It may still answer.
            return Ok(data.len());
        }
        pipe.try_write(data)
    }

    /// Read what the server has sent. `buffer` is only room to work in.
    fn receive(&mut self, host: &mut dyn HostIO, buffer: &mut [u8], id: u32) -> Result<(), Errno> {
        let (count, reset) = match self.connection.ok_or(Errno::EAGAIN)? {
            Connection::Here { incoming, .. } => {
                let pipe = pipes().get_mut(incoming).ok_or(Errno::EIO)?;
                let count = pipe.recv_plain(buffer, false).bytes_read;
                if count == 0 && !pipe.read_end_has_eof() {
                    return Err(Errno::EAGAIN);
                }
                (count, pipe.was_reset_by_owner())
            }
            Connection::Member(handle) => {
                match session::with(|session| session.receive(handle, buffer, false)) {
                    Err(Errno::ECONNRESET) => (0, true),
                    received => (received?, false),
                }
            }
        };
        if count != 0 {
            return self.response.read(&buffer[..count]).map_err(|_| Errno::EPROTO);
        }
        if core::mem::take(&mut self.may_retry) && !self.response.has_begun() {
            self.disconnect(host);
            self.sent = 0;
            crate::device_notice::push_once(KIND_HOST_REQUEST, id);
            return Err(Errno::EAGAIN);
        }
        if reset {
            return Err(Errno::ECONNRESET);
        }
        self.response.end().map_err(|_| Errno::EPROTO)
    }

    /// Move as much of the response as there is and as fits to `out`.
    fn give(&mut self, out: &mut [u8]) -> usize {
        if self.described.is_none() {
            let Some(head) = &self.response.head else { return 0 };
            self.described = Some(describe(head));
        }
        let mut given = 0;
        for from in [self.described.as_mut().unwrap(), &mut self.response.body] {
            let count = from.len().min(out.len() - given);
            out[given..][..count].copy_from_slice(&from[..count]);
            from.drain(..count);
            given += count;
        }
        given
    }

    fn disconnect(&mut self, host: &mut dyn HostIO) {
        let (outgoing, incoming, token) = match self.connection.take() {
            None => return,
            Some(Connection::Here { outgoing, incoming, token }) => (outgoing, incoming, token),
            Some(Connection::Member(handle)) => {
                let reset = !self.response.done();
                return session::with_machine(host, None, |session, machine| {
                    session.close(handle, reset, machine);
                });
            }
        };
        outside_pipes::unwatch(changes(outgoing, incoming));
        let pipes = pipes();
        if !self.response.done() {
            let _ = pipes.reset_tcp_connection(outgoing, incoming, token);
            // SAFETY: the kernel is entered by one caller at a time.
            unsafe { crate::socket::shared_listener_backlog_table() }
                .cancel_injected_connection(pipes, outgoing, incoming, token);
        }
        if let Some(pipe) = pipes.get_mut(incoming) {
            pipe.close_read_end();
        }
        pipes.free_if_closed(incoming);
        if let Some(pipe) = pipes.get_mut(outgoing) {
            pipe.close_write_end();
        }
        pipes.free_if_closed(outgoing);
    }
}

/// A response's head as the host reads it. A field that comes more than once
/// is one list, except for cookies, whose values may have commas.
fn describe(head: &ResponseHead) -> Vec<u8> {
    let mut fields: Vec<(&str, Vec<u8>)> = Vec::new();
    for header in &head.headers {
        // The body is without its chunks here.
        if header.is("transfer-encoding") {
            continue;
        }
        match fields.iter_mut().find(|(name, _)| header.is(name)) {
            Some((_, value)) if header.is("content-length") => *value = header.value.clone(),
            Some((name, value)) => {
                let cookie = name.eq_ignore_ascii_case("set-cookie");
                value.extend_from_slice(if cookie { b"\n" } else { b", " });
                value.extend_from_slice(&header.value);
            }
            None => fields.push((&header.name, header.value.clone())),
        }
    }
    let mut out = alloc::vec![0; wire::FIELDS_OFFSET];
    for (name, value) in fields {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(&value);
        out.push(0);
    }
    let length = (out.len() - wire::FIELDS_OFFSET) as u32;
    out[wire::STATUS_OFFSET..][..4].copy_from_slice(&u32::from(head.status).to_le_bytes());
    out[wire::FIELDS_LENGTH_OFFSET..][..4].copy_from_slice(&length.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::test_host::NoopHost;
    use wasm_posix_shared::socket::{AF_INET, SOCK_NONBLOCK, SOCK_STREAM};
    use crate::syscalls::{sys_accept, sys_bind, sys_close, sys_listen, sys_read, sys_setsockopt_linger, sys_socket, sys_write};

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Machine {
        table: ProcessTable,
        server: u32,
        listener: i32,
        requests: HostRequests,
        _alone: std::sync::MutexGuard<'static, ()>,
    }

    impl Machine {
        fn new(port: u16) -> Self {
            let alone = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
            let mut table = ProcessTable::new();
            let server = table.create_process().unwrap();
            let process = table.get_mut(server).unwrap();
            let listener = sys_socket(process, &mut NoopHost, AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0).unwrap();
            let mut address = [0; 16];
            address[0] = 2;
            address[2..4].copy_from_slice(&port.to_be_bytes());
            sys_bind(process, &mut NoopHost, listener, &address).unwrap();
            let _ = sys_listen(process, &mut NoopHost, listener, 128);
            crate::device_notice::take(usize::MAX);
            Self { table, server, listener, requests: HostRequests::new(), _alone: alone }
        }

        fn start(&mut self, port: u16, method: &str, body: u64) -> u32 {
            let description = alloc::format!("{method}\0/\0Host\0h\0");
            let id = self.requests.start(([0; 4], port), description.len(), body).unwrap();
            let taken = self.requests.write(&mut self.table, &mut NoopHost, id, description.as_bytes());
            assert_eq!(taken, Ok(description.len()));
            id
        }

        fn read(&mut self, id: u32) -> Result<Vec<u8>, Errno> {
            let mut out = [0; 4096];
            self.requests.read(&mut self.table, &mut NoopHost, id, &mut out).map(|count| out[..count].to_vec())
        }

        fn serve<R>(&mut self, f: impl FnOnce(&mut crate::process::Process) -> R) -> R {
            f(self.table.get_mut(self.server).unwrap())
        }

        fn accept(&mut self) -> Result<i32, Errno> {
            let listener = self.listener;
            self.serve(|process| sys_accept(process, &mut NoopHost, listener))
        }

        fn take(&mut self, fd: i32) -> Vec<u8> {
            let mut got = std::vec![0; 1 << 17];
            let count = self.serve(|process| sys_read(process, &mut NoopHost, fd, &mut got)).unwrap();
            got.truncate(count);
            got
        }

        fn answer(&mut self, fd: i32, text: &str) {
            let sent = self.serve(|process| sys_write(process, &mut NoopHost, fd, text.as_bytes()));
            assert_eq!(sent, Ok(text.len()));
        }

        fn hang_up(&mut self, fd: i32) {
            self.serve(|process| sys_close(process, &mut NoopHost, fd)).unwrap();
        }
    }

    fn noticed() -> Vec<u32> {
        let notices = crate::device_notice::take(usize::MAX);
        assert!(notices.iter().all(|notice| notice.kind == KIND_HOST_REQUEST));
        notices.iter().map(|notice| notice.id).collect()
    }

    #[test]
    fn a_response_arrives_as_the_server_sends_it() {
        let mut machine = Machine::new(8101);
        let id = machine.start(8101, "GET", 0);
        assert_eq!(machine.read(id), Err(Errno::EAGAIN));
        let fd = machine.accept().unwrap();
        assert_eq!(machine.take(fd), b"GET / HTTP/1.1\r\nHost: h\r\nConnection: close\r\n\r\n");
        assert_eq!(noticed(), [id]);
        machine.answer(fd, "HTTP/1.1 200 OK\r\nSet-Cookie: a\r\nVary: b\r\nset-cookie: c\r\nvary: d\r\n");
        assert_eq!(noticed(), [id]);
        assert_eq!(machine.read(id), Err(Errno::EAGAIN));
        machine.answer(fd, "Transfer-Encoding: chunked\r\n\r\n2\r\nhe");
        machine.answer(fd, "\r\n");
        assert_eq!(noticed(), [id]);
        let fields = b"Set-Cookie\0a\nc\0Vary\0b, d\0";
        let mut described = std::vec![200, 0, 0, 0, fields.len() as u8, 0, 0, 0];
        described.extend_from_slice(fields);
        described.extend_from_slice(b"he");
        assert_eq!(machine.read(id).unwrap(), described);
        machine.answer(fd, "3\r\nllo\r\n0\r\n\r\n");
        assert_eq!(machine.read(id).unwrap(), b"llo");
        assert_eq!(machine.read(id).unwrap(), b"");
        machine.requests.close(&mut NoopHost, id).unwrap();
        assert_eq!(machine.take(fd), b"");
        assert_eq!(machine.requests.close(&mut NoopHost, id), Err(Errno::EBADF));
    }

    #[test]
    fn a_slow_server_holds_the_body_back() {
        let mut machine = Machine::new(8102);
        let body = std::vec![7; 200_000];
        let id = machine.start(8102, "POST", body.len() as u64);
        let mut given = machine.requests.write(&mut machine.table, &mut NoopHost, id, &body).unwrap();
        assert!(given > 0 && given < 65536);
        assert_eq!(machine.requests.write(&mut machine.table, &mut NoopHost, id, &body[given..]), Ok(0));
        let fd = machine.accept().unwrap();
        noticed();
        let mut arrived = machine.take(fd);
        assert_eq!(noticed(), [id]);
        while given < body.len() {
            given += machine.requests.write(&mut machine.table, &mut NoopHost, id, &body[given..]).unwrap();
            arrived.extend(machine.take(fd));
        }
        let head = b"POST / HTTP/1.1\r\nHost: h\r\nContent-Length: 200000\r\nConnection: close\r\n\r\n";
        assert_eq!(&arrived[..head.len()], head);
        assert_eq!(arrived[head.len()..], body);
        machine.requests.close(&mut NoopHost, id).unwrap();
        // The answer never came, so the server sees that the client is gone.
        let read = machine.serve(|process| sys_read(process, &mut NoopHost, fd, &mut [0]));
        assert_eq!(read, Err(Errno::ECONNRESET));
    }

    #[test]
    fn a_server_that_says_nothing_is_asked_once_more() {
        let mut machine = Machine::new(8103);
        for (method, tries) in [("GET", 2), ("POST", 1)] {
            let id = machine.start(8103, method, 0);
            for attempt in 1..=tries {
                assert_eq!(machine.read(id), Err(Errno::EAGAIN));
                let fd = machine.accept().unwrap();
                machine.take(fd);
                machine.hang_up(fd);
                noticed();
                if attempt < tries {
                    assert_eq!(machine.read(id), Err(Errno::EAGAIN));
                    assert_eq!(noticed(), [id]);
                }
            }
            assert_eq!(machine.read(id), Err(Errno::EPROTO), "{method}");
            machine.requests.close(&mut NoopHost, id).unwrap();
        }
    }

    #[test]
    fn a_server_that_resets_the_connection_takes_its_answer_back() {
        let mut machine = Machine::new(8107);
        let id = machine.start(8107, "POST", 0);
        assert_eq!(machine.read(id), Err(Errno::EAGAIN));
        let fd = machine.accept().unwrap();
        machine.answer(fd, "HTTP/1.0 200 OK\r\n\r\nhalf");
        machine.serve(|process| sys_setsockopt_linger(process, fd, 1, 0)).unwrap();
        machine.hang_up(fd);
        // Without the reset, the end of the connection would end the answer.
        assert_eq!(machine.read(id), Err(Errno::ECONNRESET));
        machine.requests.close(&mut NoopHost, id).unwrap();

        // A close that has to wait for the client is not possible here.
        let listener = machine.listener;
        machine.serve(|process| sys_setsockopt_linger(process, listener, 1, 5)).unwrap();
        let id = machine.start(8107, "GET", 0);
        assert_eq!(machine.read(id), Err(Errno::EOPNOTSUPP));
        assert_eq!(machine.accept(), Err(Errno::EAGAIN));
        machine.requests.close(&mut NoopHost, id).unwrap();
    }

    #[test]
    fn requests_beyond_the_limit_wait_for_their_turn() {
        let mut machine = Machine::new(8104);
        let limit = max_connected() as u32;
        let ids: Vec<u32> = (0..limit + 2).map(|_| machine.start(8104, "GET", 0)).collect();
        for &id in &ids {
            assert_eq!(machine.read(id), Err(Errno::EAGAIN));
        }
        for _ in 0..limit {
            let fd = machine.accept().unwrap();
            machine.hang_up(fd);
        }
        assert_eq!(machine.accept(), Err(Errno::EAGAIN));
        noticed();
        machine.requests.close(&mut NoopHost, ids[0]).unwrap();
        assert_eq!(noticed(), [ids[limit as usize]]);
        assert_eq!(machine.read(ids[limit as usize]), Err(Errno::EAGAIN));
        assert!(machine.accept().is_ok());
        assert_eq!(machine.accept(), Err(Errno::EAGAIN));
        for &id in &ids[1..] {
            machine.requests.close(&mut NoopHost, id).unwrap();
        }
        for _ in 0..MAX_CONNECTED + MAX_WAITING {
            machine.requests.start(([0; 4], 8104), 1, 0).unwrap();
        }
        assert_eq!(machine.requests.start(([0; 4], 8104), 1, 0), Err(Errno::ENOBUFS));
    }

    #[test]
    fn a_request_that_cannot_be_sent_says_why() {
        let mut machine = Machine::new(8105);
        let id = machine.start(8106, "GET", 0);
        assert_eq!(machine.read(id), Err(Errno::ECONNREFUSED));
        machine.requests.close(&mut NoopHost, id).unwrap();
        let id = machine.start(8105, "GE T", 0);
        assert_eq!(machine.read(id), Err(Errno::EINVAL));
        machine.requests.close(&mut NoopHost, id).unwrap();
        assert_eq!(machine.requests.start(([0; 4], 8105), 0, 0), Err(Errno::EINVAL));
        assert_eq!(machine.requests.start(([0; 4], 8105), wire::MAX_DESCRIPTION + 1, 0), Err(Errno::E2BIG));
    }
}
