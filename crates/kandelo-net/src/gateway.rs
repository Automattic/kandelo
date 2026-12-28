//! The far end of a guest's internet connections.
//!
//! Each connection is one HTTP server connection as the program sees it, on
//! port 443 inside TLS. The gateway collects a request, has its host fetch it,
//! and writes the answer as it arrives. It answers one request at a time; the
//! bytes of the next ones wait.
use alloc::{
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec::Vec,
};
use wasm_posix_shared::{Errno, net_readiness as facts};

use crate::http::{
    BodyLength, Chunks, Framing, Header, LAST_CHUNK, RequestHead, last, request_head, write_chunk,
    write_response_head,
};
use crate::certificate;
use crate::proxy::{self, Config, Said};
use crate::tls::{Authority, Random, Server};

/// A response stops being read from the web at this many unread bytes, and
/// goes on at half as many, so a slow program holds back a large download
/// instead of keeping all of it here.
const ENOUGH: usize = 128 * 1024;

/// The largest request body that a compressed one may unfold to.
const MAX_UNPACKED: usize = 64 * 1024 * 1024;

/// A web request for the host to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    /// Send it through the configured CORS proxy.
    pub proxied: bool,
    /// Keep it out of the browser's HTTP cache.
    ///
    /// WORKAROUND, part of `Config::range_alias`: the cache may shrink
    /// `Range` on the wire to the bytes it has not stored, but it cannot
    /// shrink the alias to match. The proxy then answers the alias's range
    /// and the cache joins a body shorter than its `Content-Range`. In
    /// Chromium this also skips the CORS preflight cache, so every aliased
    /// request pays a preflight (documented technical debt). Remove this with
    /// the alias.
    pub uncached: bool,
    pub method: String,
    pub url: String,
    pub headers: Vec<Header>,
    pub body: Option<Vec<u8>>,
}

/// What the gateway needs done. None of these may call back into the gateway
/// before it returns.
pub trait Host {
    /// Starts a request. The host then reports `response` or `failed`.
    fn fetch(&mut self, id: u32, request: Fetch);
    /// Asks for the next piece of a response's body: `body`, `end` or
    /// `failed` follows.
    fn read(&mut self, id: u32);
    /// Nothing more of this request is wanted.
    fn cancel(&mut self, id: u32);
    /// The connection changed in a way that may let a waiting program go on.
    fn changed(&mut self, connection: u32);
    /// Something a person should know.
    fn diagnostic(&mut self, message: &str);
}

/// Who signs the certificates a machine's programs see.
const AUTHORITY: &str = "Kandelo web gateway";

/// A machine's connections to the web.
pub struct Gateway {
    authority: Authority,
    proxy: Option<Config>,
    /// Names that stand for a web address of the embedder's choice.
    aliases: BTreeMap<String, String>,
    /// The most bytes of unanswered requests a connection may hold.
    request_limit: usize,
    connections: BTreeMap<u32, Connection>,
    fetches: BTreeMap<u32, u32>,
    last_fetch: u32,
    said: Said,
}

#[derive(Default)]
struct Connection {
    host: String,
    port: u16,
    /// The program speaks HTTPS. Such a connection ends as a server ends
    /// one: with the reason in an answer if there was none yet, and then
    /// closed.
    tls: Option<Server>,
    /// Requests, without their TLS.
    input: Vec<u8>,
    /// Answers that still have to be encrypted.
    plain: Vec<u8>,
    /// The request whose body is still arriving.
    head: Option<RequestHead>,
    chunks: Chunks,
    answer: Option<Answer>,
    output: Output,
    /// The program sends no more requests.
    leaving: bool,
    /// Nothing follows the output, at least until the next request.
    ended: bool,
    /// What reading reports once the output is read.
    error: Option<Errno>,
    /// The program has closed it, but what it sent is still on its way.
    closed: bool,
}

