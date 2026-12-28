use super::*;
extern crate std;

use crate::tls::tests::{client, random};
use alloc::vec;
use rustls::ClientConnection;
use std::io::{ErrorKind, Read, Write};

const LIMIT: usize = 1 << 20;
const GUEST: u32 = 7;

#[derive(Debug, PartialEq, Eq)]
enum Did {
    Fetch(u32, Fetch),
    Read(u32),
    Cancel(u32),
    Say(String),
}

#[derive(Default)]
struct Web {
    did: Vec<Did>,
    changes: usize,
}

impl Host for Web {
    fn fetch(&mut self, id: u32, request: Fetch) {
        self.did.push(Did::Fetch(id, request));
    }
    fn read(&mut self, id: u32) {
        self.did.push(Did::Read(id));
    }
    fn cancel(&mut self, id: u32) {
        self.did.push(Did::Cancel(id));
    }
    fn changed(&mut self, connection: u32) {
        assert_eq!(connection, GUEST);
        self.changes += 1;
    }
    fn diagnostic(&mut self, message: &str) {
        self.did.push(Did::Say(message.into()));
    }
}

/// A machine with one connection. On port 443 its program speaks TLS.
struct Machine {
    gateway: Gateway,
    web: Web,
    tls: Option<ClientConnection>,
}

impl Machine {
    fn new(port: u16, proxy: Option<Config>) -> Self {
        let mut gateway = Gateway::new(random);
        let aliases = [("registry".to_string(), "https://registry.npmjs.org".to_string())];
        gateway.configure(proxy, aliases.into(), LIMIT).unwrap();
        gateway.connect(GUEST, "example.com".into(), port).unwrap();
        let tls = (port == 443).then(|| client(gateway.authority.certificate(), "example.com", None));
        let mut machine = Self { gateway, web: Web::default(), tls };
        // The client speaks first, and after the server's answer again.
        for _ in 0..2 {
            machine.send_bytes(b"").unwrap();
            assert_eq!(machine.receive(), Err(Errno::EAGAIN));
        }
        machine
    }

    fn send(&mut self, text: &str) -> Result<usize, Errno> {
        self.send_bytes(text.as_bytes()).map(|_| text.len())
    }

    fn send_bytes(&mut self, data: &[u8]) -> Result<usize, Errno> {
        let Some(tls) = &mut self.tls else {
            return self.gateway.send(GUEST, data, &mut self.web);
        };
        tls.writer().write_all(data).unwrap();
        self.send_records()
    }

    /// Sends what the TLS client has to say.
    fn send_records(&mut self) -> Result<usize, Errno> {
        let mut records = Vec::new();
        let tls = self.tls.as_mut().unwrap();
        while tls.wants_write() {
            tls.write_tls(&mut records).unwrap();
        }
        self.gateway.send(GUEST, &records, &mut self.web)
    }

