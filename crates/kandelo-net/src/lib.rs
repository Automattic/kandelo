//! HTTP and TLS for Kandelo's hosts.
//!
//! A browser cannot open a TCP connection, only make web requests. So a guest
//! program's connection to the internet ends in a gateway here: the gateway
//! reads the requests the program sends, asks its host to `fetch` each one,
//! and writes the answers back as an HTTP server would ([`gateway`]). Requests
//! may have to pass a CORS proxy, which carries only some of their headers
//! ([`proxy`]). [`http`] reads and writes the messages themselves. For HTTPS
//! the gateway is also a TLS server ([`tls`]), with certificates that the
//! computer makes for itself ([`certificate`]).
//!
//! The host supplies only `fetch`, the reading of response bodies and random
//! numbers.
//!
//! The kernel uses [`http`] too, without the rest, for the requests that a host
//! sends to a server in the computer.
#![no_std]
extern crate alloc;

#[cfg(feature = "gateway")]
pub mod certificate;
#[cfg(feature = "gateway")]
pub mod fields;
#[cfg(feature = "gateway")]
pub mod gateway;
pub mod http;
#[cfg(feature = "gateway")]
pub mod proxy;
#[cfg(feature = "gateway")]
pub mod tls;
