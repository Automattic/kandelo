//! The client here is rustls with ring's cryptography, which checks the
//! certificates as a program would.
extern crate std;

use super::*;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, SupportedProtocolVersion,
    crypto::ring,
    pki_types::{CertificateDer, ServerName},
    version::{TLS12, TLS13},
};
use std::io::{Read, Write};

/// Deprecated only because it lacks post-quantum key exchange.
#[allow(deprecated)]
fn ring_provider() -> CryptoProvider {
    ring::default_provider()
}

pub fn random(buffer: &mut [u8]) {
    ring_provider().secure_random.fill(buffer).unwrap();
}

fn authority() -> Authority {
    Authority::new(random, "Test CA")
}

pub struct Offer {
    version: &'static SupportedProtocolVersion,
    suite: CipherSuite,
    group: NamedGroup,
}

pub fn client(authority: &[u8], host: &str, offer: Option<&Offer>) -> ClientConnection {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(authority.to_vec())).unwrap();
    let mut provider = ring_provider();
    let mut versions = vec![&TLS12, &TLS13];
    if let Some(offer) = offer {
        provider.cipher_suites.retain(|suite| suite.suite() == offer.suite);
        provider.kx_groups.retain(|group| group.name() == offer.group);
        versions = vec![offer.version];
    }
    let config = ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&versions)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    ClientConnection::new(config.into(), ServerName::try_from(host.to_string()).unwrap()).unwrap()
}

/// A client and a server whose bytes travel in pieces of `piece`.
struct Pair {
    client: ClientConnection,
    server: Server,
    piece: usize,
    /// What the server has read.
    received: Vec<u8>,
    /// What the client has read.
    answered: Vec<u8>,
    to_client: Vec<u8>,
    ended: bool,
}

impl Pair {
    fn new(client: ClientConnection, server: Server, piece: usize) -> Self {
        Self { client, server, piece, received: vec![], answered: vec![], to_client: vec![], ended: false }
    }

    fn exchange(&mut self) -> Result<(), String> {
        loop {
            let mut wire = Vec::new();
            while self.client.wants_write() {
                self.client.write_tls(&mut wire).unwrap();
            }
            if wire.is_empty() && self.to_client.is_empty() {
                return Ok(());
            }
            for piece in wire.chunks(self.piece) {
                self.ended |= self
                    .server
                    .read(piece, &mut self.received, &mut self.to_client)
                    .map_err(|error| std::format!("server: {error}"))?;
            }
            for piece in core::mem::take(&mut self.to_client).chunks(self.piece) {
                let mut piece = piece;
                while !piece.is_empty() {
                    self.client.read_tls(&mut piece).unwrap();
                    let state = self
                        .client
                        .process_new_packets()
                        .map_err(|error| std::format!("client: {error}"))?;
                    let start = self.answered.len();
                    self.answered.resize(start + state.plaintext_bytes_to_read(), 0);
                    self.client.reader().read_exact(&mut self.answered[start..]).unwrap();
                }
            }
        }
    }
}

#[test]
fn every_offer_leads_to_a_connection() {
    let mut authority = authority();
    for (version, suite) in [
        (&TLS13, CipherSuite::TLS13_CHACHA20_POLY1305_SHA256),
        (&TLS13, CipherSuite::TLS13_AES_128_GCM_SHA256),
        (&TLS12, CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256),
        (&TLS12, CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256),
    ] {
        for group in [NamedGroup::X25519, NamedGroup::secp256r1] {
            for piece in [1, 1000, 1 << 20] {
                let offer = Offer { version, suite, group };
                let server = authority.serve("example.test").unwrap();
                let client = client(authority.certificate(), "example.test", Some(&offer));
                let mut pair = Pair::new(client, server, piece);
                pair.exchange().unwrap();
                pair.client.writer().write_all(b"hello").unwrap();
                pair.exchange().unwrap();
                assert_eq!(pair.received, b"hello");
                // More than one record, twice, so that sequence numbers count.
                let answer: Vec<u8> = (0..40_000u32).map(|at| at as u8).collect();
                for _ in 0..2 {
                    pair.server.write(&answer, &mut pair.to_client).unwrap();
                    pair.exchange().unwrap();
                    assert_eq!(core::mem::take(&mut pair.answered), answer);
                }
                pair.client.send_close_notify();
                pair.server.finish(&mut pair.to_client).unwrap();
                pair.exchange().unwrap();
                assert!(pair.ended);
                assert_eq!(pair.client.reader().read(&mut [0; 1]).unwrap(), 0);
            }
        }
    }
}

#[test]
fn chacha_is_chosen_whatever_the_client_prefers() {
    let mut authority = authority();
    let server = authority.serve("example.test").unwrap();
    let mut pair = Pair::new(client(authority.certificate(), "example.test", None), server, 1 << 20);
    pair.exchange().unwrap();
    let chosen = pair.client.negotiated_cipher_suite().unwrap().suite();
    assert_eq!(chosen, CipherSuite::TLS13_CHACHA20_POLY1305_SHA256);
    assert_eq!(pair.client.negotiated_key_exchange_group().unwrap().name(), NamedGroup::X25519);
}

#[test]
fn certificates_are_for_their_host_only() {
    let mut authority = authority();
    let long = std::format!("{}.example.test", "a".repeat(63));
    for (served, asked, right) in [
        ("example.test", "example.test", true),
        ("example.test.", "example.test", true),
        (long.as_str(), long.as_str(), true),
        ("198.51.100.7", "198.51.100.7", true),
        ("example.test", "other.test", false),
        ("198.51.100.7", "198.51.100.8", false),
    ] {
        let server = authority.serve(served).unwrap();
        let mut pair = Pair::new(client(authority.certificate(), asked, None), server, 1 << 20);
        assert_eq!(pair.exchange().is_ok(), right, "{served} {asked}");
    }
    // Another computer's authority is a stranger.
    let server = authority.serve("example.test").unwrap();
    let stranger = client(super::tests::authority().certificate(), "example.test", None);
    assert!(Pair::new(stranger, server, 1 << 20).exchange().is_err());
}

#[test]
fn nonsense_ends_the_connection_with_an_alert() {
    let mut authority = authority();
    let mut server = authority.serve("example.test").unwrap();
    let (mut plain, mut out) = (vec![], vec![]);
    assert!(server.read(b"GET / HTTP/1.1\r\n\r\n", &mut plain, &mut out).is_err());
    // An alert record.
    assert_eq!((plain.len(), out[0]), (0, 21));
    assert!(server.write(b"x", &mut out).is_err());
}

#[test]
fn writing_waits_for_the_handshake() {
    let mut server = authority().serve("example.test").unwrap();
    let mut out = vec![];
    assert_eq!(server.write(b"early", &mut out), Err(Error::HandshakeNotComplete));
    assert!(out.is_empty());
}

#[test]
fn certificates_are_written_as_text() {
    for (length, end) in [(1, "=="), (2, "="), (3, "")] {
        let text = certificate::pem(&vec![0xff; 48 + length]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!((lines[0], lines[3]), ("-----BEGIN CERTIFICATE-----", "-----END CERTIFICATE-----"));
        assert_eq!(lines[1], "/".repeat(64));
        assert_eq!((lines[2].len(), lines[2].trim_end_matches('=').len()), (4, 4 - end.len()));
    }
    assert!(certificate::pem(b"Man").contains("\nTWFu\n"));
}