    /// What the program reads, until there is nothing more for now. At the
    /// end that is nothing.
    fn receive(&mut self) -> Result<String, Errno> {
        let mut out = Vec::new();
        self.gateway.receive(GUEST, usize::MAX, false, &mut out, &mut self.web)?;
        if let Some(tls) = &mut self.tls {
            let mut records = out.as_slice();
            while !records.is_empty() {
                tls.read_tls(&mut records).unwrap();
                tls.process_new_packets().unwrap();
            }
            let ended = out.is_empty();
            out = Vec::new();
            match tls.reader().read_to_end(&mut out) {
                // Records of the handshake: look for more.
                Err(error) if error.kind() == ErrorKind::WouldBlock && out.is_empty() && !ended => {
                    return self.receive();
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => assert!(!ended, "no close_notify"),
                result => drop(result.unwrap()),
            }
        }
        Ok(String::from_utf8(out).unwrap())
    }

    fn did(&mut self) -> Vec<Did> {
        core::mem::take(&mut self.web.did)
    }

    /// The one request that was started.
    fn fetched(&mut self) -> (u32, Fetch) {
        match self.did().as_mut_slice() {
            [Did::Fetch(id, fetch)] => (*id, fetch.clone()),
            other => panic!("{other:?}"),
        }
    }

    fn respond(&mut self, id: u32, status: u16, headers: &[(&str, &str)], has_body: bool) {
        let headers = headers.iter().map(|(name, value)| Header::new(name, value.as_bytes())).collect();
        self.gateway.response(id, status, b"OK", headers, has_body, &mut self.web);
    }

    fn body(&mut self, id: u32, data: &[u8]) {
        self.gateway.body(id, data, &mut self.web);
    }

    fn end(&mut self, id: u32) {
        self.gateway.end(id, &mut self.web);
    }

    fn fail(&mut self, id: u32, reason: &str) {
        self.gateway.failed(id, reason, &mut self.web);
    }

    fn answer(&mut self, id: u32, body: &str) {
        self.respond(id, 200, &[], true);
        self.body(id, body.as_bytes());
        self.end(id);
    }

    fn readiness(&self) -> u32 {
        self.gateway.readiness(GUEST).unwrap()
    }
}

fn proxied() -> Option<Config> {
    Some(Config {
        url: "https://proxy.example/?".into(),
        allowed: vec!["range".into(), "x-allowed".into()],
        omits_from_anonymous_get: true,
        range_alias: Some("x-cors-proxy-range".into()),
    })
}

fn names(fetch: &Fetch) -> Vec<&str> {
    fetch.headers.iter().map(|header| header.name.as_str()).collect()
}

#[test]
fn an_answer_reaches_the_program_as_it_arrives() {
    let mut machine = Machine::new(80, None);
    assert_eq!(machine.readiness(), facts::SEND_READY);
    machine.send("GET /a HTTP/1.1\r\nHost: first\r\nHost: x.test\r\n").unwrap();
    assert_eq!(machine.did(), []);
    machine.send("X-One: 1\r\nx-one: 2\r\nConnection: keep-alive\r\n\r\n").unwrap();
    let (id, fetch) = machine.fetched();
    assert_eq!((fetch.method.as_str(), fetch.url.as_str()), ("GET", "http://x.test/a"));
    assert_eq!(names(&fetch), ["X-One", "x-one"]);
    assert_eq!((fetch.proxied, fetch.uncached, fetch.body), (false, false, None));
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));

    machine.respond(id, 200, &[("content-encoding", "gzip"), ("content-length", "9"), ("x-a", "b")], true);
    assert_eq!(
        machine.receive().unwrap(),
        "HTTP/1.1 200 OK\r\nx-a: b\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    machine.body(id, b"piece");
    assert_eq!(machine.readiness() & facts::RECV_READY, facts::RECV_READY);
    assert_eq!(machine.receive().unwrap(), "5\r\npiece\r\n");
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));
    assert_eq!(machine.readiness(), facts::SEND_READY);
    machine.body(id, b"");
    machine.end(id);
    assert_eq!(machine.did(), [Did::Read(id), Did::Read(id), Did::Read(id)]);
    assert_eq!(machine.receive().unwrap(), "0\r\n\r\n");
    assert_eq!(machine.readiness(), facts::RECV_EOF | facts::SEND_READY);
    assert_eq!(machine.receive().unwrap(), "");
}

