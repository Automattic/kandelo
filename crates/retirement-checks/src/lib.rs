//! Make a thread that the host has retired leave Wasm.
//!
//! [RUNTIME-WORKAROUND: JSC-TERMINATE-WASM-LOOP] The whole crate.
//! WebKit's `Worker.terminate()` does not stop a running Wasm loop, and
//! Kandelo must not end a Worker there before its instances are drained
//! (`tests/runtime-workarounds/JSC-SHARED-MEMORY-GROW-INSTANCE-TEARDOWN`).
//! So a killed thread has to return to JavaScript by itself. A thread that
//! makes system calls does so at its next call. This crate covers the ones
//! that do not: it rewrites a program to read its thread's *retirement word*
//! (`wasm_posix_shared::retirement`), which the host clears once and the
//! program never writes, and to trap when it is clear:
//!
//! - at every loop header, which every iteration passes;
//! - before calls outside loops that calls alone can repeat forever, or for
//!   exponentially long: see [`graph::checked`];
//! - before each slice of a `memory.atomic.wait`, which is split into slices
//!   so that the thread looks again without being notified.
//!
//! The JavaScript hosts run it when they load a program, on JavaScriptCore
//! only, so no other engine pays for the checks and no package is built
//! differently.
//!
//! A program can be hundreds of megabytes and its user is waiting for it to
//! start. So this does not decode the module into a tree and encode it
//! again: [`Plan::new`] reads it once, a window at a time, and records where
//! the checks go, and [`Plan::write`] copies it with the checks spliced in.
//! Function, type, table and memory indices do not change, so stack traces
//! and everything that names a function by index still apply.
#![no_std]

extern crate alloc;

mod decode;
pub mod graph;
mod plan;
mod read;
mod write;

pub use plan::{Base, Plan, Skip};
pub use read::Source;
pub use write::Sink;
