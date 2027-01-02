//! The TLS end of a guest's HTTPS connections.
//!
//! A browser computer answers HTTPS itself, so it needs certificates that its
//! programs trust: an [`Authority`] is made at each start and installed in
//! the computer's trust store. [`Server`] is one connection's server side.
//! The records and the handshake are rustls's; this module gives it the
//! cryptography.
//!
//! WHY ChaCha20-Poly1305 comes first: Wasm has no AES instructions, and
//! without them AES-GCM takes three times as long.
use alloc::{
    boxed::Box,
    collections::BTreeMap,
    string::{String, ToString},
    sync::Arc,
    vec,
    vec::Vec,
};
use core::{fmt, time::Duration};

use aes_gcm::Aes128Gcm;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::AeadInOut};
use hmac::{Hmac, Mac};
use p256::ecdsa::{DerSignature, SigningKey, signature::Signer as _};
use rustls::{
    CipherSuite, CipherSuiteCommon, ConnectionTrafficSecrets, ContentType, Error,
    NamedGroup, ProtocolVersion, ServerConfig, SignatureAlgorithm, SignatureScheme,
    SupportedCipherSuite, Tls12CipherSuite, Tls13CipherSuite,
    crypto::{
        self, ActiveKeyExchange, CryptoProvider, GetRandomFailed, KeyExchangeAlgorithm,
        KeyProvider, SecureRandom, SharedSecret, SupportedKxGroup, WebPkiSupportedAlgorithms,
        cipher::{
            AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, KeyBlockShape,
            MessageDecrypter, MessageEncrypter, Nonce, OutboundOpaqueMessage,
            OutboundPlainMessage, PrefixedPayload, Tls12AeadAlgorithm, Tls13AeadAlgorithm,
            UnsupportedOperationError, make_tls12_aad, make_tls13_aad,
        },
        tls12::PrfUsingHmac,
        tls13::HkdfUsingHmac,
    },
    pki_types::{PrivateKeyDer, UnixTime},
    server::{ClientHello, ResolvesServerCert, ServerConnectionData, UnbufferedServerConnection},
    sign::CertifiedKey,
    time_provider::TimeProvider,
    unbuffered::{
        ConnectionState, EncodeError, EncodeTlsData, EncryptError, UnbufferedStatus, WriteTraffic,
    },
};
use sha2::{Digest, Sha256};

use crate::certificate;

/// Fills a buffer with random bytes.
pub type Random = fn(&mut [u8]);

/// The certificates of one computer.
pub struct Authority {
    provider: Arc<CryptoProvider>,
    name: &'static str,
    key: SigningKey,
    certificate: Vec<u8>,
    /// All servers share one key; only their names differ.
    server_key: Arc<ServerKey>,
    configurations: BTreeMap<String, Arc<ServerConfig>>,
}

impl Authority {
    pub fn new(random: Random, name: &'static str) -> Self {
        let key = secret_key(random);
        Self {
            provider: Arc::new(provider(random)),
            name,
            certificate: certificate::authority(&key, name),
            key,
            server_key: Arc::new(ServerKey(secret_key(random))),
            configurations: BTreeMap::new(),
        }
    }

    /// The certificate that programs have to trust, in DER.
    pub fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    /// The server side of a connection to `host`.
    pub fn serve(&mut self, host: &str) -> Result<Server, Error> {
        let configuration = match self.configurations.get(host) {
            Some(configuration) => configuration.clone(),
            None => {
                let configuration = Arc::new(self.configuration(host)?);
                self.configurations.insert(host.to_string(), configuration.clone());
                configuration
            }
        };
        Ok(Server { connection: UnbufferedServerConnection::new(configuration)?, input: Vec::new() })
    }

