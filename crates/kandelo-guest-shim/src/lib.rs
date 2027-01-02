//! The guest shim's wire protocol and the parts of the shim that tests drive
//! directly.
//!
//! The CI base image (images/ci-base/) presents a Linux container as a
//! Kandelo computer: every program in `/bin`, `/sbin`, `/usr/bin` and
//! `/usr/sbin` is this shim, and the shim runs the guest program of the same
//! path in a long-lived daemon that holds one Kandelo computer
//! (`host/src/owner/node/guest-exec-daemon.ts`). See
//! docs/plans/2026-12-10-kandelo-ci-container-design.md.
//!
//! The protocol runs over a Unix stream socket. Every frame is a
//! little-endian `u32` length of what follows, a one-byte kind and the
//! payload. The shim sends one `START`, then `STDIN`, `STDIN_EOF`, `SIGNAL`
//! and `RESIZE` frames; the daemon answers `STARTED` or `ERROR`, then
//! `STDOUT` and `STDERR` frames and finally one `EXIT`.
//! `host/src/owner/node/guest-exec-protocol.ts` is the daemon's side and must agree.

pub mod protocol;
pub mod resolve;
pub mod signals;
