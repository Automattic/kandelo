//! The programs that the owner of the computer starts
//! (`runtime_core::owner_program`): from the order to the launch.

use super::*;
use super::program_launch::{launch_for_owner, take_back};
use crate::owner_program::{self, Ordered};
use alloc::string::String;

/// Launch the program of request `id`, if there is one that can be launched
/// now. The host then makes a program report for what it has to do.
pub(super) fn go_on(id: u32) {
    let table = unsafe { &mut *PROCESS_TABLE.0.get() };
    match owner_program::with(|programs| programs.prepare(table, &mut WasmHostIO, id)) {
        None => {}
        Some((_, Ok(Ordered { pid, request }))) => launch_for_owner(id, pid, request),
        Some((pid, Err((error, reason)))) => refuse(id, pid, error, reason),
    }
}

/// The program of request `id` cannot run, and `pid` was made for it.
pub(super) fn refuse(id: u32, pid: u32, error: Errno, reason: String) {
    take_back(pid);
    owner_program::with(|programs| programs.refuse(id, error, reason));
}

/// Remove the processes of requests that ended before their programs ran. A
/// launch that is on its way finds its process gone.
pub(super) fn clean_up() {
    while let Some(pid) = owner_program::with(|programs| programs.next_left(&mut WasmHostIO)) {
        take_back(pid);
    }
}