/// The request being answered.
struct Answer {
    fetch: u32,
    url: String,
    http_1_0: bool,
    head_only: bool,
    keeps_alive: bool,
    /// Its `If-Range`, and the request to make instead if that no longer
    /// holds.
    ///
    /// WHY: a proxy whose configuration does not allow `If-Range` cannot carry
    /// it, and dropping it would turn a conditional ranged read into an
    /// unconditional one: after the resource changes, a resuming client would
    /// get a slice of the new version. A server whose If-Range condition is
    /// false ignores `Range` and sends the whole representation (RFC 9110
    /// §13.1.5), so the gateway does: it asks for the range without
    /// `If-Range`, and if the `206` lacks the matching validator, it drops
    /// that answer and asks for everything. A validator it cannot confirm
    /// counts as a mismatch, so doubt costs one more request, never a wrong
    /// slice. The same goes for a `416`.
    if_range: Option<(Vec<u8>, Fetch)>,
    state: AnswerState,
    /// The host is asked for more of the body.
    reading: bool,
}

enum AnswerState {
    Waiting,
    /// Every piece of the body goes on as a chunk.
    Streaming,
    /// The whole body has to be here before its length can be told.
    Collecting { status: u16, reason: Vec<u8>, headers: Vec<Header>, body: Vec<u8> },
}

/// Bytes on their way to the program.
#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    read: usize,
}

impl Output {
    fn unread(&self) -> &[u8] {
        &self.bytes[self.read..]
    }

    /// Room to write, without the bytes already read.
    fn end(&mut self) -> &mut Vec<u8> {
        self.bytes.drain(..self.read);
        self.read = 0;
        &mut self.bytes
    }
}

impl Gateway {
    /// A gateway for one start of a machine, with certificates of its own.
    pub fn new(random: Random) -> Self {
        Self {
            authority: Authority::new(random, AUTHORITY),
            proxy: None,
            aliases: BTreeMap::new(),
            request_limit: 0,
            connections: BTreeMap::new(),
            fetches: BTreeMap::new(),
            last_fetch: 0,
            said: Said::default(),
        }
    }

    /// The certificate that a program has to trust to speak HTTPS, as text.
    pub fn certificate(&self) -> String {
        certificate::pem(self.authority.certificate())
    }

    pub fn configure(
        &mut self,
        proxy: Option<Config>,
        aliases: BTreeMap<String, String>,
        request_limit: usize,
    ) -> Result<(), String> {
        if let Some(proxy) = &proxy {
            proxy.check()?;
        }
        (self.proxy, self.aliases, self.request_limit) = (proxy, aliases, request_limit);
        Ok(())
    }

    /// Opens a connection to a named host.
    pub fn connect(&mut self, connection: u32, host: String, port: u16) -> Result<(), Errno> {
        let tls = match port {
            443 => Some(self.authority.serve(&host).map_err(|_| Errno::EIO)?),
            _ => None,
        };
        self.connections.insert(connection, Connection { host, port, tls, ..Default::default() });
        Ok(())
    }

    /// The program closed a connection. The requests it sent are still made,
    /// as a server would still read them, and only their answers are dropped.
    /// A `reset` stops the requests as well.
    pub fn close(&mut self, connection: u32, reset: bool, host: &mut dyn Host) {
        let Some(open) = self.connections.get_mut(&connection) else { return };
        open.closed = true;
        if reset {
            open.input.clear();
            open.head = None;
        }
        let unanswered = matches!(&open.answer, Some(Answer { state: AnswerState::Waiting, .. }));
        if reset || !unanswered {
            self.abandon(connection, host);
        }
    }

    /// Drops the answer on a closed connection, and goes on to the next
    /// request or forgets the connection.
    fn abandon(&mut self, connection: u32, host: &mut dyn Host) {
        let open = self.connections.get_mut(&connection).expect("open");
        if let Some(answer) = open.answer.take() {
            self.fetches.remove(&answer.fetch);
            host.cancel(answer.fetch);
        }
        let _ = self.answer_next(connection, host);
        if self.connections[&connection].answer.is_none() {
            self.connections.remove(&connection);
        }
    }

