//! The X.509 certificates of a computer's own authority (RFC 5280), written as
//! DER.
use alloc::{format, string::String, vec::Vec};

use p256::ecdsa::{DerSignature, SigningKey, VerifyingKey, signature::Signer};
use sha2::{Digest, Sha256};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const OBJECT: u8 = 0x06;
const UTF8_STRING: u8 = 0x0c;
const UTC_TIME: u8 = 0x17;

/// ecdsa-with-SHA256, 1.2.840.10045.4.3.2.
const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
/// id-ecPublicKey, 1.2.840.10045.2.1.
const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// prime256v1, 1.2.840.10045.3.1.7.
const PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const COMMON_NAME: &[u8] = &[0x55, 4, 3];
const SUBJECT_KEY_IDENTIFIER: &[u8] = &[0x55, 29, 14];
const KEY_USAGE: &[u8] = &[0x55, 29, 15];
const SUBJECT_ALT_NAME: &[u8] = &[0x55, 29, 17];
const BASIC_CONSTRAINTS: &[u8] = &[0x55, 29, 19];
const AUTHORITY_KEY_IDENTIFIER: &[u8] = &[0x55, 29, 35];
const EXTENDED_KEY_USAGE: &[u8] = &[0x55, 29, 37];
/// id-kp-serverAuth, 1.3.6.1.5.5.7.3.1.
const SERVER_AUTH: &[u8] = &[0x2b, 6, 1, 5, 5, 7, 3, 1];

/// WHY fixed: a computer's certificates are made at every start and end with
/// it. Dates would only fail programs that run with another clock.
const VALIDITY: [&[u8]; 2] = [b"000101000000Z", b"491231235959Z"];

/// One value: its tag, its length and its content.
fn value(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let mut out = Vec::with_capacity(length + 4);
    out.push(tag);
    if length < 0x80 {
        out.push(length as u8);
    } else {
        let bytes = length.to_be_bytes();
        let bytes = &bytes[bytes.iter().position(|&byte| byte != 0).unwrap_or(0)..];
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.extend(parts.iter().copied().flatten());
    out
}

fn sequence(parts: &[&[u8]]) -> Vec<u8> {
    value(SEQUENCE, parts)
}

fn name(common_name: &str) -> Vec<u8> {
    let attribute = sequence(&[
        &value(OBJECT, &[COMMON_NAME]),
        &value(UTF8_STRING, &[common_name.as_bytes()]),
    ]);
    sequence(&[&value(SET, &[&attribute])])
}

fn extension(id: &[u8], critical: bool, content: &[u8]) -> Vec<u8> {
    let critical = if critical { value(BOOLEAN, &[&[0xff]]) } else { Vec::new() };
    sequence(&[&value(OBJECT, &[id]), &critical, &value(OCTET_STRING, &[content])])
}

/// A short name for a key (RFC 7093 §2).
fn identifier(key: &VerifyingKey) -> [u8; 20] {
    let hash = Sha256::digest(key.to_sec1_bytes());
    core::array::from_fn(|at| hash[at])
}

fn certificate(
    signer: &SigningKey,
    issuer: &str,
    key: &VerifyingKey,
    subject: &str,
    serial: u32,
    extensions: &[Vec<u8>],
) -> Vec<u8> {
    let algorithm = sequence(&[&value(OBJECT, &[ECDSA_SHA256])]);
    let public = sequence(&[
        &sequence(&[&value(OBJECT, &[EC_PUBLIC_KEY]), &value(OBJECT, &[PRIME256V1])]),
        &value(BIT_STRING, &[&[0], &key.to_sec1_bytes()]),
    ]);
    let extensions: Vec<&[u8]> = extensions.iter().map(Vec::as_slice).collect();
    // The first byte of an integer holds its sign.
    let serial = serial.to_be_bytes();
    let content = sequence(&[
        &value(0xa0, &[&value(INTEGER, &[&[2]])]),
        &value(INTEGER, &[&[1], &serial]),
        &algorithm,
        &name(issuer),
        &sequence(&VALIDITY.map(|date| value(UTC_TIME, &[date])).each_ref().map(Vec::as_slice)),
        &name(subject),
        &public,
        &value(0xa3, &[&sequence(&extensions)]),
    ]);
    let signature: DerSignature = signer.sign(&content);
    sequence(&[&content, &algorithm, &value(BIT_STRING, &[&[0], signature.as_bytes()])])
}

fn key_identifiers(own: &VerifyingKey, issuer: &VerifyingKey) -> [Vec<u8>; 2] {
    [
        extension(SUBJECT_KEY_IDENTIFIER, false, &value(OCTET_STRING, &[&identifier(own)])),
        extension(
            AUTHORITY_KEY_IDENTIFIER,
            false,
            &sequence(&[&value(0x80, &[&identifier(issuer)])]),
        ),
    ]
}

/// The certificate that signs all others, signed by itself.
pub fn authority(key: &SigningKey, name: &str) -> Vec<u8> {
    let public = key.verifying_key();
    let [own, issuer] = key_identifiers(public, public);
    let extensions = [
        extension(BASIC_CONSTRAINTS, true, &sequence(&[&value(BOOLEAN, &[&[0xff]])])),
        // keyCertSign and cRLSign.
        extension(KEY_USAGE, true, &value(BIT_STRING, &[&[1, 0b0000_0110]])),
        own,
        issuer,
    ];
    certificate(key, name, public, name, 1, &extensions)
}

/// The certificate of the server for `host`, a name or an IPv4 address.
pub fn server(
    authority: &SigningKey,
    issuer: &str,
    key: &VerifyingKey,
    host: &str,
    serial: u32,
) -> Vec<u8> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let alternative = match host.parse::<core::net::Ipv4Addr>() {
        Ok(address) => value(0x87, &[&address.octets()]),
        Err(_) => value(0x82, &[host.as_bytes()]),
    };
    let [own, issuer_key] = key_identifiers(key, authority.verifying_key());
    let extensions = [
        // digitalSignature.
        extension(KEY_USAGE, true, &value(BIT_STRING, &[&[7, 0b1000_0000]])),
        extension(EXTENDED_KEY_USAGE, false, &sequence(&[&value(OBJECT, &[SERVER_AUTH])])),
        extension(SUBJECT_ALT_NAME, false, &sequence(&[&alternative])),
        own,
        issuer_key,
    ];
    // A common name has at most 64 characters; clients read the other name.
    let subject = if host.len() <= 64 { host } else { "server" };
    certificate(authority, issuer, key, subject, serial, &extensions)
}

/// A certificate as text, as trust stores hold it (RFC 7468).
pub fn pem(certificate: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::from("-----BEGIN CERTIFICATE-----\n");
    // 48 bytes make a line of 64 characters.
    for line in certificate.chunks(48) {
        for group in line.chunks(3) {
            let bits = group.iter().fold(0, |bits, &byte| bits << 8 | u32::from(byte))
                << (8 * (3 - group.len()));
            for digit in 0..4 {
                text.push(if digit <= group.len() {
                    DIGITS[(bits >> (18 - 6 * digit)) as usize & 63] as char
                } else {
                    '='
                });
            }
        }
        text.push('\n');
    }
    format!("{text}-----END CERTIFICATE-----\n")
}
