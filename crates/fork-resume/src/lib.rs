//! Generate the code that resumes fork frames saved by an on-demand program.
//!
//! An on-demand program (`wasm-fork-instrument --resume on-demand`) keeps the
//! capture half of fork instrumentation and none of the replay half. When a
//! fork child, or the parent after its own unwind, must continue from the
//! saved frames, the host asks this crate for one continuation per
//! (activation, call) pair on the saved stack. A continuation for function
//! `F` stopped at call `k` has type `(param frames i32, depth i32)
//! (result R_F)`:
//!
//! 1. It loads frame `frames[depth]` and restores `F`'s locals and scratch.
//! 2. It enters a peeled copy of `F`'s shipped body: one wrapper per
//!    construct enclosing call `k`, the operand stack of each rebuilt by
//!    copying the instrumented body's own landing restore code.
//! 3. In place of call `k` it calls `T[depth + 1](frames, depth + 1)` through
//!    the imported resume table `T`, whose last entry is a leaf thunk that
//!    returns the fork result.
//! 4. It runs the rest of `F` from call `k`, exactly as shipped. The copied
//!    capture code means a second fork records the original frame identity.
//!
//! The layout of the generated module is the contract in
//! `wasm_posix_program_abi::abi::WPK_FORK_RESUME_GENERATED_*`. See
//! `docs/plans/2026-12-18-on-demand-fork-resume-design.md`.
//!
//! WHY no_std: the same library runs natively (Wasmtime hosts, tests) and as
//! a Wasm module in each process worker of Kandelo's JavaScript hosts.
#![no_std]

extern crate alloc;

mod map;
mod module;
mod peel;
mod program;

pub use module::{Generated, Site, generate};
pub use program::Program;
pub use wasmparser::ValType;