    /// Takes bytes from the program.
    pub fn send(
        &mut self,
        connection: u32,
        data: &[u8],
        host: &mut dyn Host,
    ) -> Result<usize, Errno> {
        let limit = self.request_limit;
        let open = self.connections.get_mut(&connection).ok_or(Errno::ENOTCONN)?;
        if open.tls.is_some() && open.ended {
            return Ok(data.len());
        }
        let held = open.input.len() + open.chunks.body.len();
        if data.len() > limit.saturating_sub(held) {
            return Err(Errno::EMSGSIZE);
        }
        open.input.try_reserve(data.len()).map_err(|_| Errno::ENOBUFS)?;
        let Some(tls) = &mut open.tls else {
            open.input.extend_from_slice(data);
            self.answer_next(connection, host)?;
            return Ok(data.len());
        };
        let unread = open.output.unread().len();
        match tls.read(data, &mut open.input, open.output.end()) {
            Ok(ended) => open.leaving |= ended,
            // It does not speak TLS, which an alert tells it.
            Err(_) => {
                open.ended = true;
                if let Some(answer) = open.answer.take() {
                    self.fetches.remove(&answer.fetch);
                    host.cancel(answer.fetch);
                }
            }
        }
        if open.ended || open.output.unread().len() != unread {
            host.changed(connection);
        }
        self.answer_next(connection, host)?;
        Ok(data.len())
    }

    /// Gives the program up to `room` bytes, or none at the end.
    pub fn receive(
        &mut self,
        connection: u32,
        room: usize,
        peek: bool,
        out: &mut Vec<u8>,
        host: &mut dyn Host,
    ) -> Result<(), Errno> {
        let open = self.connections.get_mut(&connection).ok_or(Errno::ENOTCONN)?;
        let unread = open.output.unread();
        if !unread.is_empty() && room > 0 {
            let taken = room.min(unread.len());
            out.extend_from_slice(&unread[..taken]);
            if !peek {
                open.output.read += taken;
                open.read_on(ENOUGH / 2, host);
            }
            return Ok(());
        }
        match (open.error, open.ended) {
            (Some(error), _) => Err(error),
            (None, true) => Ok(()),
            (None, false) => Err(Errno::EAGAIN),
        }
    }

    /// What can be observed of a connection (`net_readiness`).
    pub fn readiness(&self, connection: u32) -> Result<u32, Errno> {
        let open = self.connections.get(&connection).ok_or(Errno::ENOTCONN)?;
        let receive = match (open.output.unread().is_empty(), open.error, open.ended) {
            (false, ..) => facts::RECV_READY,
            (true, Some(error), _) => facts::with_errno(facts::ERROR, error as u32),
            (true, None, true) => facts::RECV_EOF,
            (true, None, false) => 0,
        };
        Ok(receive | facts::SEND_READY)
    }

    /// The head of a response arrived.
    pub fn response(
        &mut self,
        fetch: u32,
        status: u16,
        reason: &[u8],
        headers: Vec<Header>,
        has_body: bool,
        host: &mut dyn Host,
    ) {
        let Some((connection, open)) = self.answering(fetch) else { return };
        if open.closed {
            return self.abandon(connection, host);
        }
        let answer = open.answer.as_mut().expect("answering");
        if let Some((if_range, whole)) = answer.if_range.take()
            && matches!(status, 206 | 416)
            && !proxy::if_range_matches(&if_range, &headers)
        {
            self.fetches.remove(&fetch);
            host.cancel(fetch);
            let next = self.start(connection, whole, host);
            let open = self.connections.get_mut(&connection).expect("open");
            open.answer.as_mut().expect("answering").fetch = next;
            return;
        }
        if answer.head_only || matches!(status, 204 | 304) {
            let http_1_0 = answer.http_1_0;
            open.write(|out| {
                write_response_head(out, http_1_0, status, reason, &headers, Framing::NoBody)
            });
            if has_body {
                host.cancel(fetch);
            }
            self.finish(connection, host);
        } else if answer.http_1_0 || !has_body {
            answer.state = AnswerState::Collecting {
                status,
                reason: reason.into(),
                headers,
                body: Vec::new(),
            };
            if has_body {
                open.read_on(usize::MAX, host);
            } else {
                self.end(fetch, host);
            }
        } else {
            answer.state = AnswerState::Streaming;
            open.write(|out| {
                write_response_head(out, false, status, reason, &headers, Framing::Chunked)
            });
            open.read_on(ENOUGH, host);
            host.changed(connection);
        }
    }