#[test]
fn requests_are_answered_in_order() {
    let mut machine = Machine::new(443, None);
    machine.send("GET /1 HTTP/1.1\r\n\r\nPOST /2 HTTP/1.1\r\nContent-Length: 3\r\n\r\nabcGET /3").unwrap();
    let (first, fetch) = machine.fetched();
    assert_eq!(fetch.url, "https://example.com/1");
    machine.answer(first, "one");
    let did = machine.did();
    let [.., Did::Fetch(second, fetch)] = did.as_slice() else { panic!("{did:?}") };
    assert_eq!((fetch.url.as_str(), fetch.body.as_deref()), ("https://example.com/2", Some(&b"abc"[..])));
    assert!(machine.receive().unwrap().ends_with("3\r\none\r\n0\r\n\r\n"));
    // The connection stays open for the third request.
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));
    machine.send(" HTTP/1.1\r\nConnection: close\r\n\r\n").unwrap();
    assert_eq!(machine.did(), []);
    machine.answer(*second, "two");
    let did = machine.did();
    let [.., Did::Fetch(third, _)] = did.as_slice() else { panic!("{did:?}") };
    machine.answer(*third, "three");
    assert!(machine.receive().unwrap().ends_with("5\r\nthree\r\n0\r\n\r\n"));
    assert_eq!(machine.receive().unwrap(), "");
    // A closed connection takes no further requests.
    machine.did();
    machine.send("GET /4 HTTP/1.1\r\n\r\n").unwrap();
    assert_eq!(machine.did(), []);
}

#[test]
fn the_end_of_a_cleartext_answer_lasts_until_the_next_request() {
    let mut machine = Machine::new(8080, None);
    machine.send("GET /1 HTTP/1.1\r\n\r\n").unwrap();
    let (first, fetch) = machine.fetched();
    assert_eq!(fetch.url, "http://example.com:8080/1");
    machine.answer(first, "one");
    machine.receive().unwrap();
    assert_eq!(machine.receive().unwrap(), "");
    machine.did();
    machine.send("GET /2 HTTP/1.1\r\n\r\n").unwrap();
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));
    machine.fetched();
}

#[test]
fn http_1_0_gets_a_known_length() {
    let mut machine = Machine::new(80, None);
    machine.send("POST /old HTTP/1.0\nContent-Length: 4\n\npa").unwrap();
    assert_eq!(machine.did(), []);
    machine.send("rt").unwrap();
    let (id, fetch) = machine.fetched();
    assert_eq!(fetch.body.as_deref(), Some(&b"part"[..]));
    machine.respond(id, 200, &[], true);
    machine.body(id, b"leg");
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));
    machine.body(id, b"acy");
    machine.end(id);
    assert_eq!(machine.receive().unwrap(), "HTTP/1.0 200 OK\r\nContent-Length: 6\r\n\r\nlegacy");
}

#[test]
fn answers_without_a_body_announce_none() {
    for (method, status, has_body, expected) in [
        ("HEAD", 200, true, "HTTP/1.1 200 OK\r\nx: y\r\n\r\n"),
        ("GET", 304, false, "HTTP/1.1 304 OK\r\nx: y\r\n\r\n"),
        ("GET", 204, false, "HTTP/1.1 204 OK\r\nx: y\r\n\r\n"),
        ("GET", 200, false, "HTTP/1.1 200 OK\r\nx: y\r\nContent-Length: 0\r\n\r\n"),
    ] {
        let mut machine = Machine::new(443, None);
        machine.send(&format!("{method} / HTTP/1.1\r\n\r\n")).unwrap();
        let (id, _) = machine.fetched();
        machine.respond(id, status, &[("content-length", "12"), ("x", "y")], has_body);
        assert_eq!(machine.receive().unwrap(), expected);
        assert_eq!(machine.did(), if has_body { vec![Did::Cancel(id)] } else { vec![] });
    }
}

#[test]
fn a_slow_program_holds_back_the_download() {
    let mut machine = Machine::new(80, None);
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.respond(id, 200, &[], true);
    let mut pieces = 0;
    while machine.did() == [Did::Read(id)] {
        machine.body(id, &[b'x'; 16384]);
        pieces += 1;
    }
    assert_eq!(pieces, 8);
    let mut out = Vec::new();
    let mut read = |machine: &mut Machine, room, peek| {
        machine.gateway.receive(GUEST, room, peek, &mut out, &mut machine.web).unwrap();
        machine.did()
    };
    assert_eq!(read(&mut machine, 16384 * 7, true), []);
    assert_eq!(read(&mut machine, 16384 * 3, false), []);
    assert_eq!(read(&mut machine, 16384 * 2, false), [Did::Read(id)]);
    assert_eq!(read(&mut machine, 16384, false), []);
}

