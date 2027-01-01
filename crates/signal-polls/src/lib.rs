//! Signal polls for programs that compute.
//!
//! A program receives a caught signal when it makes a system call. This pass
//! adds polls to a linked program, so that one that only computes receives
//! them too. The kernel clears the thread's *poll word*
//! (`wasm_posix_program_abi::program_extensions::signal_poll_v1`) when it has
//! something for the thread, and a poll that finds it clear calls libc's
//! `__kandelo_signal_poll`, which makes an ordinary system call.
//!
//! Every endless computation passes a poll: each pass through a loop does,
//! and each cycle of calls (`retirement_checks::graph`).
//!
//! Functions that use the syscall channel get none, and neither do the
//! functions they call: a system call in the middle of another's preparation
//! would overwrite it. Neither does the start function, which runs before
//! libc is ready.
//!
//! The pass runs on what the linker wrote, before `wasm-fork-instrument`: a
//! handler may fork, so the instrumenter has to see the polls.

mod emit;
mod passes;
mod scan;

use stack_check::OffsetMap;

/// A program with polls.
#[derive(Debug)]
pub struct Polled {
    pub module: Vec<u8>,
    /// Where the input's code bytes moved to.
    pub offsets: OffsetMap,
    /// Why the input's DWARF was removed instead of moved with the code.
    pub dwarf_removed: Option<String>,
    pub polls: usize,
    /// Functions with loops that stay without a poll, because a handler that
    /// leaves with `siglongjmp` could not reach the `sigsetjmp` in the same
    /// function from there.
    pub outside_setjmp: Vec<String>,
}

/// Add polls to the linked program `module`.
pub fn add_polls(module: &[u8]) -> Result<Polled, String> {
    let scanned = scan::scan(module)?;
    emit::emit(module, &scanned)
}

#[cfg(test)]
mod tests;