    /// A piece of a response's body arrived.
    pub fn body(&mut self, fetch: u32, data: &[u8], host: &mut dyn Host) {
        let Some((connection, open)) = self.answering(fetch) else { return };
        let answer = open.answer.as_mut().expect("answering");
        answer.reading = false;
        match &mut answer.state {
            AnswerState::Waiting => {}
            AnswerState::Streaming => {
                if !data.is_empty() {
                    open.write(|out| write_chunk(out, data));
                    host.changed(connection);
                }
                open.read_on(ENOUGH, host);
            }
            AnswerState::Collecting { body, .. } => {
                if body.try_reserve(data.len()).is_err() {
                    host.cancel(fetch);
                    return self.failed(fetch, "the response does not fit in memory", host);
                }
                body.extend_from_slice(data);
                open.read_on(usize::MAX, host);
            }
        }
    }

    /// A response's body is complete.
    pub fn end(&mut self, fetch: u32, host: &mut dyn Host) {
        let Some((connection, open)) = self.answering(fetch) else { return };
        let answer = open.answer.as_mut().expect("answering");
        let http_1_0 = answer.http_1_0;
        match core::mem::replace(&mut answer.state, AnswerState::Waiting) {
            AnswerState::Waiting => return,
            AnswerState::Streaming => open.write(|out| out.extend_from_slice(LAST_CHUNK)),
            AnswerState::Collecting { status, reason, headers, body } => open.write(|out| {
                let framing = Framing::Length(body.len());
                write_response_head(out, http_1_0, status, &reason, &headers, framing);
                out.extend_from_slice(&body);
            }),
        }
        self.finish(connection, host);
    }

    /// A request failed, or its response did partway.
    pub fn failed(&mut self, fetch: u32, reason: &str, host: &mut dyn Host) {
        let Some((connection, open)) = self.answering(fetch) else { return };
        if open.closed {
            return self.abandon(connection, host);
        }
        let answer = open.answer.take().expect("answering");
        self.fetches.remove(&fetch);
        let open = self.connections.get_mut(&connection).expect("open");
        open.fail(&answer, reason);
        host.changed(connection);
        let _ = self.answer_next(connection, host);
    }

    fn answering(&mut self, fetch: u32) -> Option<(u32, &mut Connection)> {
        let connection = *self.fetches.get(&fetch)?;
        Some((connection, self.connections.get_mut(&connection)?))
    }

    fn start(&mut self, connection: u32, request: Fetch, host: &mut dyn Host) -> u32 {
        self.last_fetch = self.last_fetch.wrapping_add(1);
        self.fetches.insert(self.last_fetch, connection);
        host.fetch(self.last_fetch, request);
        self.last_fetch
    }

    /// The answer is written completely.
    fn finish(&mut self, connection: u32, host: &mut dyn Host) {
        let open = self.connections.get_mut(&connection).expect("open");
        let answer = open.answer.take().expect("answering");
        self.fetches.remove(&answer.fetch);
        // A connection without TLS reports the end of every answer. Its next
        // request takes that back.
        if open.tls.is_none() {
            open.ended = true;
        } else if !answer.keeps_alive {
            open.hang_up();
        }
        host.changed(connection);
        let _ = self.answer_next(connection, host);
    }

