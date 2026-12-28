//! HTTP for Kandelo's hosts.
//!
//! A browser cannot open a TCP connection, only make web requests. So a guest
//! program's connection to the internet ends in a gateway here: the gateway
//! reads the requests the program sends, asks its host to `fetch` each one,
//! and writes the answers back as an HTTP server would ([`gateway`]). Requests
//! may have to pass a CORS proxy, which carries only some of their headers
//! ([`proxy`]). [`http`] reads and writes the messages themselves.
//!
//! The host supplies only `fetch` and the reading of response bodies.
#![no_std]
extern crate alloc;

pub mod fields;
pub mod gateway;
pub mod http;
pub mod proxy;