    fn configuration(&self, host: &str) -> Result<ServerConfig, Error> {
        let serial = self.configurations.len() as u32 + 2;
        let public = self.server_key.0.verifying_key();
        let leaf = certificate::server(&self.key, self.name, public, host, serial);
        let chain = vec![leaf.into(), self.certificate.clone().into()];
        let certified = Arc::new(CertifiedKey::new(chain, self.server_key.clone()));
        let mut configuration =
            ServerConfig::builder_with_details(self.provider.clone(), Arc::new(NoClock))
                .with_safe_default_protocol_versions()?
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(OneCertificate(certified)));
        configuration.ignore_client_order = true;
        Ok(configuration)
    }
}

fn secret_key(random: Random) -> SigningKey {
    loop {
        let mut bytes = [0; 32];
        random(&mut bytes);
        // Fails with a chance of about one in 2^32.
        if let Ok(key) = SigningKey::from_slice(&bytes) {
            return key;
        }
    }
}

#[derive(Debug)]
struct OneCertificate(Arc<CertifiedKey>);

impl ResolvesServerCert for OneCertificate {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// Only client certificates and session tickets have dates that a server
/// checks, and there are neither.
#[derive(Debug)]
struct NoClock;

impl TimeProvider for NoClock {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::ZERO))
    }
}

/// One connection's server side.
pub struct Server {
    connection: UnbufferedServerConnection,
    /// Records that are not complete yet.
    input: Vec<u8>,
}

impl Server {
    /// Takes bytes from the client. What they say goes to `plain`, and what
    /// the client has to hear goes to `out`, also when this fails. Returns
    /// whether the client sends nothing more.
    pub fn read(
        &mut self,
        bytes: &[u8],
        plain: &mut Vec<u8>,
        out: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        self.input.extend_from_slice(bytes);
        let mut ended = false;
        let mut used = 0;
        loop {
            let UnbufferedStatus { mut discard, state, .. } =
                self.connection.process_tls_records(&mut self.input[used..]);
            let mut waiting = false;
            let mut failure = None;
            match state {
                Ok(ConnectionState::ReadTraffic(mut traffic)) => {
                    while let Some(record) = traffic.next_record() {
                        let record = record?;
                        discard += record.discard;
                        plain.extend_from_slice(record.payload);
                    }
                }
                Ok(ConnectionState::EncodeTlsData(mut data)) => {
                    encode(&mut data, out)
                }
                Ok(ConnectionState::TransmitTlsData(data)) => data.done(),
                Ok(ConnectionState::PeerClosed | ConnectionState::Closed) => {
                    ended = true;
                    waiting = true;
                }
                Ok(_) => waiting = true,
                Err(error) => failure = Some(error),
            }
            used += discard;
            if let Some(error) = failure {
                self.alert(out);
                self.input.clear();
                return Err(error);
            }
            if waiting {
                self.input.drain(..used);
                return Ok(ended);
            }
        }
    }

    /// After a failure, what tells the client about it.
    fn alert(&mut self, out: &mut Vec<u8>) {
        while let ConnectionState::EncodeTlsData(mut data) =
            match self.connection.process_tls_records(&mut []).state {
                Ok(state) => state,
                Err(_) => return,
            }
        {
            encode(&mut data, out);
        }
    }

    /// Encrypts `plain` for the client. The handshake must be over.
    pub fn write(&mut self, plain: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.traffic(out, |traffic, room| traffic.encrypt(plain, room))
    }

    /// Tells the client that nothing more follows.
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.traffic(out, |traffic, room| traffic.queue_close_notify(room))
    }

    fn traffic(
        &mut self,
        out: &mut Vec<u8>,
        mut write: impl FnMut(
            &mut WriteTraffic<'_, ServerConnectionData>,
            &mut [u8],
        ) -> Result<usize, EncryptError>,
    ) -> Result<(), Error> {
        match self.connection.process_tls_records(&mut []).state? {
            ConnectionState::WriteTraffic(mut traffic) => {
                grow(out, |room| {
                    write(&mut traffic, room).map_err(|error| match error {
                        EncryptError::InsufficientSize(size) => Some(size.required_size),
                        EncryptError::EncryptExhausted => None,
                    })
                });
                Ok(())
            }
            _ => Err(Error::HandshakeNotComplete),
        }
    }
}