    /// Starts on the next request if all of it is here.
    fn answer_next(&mut self, connection: u32, host: &mut dyn Host) -> Result<(), Errno> {
        let open = self.connections.get_mut(&connection).expect("open");
        if open.answer.is_some() || (open.tls.is_some() && open.ended) {
            return Ok(());
        }
        let Some((head, body)) = open.request().inspect_err(|_| {
            open.input.clear();
            (open.error, open.ended) = (Some(Errno::EPROTO), true);
            host.changed(connection);
        })?
        else {
            if open.leaving {
                open.hang_up();
                host.changed(connection);
            }
            return Ok(());
        };
        (open.error, open.ended) = (None, false);
        let mut answer = Answer {
            fetch: 0,
            url: open.url(&head, &self.aliases),
            http_1_0: head.http_1_0,
            head_only: head.method == "HEAD",
            keeps_alive: head.keeps_alive(),
            if_range: None,
            state: AnswerState::Waiting,
            reading: false,
        };
        let request = match prepare(&self.proxy, &answer.url, head, body) {
            Ok(prepared) => {
                if let Some(omission) = prepared.omission
                    && self.said.is_new(&omission)
                {
                    host.diagnostic(&omission);
                }
                answer.if_range = prepared.if_range;
                prepared.request
            }
            Err(reason) => {
                // A connection without TLS cannot tell the program why.
                if open.tls.is_none() && self.said.is_new(&reason) {
                    host.diagnostic(&reason);
                }
                open.fail(&answer, &reason);
                host.changed(connection);
                return self.answer_next(connection, host);
            }
        };
        open.answer = Some(answer);
        let fetch = self.start(connection, request, host);
        let open = self.connections.get_mut(&connection).expect("open");
        open.answer.as_mut().expect("answering").fetch = fetch;
        Ok(())
    }
}

impl Connection {
    /// Takes the next request out of the input, once it is complete.
    fn request(&mut self) -> Result<Option<(RequestHead, Vec<u8>)>, Errno> {
        if self.head.is_none() {
            let Some((head, length)) = request_head(&self.input).map_err(|_| Errno::EPROTO)? else {
                return Ok(None);
            };
            self.input.drain(..length);
            self.head = Some(head);
        }
        let body = match self.head.as_ref().expect("a head").body {
            BodyLength::Known(length) if self.input.len() < length => return Ok(None),
            BodyLength::Known(length) => self.input.drain(..length).collect(),
            BodyLength::Chunked => {
                let taken = self.chunks.read(&self.input).map_err(|_| Errno::EPROTO)?;
                self.input.drain(..taken);
                if !self.chunks.done() {
                    return Ok(None);
                }
                core::mem::take(&mut self.chunks).body
            }
        };
        Ok(self.head.take().map(|head| (head, body)))
    }

    /// The web address a request is for.
    fn url(&self, head: &RequestHead, aliases: &BTreeMap<String, String>) -> String {
        let target = &head.target;
        if self.tls.is_none() && let Some(address) = aliases.get(&self.host) {
            return format!("{address}{target}");
        }
        let scheme = if self.tls.is_some() { "https" } else { "http" };
        match last(&head.headers, "host").filter(|host| !host.is_empty()) {
            Some(host) => format!("{scheme}://{}{target}", String::from_utf8_lossy(host)),
            None if matches!(self.port, 80 | 443) => format!("{scheme}://{}{target}", self.host),
            None => format!("{scheme}://{}:{}{target}", self.host, self.port),
        }
    }

    /// Appends to the answer, encrypted if the program speaks TLS.
    fn write(&mut self, write: impl FnOnce(&mut Vec<u8>)) {
        let Some(tls) = &mut self.tls else { return write(self.output.end()) };
        write(&mut self.plain);
        // It fails only before the handshake, when there is no request yet.
        let _ = tls.write(&self.plain, self.output.end());
        self.plain.clear();
    }

    /// Ends the connection from this side.
    fn hang_up(&mut self) {
        if let Some(tls) = &mut self.tls {
            let _ = tls.finish(self.output.end());
        }
        self.ended = true;
    }

    /// Tells the program that its request failed.
    fn fail(&mut self, answer: &Answer, reason: &str) {
        if self.tls.is_none() {
            (self.ended, self.error) = (true, Some(Errno::EIO));
            return;
        }
        // Once part of an answer is on its way, the connection's end is how
        // the program learns that the rest will not come: it sees no last
        // chunk.
        if !matches!(answer.state, AnswerState::Streaming) {
            let body = format!("Error fetching {}: {reason}", answer.url);
            let headers = [Header::new("Content-Type", b"text/plain")];
            let framing = Framing::Length(body.len());
            self.write(|out| {
                write_response_head(out, answer.http_1_0, 502, b"Bad Gateway", &headers, framing);
                if !answer.head_only {
                    out.extend_from_slice(body.as_bytes());
                }
            });
        }
        self.hang_up();
    }

