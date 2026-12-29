//! Generate the code that resumes fork frames saved by an on-demand program.
//!
//! An on-demand program (`wasm-fork-instrument --resume on-demand`) keeps the
//! capture half of fork instrumentation and none of the replay half. When a
//! fork child, or the parent after its own unwind, must continue from the
//! saved frames, the host asks this crate for a module that resumes the
//! saved stack. It holds one continuation per distinct (activation, call)
//! pair on the stack. A continuation for function `F` stopped at call `k`
//! has type `() -> R_F`:
//!
//! 1. It restores the locals and scratch the rest of `F` reads from its
//!    frame's payload, in the linked frame node at the cursor global, then
//!    moves the cursor to the next node inward.
//! 2. It enters a peeled copy of `F`'s shipped body: one wrapper per
//!    construct enclosing call `k`, the operand stack of each rebuilt by
//!    copying the instrumented body's own landing restore code.
//! 3. In place of call `k`, skipping argument code that has no effect, it
//!    calls the next frame's continuation directly, or for the innermost
//!    frame the imported leaf, which returns the fork result. A recursive
//!    site is one function that calls itself, testing the depth only where
//!    its next frame differs.
//! 4. It runs the rest of `F` from call `k`, exactly as shipped. The copied
//!    capture code means a second fork records the original frame identity.
//!
//! The resumed stack is a real chain of calls, one engine frame per saved
//! frame, so exceptions, a later fork's unwind and stack traces pass
//! through it as they would through the original frames. Each continuation
//! declares only the locals it uses, which keeps those frames small.
//!
//! A guest-local continuation (the SDK's fibers) suspends and resumes far
//! more often than a program forks, from many stacks made of the same frames.
//! [`generate_sites`] generates for the frames alone: one function per
//! (activation, call), found through a table of the program. The function
//! resumes only its own frame. It takes the results of the call it stopped
//! at, or the exception that call threw, and when it is done it hands its own
//! to its saved caller's function in the same way ([`peel`]'s `Shape`). A
//! program built before `kandelo.continuation-resume.v2` gets functions that
//! resume every saved frame, each calling the next.
//!
//! The layout of the generated module is the contract in
//! `wasm_posix_program_abi::abi::WPK_FORK_RESUME_GENERATED_*`. See
//! `docs/plans/2026-12-18-on-demand-fork-resume-design.md`.
//!
//! WHY no_std: the same library runs natively (Wasmtime hosts, tests) and as
//! a Wasm module in each process worker of Kandelo's JavaScript hosts.
#![no_std]

extern crate alloc;

pub mod callable;
mod landing;
pub mod map;
mod module;
mod peel;
mod program;
pub mod validate;

pub use landing::Landings;
pub use module::{Generated, Site, cursor_import, generate, generate_sites, program_module, split};
pub use program::{Program, Sections, Source};
pub use wasmparser::ValType;