#[test]
fn a_failure_ends_the_answer() {
    // Without TLS, reading fails once what arrived is read.
    let mut machine = Machine::new(80, None);
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.respond(id, 200, &[], true);
    machine.body(id, b"partial");
    machine.fail(id, "network reset");
    assert_eq!(machine.readiness(), facts::RECV_READY | facts::SEND_READY);
    assert!(machine.receive().unwrap().ends_with("7\r\npartial\r\n"));
    assert_eq!(machine.receive(), Err(Errno::EIO));
    assert_eq!(
        machine.readiness(),
        facts::with_errno(facts::ERROR, Errno::EIO as u32) | facts::SEND_READY
    );
    // The next request starts over.
    machine.did();
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    machine.fetched();
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));

    // With TLS, the program gets the reason if no answer had begun.
    let mut machine = Machine::new(443, None);
    machine.send("GET /x HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.fail(id, "no such host");
    let answer = machine.receive().unwrap();
    assert!(answer.starts_with("HTTP/1.1 502 Bad Gateway\r\n"));
    assert!(answer.ends_with("Error fetching https://example.com/x: no such host"));
    assert_eq!(machine.receive().unwrap(), "");

    let mut machine = Machine::new(443, None);
    machine.send("GET /x HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.respond(id, 200, &[], true);
    machine.fail(id, "network reset");
    assert!(!machine.receive().unwrap().contains("0\r\n\r\n"));
    assert_eq!(machine.receive().unwrap(), "");
}

#[test]
fn a_malformed_request_fails_the_connection() {
    for (port, text) in [
        (80, "GET / HTTP/1.0\nHost: x\r\n\n"),
        (443, "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"),
    ] {
        let mut machine = Machine::new(port, None);
        assert_eq!(machine.send(text), Err(Errno::EPROTO));
        assert_eq!(machine.receive(), Err(Errno::EPROTO));
        assert_eq!(machine.did(), []);
    }
}

#[test]
fn a_connection_holds_a_bounded_request() {
    let mut machine = Machine::new(80, None);
    machine.send("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n80000\r\n").unwrap();
    machine.send(&"x".repeat(LIMIT / 2)).unwrap();
    assert_eq!(machine.send(&"x".repeat(LIMIT / 2 + 1)), Err(Errno::EMSGSIZE));
}

#[test]
fn what_a_program_sends_before_it_closes_still_goes_out() {
    let mut machine = Machine::new(80, None);
    let post = |path: &str| {
        format!("POST {path} HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\n\r\nhi")
    };
    machine.send(&(post("/1") + &post("/2") + &post("/3") + "GET /unfinished")).unwrap();
    let (first, _) = machine.fetched();
    machine.gateway.close(GUEST, false, &mut machine.web);
    assert_eq!(machine.did(), []);
    // Nobody reads the answers, whether they come or not.
    machine.respond(first, 200, &[], true);
    let did = machine.did();
    let [Did::Cancel(id), Did::Fetch(second, fetch)] = &did[..] else { panic!("{did:?}") };
    assert_eq!((*id, fetch.url.as_str()), (first, "http://h/2"));
    machine.fail(*second, "no route");
    let did = machine.did();
    let [Did::Cancel(id), Did::Fetch(third, fetch)] = &did[..] else { panic!("{did:?}") };
    assert_eq!((id, fetch.url.as_str()), (second, "http://h/3"));
    machine.respond(*third, 200, &[], false);
    assert_eq!(machine.did(), [Did::Cancel(*third)]);
    assert_eq!(machine.gateway.readiness(GUEST), Err(Errno::ENOTCONN));
}

#[test]
fn closing_stops_an_answer_that_has_begun() {
    let mut machine = Machine::new(80, None);
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.respond(id, 200, &[], true);
    assert_eq!(machine.did(), [Did::Read(id)]);
    machine.gateway.close(GUEST, false, &mut machine.web);
    assert_eq!(machine.did(), [Did::Cancel(id)]);
    assert_eq!(machine.gateway.readiness(GUEST), Err(Errno::ENOTCONN));
}

#[test]
fn a_reset_cancels_the_request() {
    let mut machine = Machine::new(80, None);
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    let (id, _) = machine.fetched();
    machine.gateway.close(GUEST, true, &mut machine.web);
    assert_eq!(machine.did(), [Did::Cancel(id)]);
    // What the host still reports about it changes nothing.
    machine.respond(id, 200, &[], true);
    machine.body(id, b"late");
    machine.end(id);
    machine.fail(id, "late");
    assert_eq!(machine.did(), []);
    assert_eq!(machine.receive(), Err(Errno::ENOTCONN));
    assert_eq!(machine.gateway.readiness(GUEST), Err(Errno::ENOTCONN));
}

#[test]
fn aliases_replace_a_cleartext_address() {
    let mut machine = Machine::new(80, None);
    machine.gateway.connect(GUEST, "registry".into(), 80).unwrap();
    machine.send("GET /pkg HTTP/1.1\r\nHost: registry\r\n\r\n").unwrap();
    assert_eq!(machine.fetched().1.url, "https://registry.npmjs.org/pkg");
}

#[test]
fn compressed_requests_are_unpacked() {
    // `printf 'want 1' | gzip -n`, and the same with a name and an extra field.
    let deflated = [0x2b, 0x4f, 0xcc, 0x2b, 0x51, 0x30, 0x04, 0x00];
    let mut plain = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    plain.extend(deflated);
    let mut named = vec![0x1f, 0x8b, 8, 4 | 8 | 2, 0, 0, 0, 0, 0, 3, 1, 0, b'e', b'n', 0, 9, 9];
    named.extend(deflated);
    for body in [plain, named] {
        let mut machine = Machine::new(443, None);
        machine
            .send(&format!(
                "POST / HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                body.len()
            ))
            .unwrap();
        machine.send_bytes(&body).unwrap();
        let (_, fetch) = machine.fetched();
        assert_eq!(fetch.body.as_deref(), Some(&b"want 1"[..]));
        assert_eq!(names(&fetch), [""; 0]);
    }
    let mut machine = Machine::new(443, None);
    machine.send("POST / HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\r\nabc").unwrap();
    assert_eq!(machine.did(), []);
    assert!(machine.receive().unwrap().contains("502"));
    let mut machine = Machine::new(443, None);
    machine.send("POST / HTTP/1.1\r\nContent-Encoding: br\r\nContent-Length: 3\r\n\r\nabc").unwrap();
    let (_, fetch) = machine.fetched();
    assert_eq!((names(&fetch)[0], fetch.body.as_deref()), ("Content-Encoding", Some(&b"abc"[..])));
}

#[test]
fn the_proxy_carries_what_it_may() {
    let mut machine = Machine::new(80, proxied());
    let request = "GET /p HTTP/1.1\r\nX-Allowed: 1\r\nX-Omit: 2\r\n\r\n";
    machine.send(request).unwrap();
    let did = machine.did();
    let [Did::Say(message), Did::Fetch(id, fetch)] = did.as_slice() else { panic!("{did:?}") };
    assert!(message.ends_with("http://example.com: x-omit"));
    assert_eq!(names(fetch), ["X-Allowed"]);
    assert_eq!((fetch.proxied, fetch.uncached), (true, false));
    machine.answer(*id, "ok");
    machine.did();
    // It says so once.
    machine.send(request).unwrap();
    machine.fetched();

    // A body sent with GET is dropped, but the request is judged with it.
    let mut machine = Machine::new(80, proxied());
    machine.send("GET / HTTP/1.1\r\nX-Omit: 2\r\nContent-Length: 1\r\n\r\nx").unwrap();
    let did = machine.did();
    assert!(matches!(&did[..], [Did::Say(why)] if why.contains("cannot relay GET")), "{did:?}");
    assert_eq!(machine.receive(), Err(Errno::EIO));

    let mut machine = Machine::new(443, proxied());
    machine.send("POST /p HTTP/1.1\r\nCookie: a\r\n\r\n").unwrap();
    assert_eq!(machine.did(), []);
    assert!(machine.receive().unwrap().contains("unsupported request headers: cookie"));
}

#[test]
fn a_stale_if_range_fetches_everything() {
    let request = "GET /f HTTP/1.1\r\nRange: bytes=4-7\r\nIf-Range: \"v1\"\r\n\r\n";
    for (status, etag, again) in
        [(206, "\"v1\"", false), (206, "\"v2\"", true), (416, "\"v2\"", true), (416, "\"v1\"", false), (200, "\"v2\"", false)]
    {
        let mut machine = Machine::new(443, proxied());
        machine.send(request).unwrap();
        let (id, fetch) = machine.fetched();
        assert_eq!(names(&fetch), ["Range", "x-cors-proxy-range"]);
        assert!(fetch.uncached);
        machine.respond(id, status, &[("etag", etag)], true);
        let did = machine.did();
        if !again {
            assert_eq!(did, [Did::Read(id)]);
            assert!(machine.receive().unwrap().contains(&status.to_string()));
            continue;
        }
        let [Did::Cancel(cancelled), Did::Fetch(whole, fetch)] = did.as_slice() else { panic!("{did:?}") };
        assert_eq!(*cancelled, id);
        assert_eq!((names(fetch), fetch.uncached, fetch.proxied), (vec![], false, true));
        machine.answer(*whole, "0123456789abcdef");
        assert!(machine.receive().unwrap().contains("0123456789abcdef"));
    }
    // Only a GET can be conditional on a range.
    let mut machine = Machine::new(443, proxied());
    machine.send(&request.replace("GET", "POST")).unwrap();
    let (id, _) = machine.fetched();
    machine.respond(id, 206, &[("etag", "\"v2\"")], true);
    assert_eq!(machine.did(), [Did::Read(id)]);
}

#[test]
fn a_program_that_leaves_gets_its_answers_first() {
    let mut machine = Machine::new(443, None);
    machine.tls.as_mut().unwrap().writer().write_all(b"GET /1 HTTP/1.1\r\n\r\n").unwrap();
    machine.tls.as_mut().unwrap().send_close_notify();
    machine.send_records().unwrap();
    let (id, _) = machine.fetched();
    assert_eq!(machine.receive(), Err(Errno::EAGAIN));
    machine.answer(id, "one");
    assert!(machine.receive().unwrap().ends_with("3\r\none\r\n0\r\n\r\n"));
    assert_eq!(machine.receive().unwrap(), "");

    let mut machine = Machine::new(443, None);
    machine.tls.as_mut().unwrap().send_close_notify();
    machine.send_records().unwrap();
    assert_eq!(machine.receive().unwrap(), "");
    assert_eq!(machine.readiness(), facts::RECV_EOF | facts::SEND_READY);
}

#[test]
fn a_program_without_tls_on_port_443_hears_an_alert() {
    let mut machine = Machine::new(80, None);
    machine.gateway.connect(GUEST, "example.com".into(), 443).unwrap();
    machine.send("GET / HTTP/1.1\r\n\r\n").unwrap();
    let mut out = Vec::new();
    machine.gateway.receive(GUEST, 100, false, &mut out, &mut machine.web).unwrap();
    assert_eq!(out[0], 21);
    assert_eq!(machine.receive().unwrap(), "");
    assert_eq!(machine.did(), []);
}