fn encode(data: &mut EncodeTlsData<'_, ServerConnectionData>, out: &mut Vec<u8>) {
    grow(out, |room| {
        data.encode(room).map_err(|error| match error {
            EncodeError::InsufficientSize(size) => Some(size.required_size),
            EncodeError::AlreadyEncoded => None,
        })
    });
}

/// Lets `write` append to `out`. It says how much room it needs, or that it
/// cannot write at all.
fn grow(out: &mut Vec<u8>, mut write: impl FnMut(&mut [u8]) -> Result<usize, Option<usize>>) {
    let start = out.len();
    let mut room = 0;
    loop {
        out.resize(start + room, 0);
        match write(&mut out[start..]) {
            Ok(written) => return out.truncate(start + written),
            Err(Some(required)) if required > room => room = required,
            Err(_) => return out.truncate(start),
        }
    }
}

// What rustls needs of a cryptography library.

fn provider(random: Random) -> CryptoProvider {
    // They live as long as the computer, whose one authority this is.
    let random: &'static Entropy = Box::leak(Box::new(Entropy(random)));
    CryptoProvider {
        cipher_suites: vec![
            SupportedCipherSuite::Tls13(&TLS13_CHACHA),
            SupportedCipherSuite::Tls13(&TLS13_AES),
            SupportedCipherSuite::Tls12(&TLS12_CHACHA),
            SupportedCipherSuite::Tls12(&TLS12_AES),
        ],
        kx_groups: vec![
            Box::leak(Box::new(X25519(random))),
            Box::leak(Box::new(Secp256r1(random))),
        ],
        signature_verification_algorithms: WebPkiSupportedAlgorithms { all: &[], mapping: &[] },
        secure_random: random,
        key_provider: &NoKeys,
    }
}

#[derive(Debug)]
struct Entropy(Random);

impl SecureRandom for Entropy {
    fn fill(&self, buffer: &mut [u8]) -> Result<(), GetRandomFailed> {
        (self.0)(buffer);
        Ok(())
    }
}

#[derive(Debug)]
struct NoKeys;

impl KeyProvider for NoKeys {
    fn load_private_key(
        &self,
        _: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn rustls::sign::SigningKey>, Error> {
        Err(Error::General("keys are made here, never loaded".into()))
    }
}

struct ServerKey(SigningKey);

impl fmt::Debug for ServerKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ServerKey")
    }
}

impl rustls::sign::SigningKey for ServerKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn rustls::sign::Signer>> {
        offered
            .contains(&SignatureScheme::ECDSA_NISTP256_SHA256)
            .then(|| Box::new(ServerKey(self.0.clone())) as Box<dyn rustls::sign::Signer>)
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

impl rustls::sign::Signer for ServerKey {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let signature: DerSignature = self.0.sign(message);
        Ok(signature.as_bytes().to_vec())
    }

    fn scheme(&self) -> SignatureScheme {
        SignatureScheme::ECDSA_NISTP256_SHA256
    }
}