    /// Asks for more of the body while no more than `most` bytes are unread.
    fn read_on(&mut self, most: usize, host: &mut dyn Host) {
        let unread = self.output.unread().len();
        if let Some(answer) = &mut self.answer
            && !matches!(answer.state, AnswerState::Waiting)
            && !answer.reading
            && unread <= most
        {
            answer.reading = true;
            host.read(answer.fetch);
        }
    }
}

struct Prepared {
    request: Fetch,
    if_range: Option<(Vec<u8>, Fetch)>,
    omission: Option<String>,
}

/// Turns a program's request into one that `fetch` and the proxy can carry.
fn prepare(
    proxy: &Option<Config>,
    url: &str,
    head: RequestHead,
    mut body: Vec<u8>,
) -> Result<Prepared, String> {
    let mut headers = head.headers;
    // These describe the connection to the program.
    let own = ["host", "connection", "content-length", "transfer-encoding"];
    headers.retain(|header| !own.iter().any(|name| header.is(name)));
    // git compresses its larger requests. The proxy does not carry
    // Content-Encoding, so the body goes on unpacked.
    if !body.is_empty()
        && let Some(encoding) = last(&headers, "content-encoding")
        && let Some(unpacked) = unpack(encoding, &body)?
    {
        body = unpacked;
        headers.retain(|header| !header.is("content-encoding"));
    }
    let has_body = !body.is_empty();
    let carries_body = has_body && head.method != "GET" && head.method != "HEAD";
    let mut request = Fetch {
        proxied: proxy.is_some(),
        uncached: false,
        method: head.method,
        url: url.to_string(),
        headers,
        body: carries_body.then_some(body),
    };
    let Some(proxy) = proxy else {
        return Ok(Prepared { request, if_range: None, omission: None });
    };
    let if_range = proxy::take_if_range(proxy, &mut request.headers);
    let projection =
        proxy::project(proxy, &request.method, url, &request.headers, has_body)?;
    request.headers = projection.headers;
    let alias = proxy.range_alias.as_deref();
    let is_alias = |header: &Header| alias.is_some_and(|alias| header.is(alias));
    request.uncached = request.headers.iter().any(is_alias);
    // Only a GET can be conditional on a range.
    let if_range = if_range.filter(|_| request.method == "GET").map(|validator| {
        let mut whole = Fetch { uncached: false, ..request.clone() };
        whole.headers.retain(|header| !header.is("range") && !is_alias(header));
        (validator, whole)
    });
    Ok(Prepared { request, if_range, omission: projection.omission })
}

/// Undoes a body's compression, or returns `None` for one that is not known.
fn unpack(encoding: &[u8], body: &[u8]) -> Result<Option<Vec<u8>>, String> {
    use miniz_oxide::inflate::{
        decompress_to_vec_with_limit, decompress_to_vec_zlib_with_limit,
    };
    let encoding = encoding.trim_ascii().to_ascii_lowercase();
    let unpacked = match encoding.as_slice() {
        b"gzip" | b"x-gzip" => {
            let start = gzip_data(body).ok_or("a gzip body without a gzip header")?;
            decompress_to_vec_with_limit(&body[start..], MAX_UNPACKED)
        }
        b"deflate" => decompress_to_vec_zlib_with_limit(body, MAX_UNPACKED),
        _ => return Ok(None),
    };
    unpacked.map(Some).map_err(|error| format!("a body that cannot be unpacked: {error}"))
}

/// Where the compressed data of a gzip file starts (RFC 1952 §2.3).
fn gzip_data(file: &[u8]) -> Option<usize> {
    let header = file.first_chunk::<10>()?;
    if header[..3] != [0x1f, 0x8b, 8] {
        return None;
    }
    let flags = header[3];
    let mut at = 10;
    if flags & 4 != 0 {
        let length = file.get(at..at + 2)?;
        at += 2 + usize::from(u16::from_le_bytes([length[0], length[1]]));
    }
    // A file name, then a comment, each ended by a zero byte.
    for text in [8, 16] {
        if flags & text != 0 {
            at += file.get(at..)?.iter().position(|&byte| byte == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    (at <= file.len()).then_some(at)
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod tests;