#[derive(Debug)]
struct X25519(&'static Entropy);

struct X25519Exchange {
    secret: x25519_dalek::StaticSecret,
    public: x25519_dalek::PublicKey,
}

impl SupportedKxGroup for X25519 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let mut bytes = [0; 32];
        self.0.fill(&mut bytes)?;
        let secret = x25519_dalek::StaticSecret::from(bytes);
        let public = (&secret).into();
        Ok(Box::new(X25519Exchange { secret, public }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

impl ActiveKeyExchange for X25519Exchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        let peer: [u8; 32] =
            peer.try_into().map_err(|_| rustls::PeerMisbehaved::InvalidKeyShare)?;
        let shared = self.secret.diffie_hellman(&peer.into());
        if !shared.was_contributory() {
            return Err(rustls::PeerMisbehaved::InvalidKeyShare.into());
        }
        Ok(shared.as_bytes().as_slice().into())
    }

    fn pub_key(&self) -> &[u8] {
        self.public.as_bytes()
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

/// For clients without X25519; TLS 1.3 requires every client to have it.
#[derive(Debug)]
struct Secp256r1(&'static Entropy);

struct Secp256r1Exchange {
    secret: p256::SecretKey,
    public: Vec<u8>,
}

impl SupportedKxGroup for Secp256r1 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let secret: p256::SecretKey = secret_key(self.0.0).into();
        let public = secret.public_key().to_sec1_bytes().into_vec();
        Ok(Box::new(Secp256r1Exchange { secret, public }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

impl ActiveKeyExchange for Secp256r1Exchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        let peer = p256::PublicKey::from_sec1_bytes(peer)
            .map_err(|_| rustls::PeerMisbehaved::InvalidKeyShare)?;
        let shared = p256::ecdh::diffie_hellman(self.secret.to_nonzero_scalar(), peer.as_affine());
        Ok(shared.raw_secret_bytes().as_slice().into())
    }

    fn pub_key(&self) -> &[u8] {
        &self.public
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

struct HashSha256;

impl crypto::hash::Hash for HashSha256 {
    fn start(&self) -> Box<dyn crypto::hash::Context> {
        Box::new(HashContext(Sha256::new()))
    }

    fn hash(&self, data: &[u8]) -> crypto::hash::Output {
        crypto::hash::Output::new(&Sha256::digest(data))
    }

    fn output_len(&self) -> usize {
        32
    }

    fn algorithm(&self) -> crypto::hash::HashAlgorithm {
        crypto::hash::HashAlgorithm::SHA256
    }
}

struct HashContext(Sha256);

impl crypto::hash::Context for HashContext {
    fn fork_finish(&self) -> crypto::hash::Output {
        crypto::hash::Output::new(&self.0.clone().finalize())
    }

    fn fork(&self) -> Box<dyn crypto::hash::Context> {
        Box::new(HashContext(self.0.clone()))
    }

    fn finish(self: Box<Self>) -> crypto::hash::Output {
        crypto::hash::Output::new(&self.0.finalize())
    }

    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
}

struct HmacSha256;

impl crypto::hmac::Hmac for HmacSha256 {
    fn with_key(&self, key: &[u8]) -> Box<dyn crypto::hmac::Key> {
        Box::new(HmacKey(Hmac::new_from_slice(key).expect("HMAC takes keys of any length")))
    }

    fn hash_output_len(&self) -> usize {
        32
    }
}

struct HmacKey(Hmac<Sha256>);

impl crypto::hmac::Key for HmacKey {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> crypto::hmac::Tag {
        let mut mac = self.0.clone();
        for part in core::iter::once(first).chain(middle.iter().copied()).chain([last]) {
            mac.update(part);
        }
        crypto::hmac::Tag::new(&mac.finalize().into_bytes())
    }

    fn tag_len(&self) -> usize {
        32
    }
}

const SCHEMES: &[SignatureScheme] = &[SignatureScheme::ECDSA_NISTP256_SHA256];
/// RFC 8446 §5.5: about 2^24.5 full records for AES-GCM.
const AES_RECORDS: u64 = 1 << 24;

const fn common(suite: CipherSuite, confidentiality_limit: u64) -> CipherSuiteCommon {
    CipherSuiteCommon { suite, hash_provider: &HashSha256, confidentiality_limit }
}

static TLS13_CHACHA: Tls13CipherSuite = Tls13CipherSuite {
    common: common(CipherSuite::TLS13_CHACHA20_POLY1305_SHA256, u64::MAX),
    hkdf_provider: &HkdfUsingHmac(&HmacSha256),
    aead_alg: &Cipher::ChaCha,
    quic: None,
};

static TLS13_AES: Tls13CipherSuite = Tls13CipherSuite {
    common: common(CipherSuite::TLS13_AES_128_GCM_SHA256, AES_RECORDS),
    hkdf_provider: &HkdfUsingHmac(&HmacSha256),
    aead_alg: &Cipher::Aes,
    quic: None,
};

static TLS12_CHACHA: Tls12CipherSuite = Tls12CipherSuite {
    common: common(CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256, u64::MAX),
    kx: KeyExchangeAlgorithm::ECDHE,
    sign: SCHEMES,
    prf_provider: &PrfUsingHmac(&HmacSha256),
    aead_alg: &Cipher::ChaCha,
};

static TLS12_AES: Tls12CipherSuite = Tls12CipherSuite {
    common: common(CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256, AES_RECORDS),
    kx: KeyExchangeAlgorithm::ECDHE,
    sign: SCHEMES,
    prf_provider: &PrfUsingHmac(&HmacSha256),
    aead_alg: &Cipher::Aes,
};

#[derive(Clone, Copy)]
enum Cipher {
    ChaCha,
    Aes,
}

const TAG: usize = 16;
/// The part of a TLS 1.2 AES-GCM nonce that each record carries.
const EXPLICIT_NONCE: usize = 8;

impl Cipher {
    fn key(self, key: &AeadKey) -> Key {
        let bytes = key.as_ref();
        match self {
            Cipher::ChaCha => {
                Key::ChaCha(ChaCha20Poly1305::new_from_slice(bytes).expect("a 32-byte key"))
            }
            Cipher::Aes => {
                Key::Aes(Box::new(Aes128Gcm::new_from_slice(bytes).expect("a 16-byte key")))
            }
        }
    }
}

enum Key {
    ChaCha(ChaCha20Poly1305),
    Aes(Box<Aes128Gcm>),
}

impl Key {
    fn seal(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> Result<[u8; TAG], Error> {
        let sealed = match self {
            Key::ChaCha(key) => key.encrypt_inout_detached(nonce.into(), aad, data.into()),
            Key::Aes(key) => key.encrypt_inout_detached(nonce.into(), aad, data.into()),
        };
        sealed.map(Into::into).map_err(|_| Error::EncryptError)
    }

    /// Opens `data`, which ends in its tag, and returns the length without it.
    fn open(&self, nonce: &[u8; 12], aad: &[u8], data: &mut [u8]) -> Result<usize, Error> {
        let (data, tag) = data.split_last_chunk_mut::<TAG>().ok_or(Error::DecryptError)?;
        let (length, tag) = (data.len(), (&*tag).into());
        match self {
            Key::ChaCha(key) => key.decrypt_inout_detached(nonce.into(), aad, data.into(), tag),
            Key::Aes(key) => key.decrypt_inout_detached(nonce.into(), aad, data.into(), tag),
        }
        .map(|()| length)
        .map_err(|_| Error::DecryptError)
    }
}

/// How a record is laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Tls13,
    Tls12,
    /// TLS 1.2 with AES-GCM: each record starts with a part of its nonce.
    Tls12Explicit,
}

struct Records {
    key: Key,
    iv: Iv,
    layout: Layout,
}

impl Tls13AeadAlgorithm for Cipher {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        Box::new(Records { key: self.key(&key), iv, layout: Layout::Tls13 })
    }

    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        Box::new(Records { key: self.key(&key), iv, layout: Layout::Tls13 })
    }

    fn key_len(&self) -> usize {
        match self {
            Cipher::ChaCha => 32,
            Cipher::Aes => 16,
        }
    }

    fn extract_keys(
        &self,
        _: AeadKey,
        _: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Err(UnsupportedOperationError)
    }
}

impl Cipher {
    fn tls12(self, key: AeadKey, iv: &[u8], explicit: &[u8]) -> Box<Records> {
        let layout = match self {
            Cipher::ChaCha => Layout::Tls12,
            Cipher::Aes => Layout::Tls12Explicit,
        };
        let iv = Iv::copy(&[iv, explicit].concat());
        Box::new(Records { key: self.key(&key), iv, layout })
    }
}

impl Tls12AeadAlgorithm for Cipher {
    fn encrypter(&self, key: AeadKey, iv: &[u8], explicit: &[u8]) -> Box<dyn MessageEncrypter> {
        self.tls12(key, iv, explicit)
    }

    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        // The client's records carry the rest of an AES nonce.
        self.tls12(key, iv, &[0; EXPLICIT_NONCE][..12 - iv.len()])
    }

    fn key_block_shape(&self) -> KeyBlockShape {
        let (fixed_iv_len, explicit_nonce_len) = match self {
            Cipher::ChaCha => (12, 0),
            Cipher::Aes => (4, EXPLICIT_NONCE),
        };
        KeyBlockShape { enc_key_len: self.key_len(), fixed_iv_len, explicit_nonce_len }
    }

    fn extract_keys(
        &self,
        _: AeadKey,
        _: &[u8],
        _: &[u8],
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        Err(UnsupportedOperationError)
    }
}

impl Records {
    /// Bytes of a record before its data.
    fn front(&self) -> usize {
        if self.layout == Layout::Tls12Explicit { EXPLICIT_NONCE } else { 0 }
    }
}

impl MessageEncrypter for Records {
    fn encrypt(
        &mut self,
        message: OutboundPlainMessage<'_>,
        sequence: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let length = message.payload.len();
        let total = self.encrypted_payload_len(length);
        let front = self.front();
        let nonce = Nonce::new(&self.iv, sequence).0;
        let mut payload = PrefixedPayload::with_capacity(total);
        payload.extend_from_slice(&nonce[12 - front..]);
        payload.extend_from_chunks(&message.payload);
        let (kind, version, tag) = if self.layout == Layout::Tls13 {
            payload.extend_from_slice(&[message.typ.into()]);
            let tag = self.key.seal(&nonce, &make_tls13_aad(total), payload.as_mut())?;
            (ContentType::ApplicationData, ProtocolVersion::TLSv1_2, tag)
        } else {
            let aad = make_tls12_aad(sequence, message.typ, message.version, length);
            let tag = self.key.seal(&nonce, &aad, &mut payload.as_mut()[front..])?;
            (message.typ, message.version, tag)
        };
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(kind, version, payload))
    }

    fn encrypted_payload_len(&self, length: usize) -> usize {
        self.front() + length + usize::from(self.layout == Layout::Tls13) + TAG
    }
}

impl MessageDecrypter for Records {
    fn decrypt<'a>(
        &mut self,
        mut message: InboundOpaqueMessage<'a>,
        sequence: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let front = self.front();
        let (kind, version) = (message.typ, message.version);
        let payload = &mut message.payload;
        let length = payload.len().checked_sub(front + TAG).ok_or(Error::DecryptError)?;
        let mut nonce = Nonce::new(&self.iv, sequence).0;
        nonce[12 - front..].copy_from_slice(&payload[..front]);
        if self.layout == Layout::Tls13 {
            let aad = make_tls13_aad(payload.len());
            self.key.open(&nonce, &aad, payload)?;
            payload.truncate(length);
            return message.into_tls13_unpadded_message();
        }
        if length > 1 << 14 {
            return Err(Error::PeerSentOversizedRecord);
        }
        let aad = make_tls12_aad(sequence, kind, version, length);
        self.key.open(&nonce, &aad, &mut payload[front..])?;
        payload.copy_within(front..front + length, 0);
        payload.truncate(length);
        Ok(message.into_plain_message())
    }
}

#[cfg(test)]
#[path = "tls_tests.rs"]
pub mod tests;
