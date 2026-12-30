//! Pipes whose other end is outside the machine.
//!
//! The kernel itself reads and writes the far end of a host's request to a
//! server ([`crate::host_request`]), of a connection to another machine
//! ([`crate::session`]) and of one that the host carries
//! ([`crate::net_stream`]), and writes the owner's input to a program. It does so when a program has changed the pipe,
//! which it learns here.

use alloc::collections::{BTreeMap, BTreeSet};
use core::sync::atomic::{AtomicBool, Ordering};

use wasm_posix_shared::device_notice_wire::{KIND_HOST_REQUEST, KIND_MACHINE_REQUEST};

use crate::wakeup::{WAKE_READABLE, WAKE_WRITABLE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// A host's request, by its number.
    Request(u32),
    Session,
    /// A connection that the host carries, by its number.
    Host(u32),
    /// Standard input of a program, by the owner's request that waits to write
    /// more ([`crate::host_input`]).
    Input(u32),
}

/// A pipe, and `WAKE_READABLE` or `WAKE_WRITABLE`.
type Change = (usize, u8);

static OWNERS: spin::Mutex<BTreeMap<(u32, u8), Owner>> = spin::Mutex::new(BTreeMap::new());
/// Whether there is any owner: the wake hook's fast path.
static WATCHING: AtomicBool = AtomicBool::new(false);
/// The connections with the host that have something to do.
static HOST_DUE: spin::Mutex<BTreeSet<u32>> = spin::Mutex::new(BTreeSet::new());
static SESSION_DUE: AtomicBool = AtomicBool::new(false);
/// Whether this machine was ever in a session. Until then nothing is due.
static SESSION_USED: AtomicBool = AtomicBool::new(false);

pub fn watch(changes: [Change; 2], owner: Owner) {
    OWNERS.lock().extend(changes.map(|(pipe, change)| ((pipe as u32, change), owner)));
    WATCHING.store(true, Ordering::Relaxed);
}

pub fn unwatch(changes: [Change; 2]) {
    let mut owners = OWNERS.lock();
    for (pipe, change) in changes {
        owners.remove(&(pipe as u32, change));
    }
    WATCHING.store(!owners.is_empty(), Ordering::Relaxed);
}

/// `crate::wakeup::push` saw a change of a pipe. Returns whether the kernel
/// looks after the pipe itself, so that the host need not hear of it.
#[inline]
pub fn on_wake(pipe: u32, change: u8) -> bool {
    if !WATCHING.load(Ordering::Relaxed) {
        return false;
    }
    let (owner, ours) = {
        let owners = OWNERS.lock();
        let owner = owners.get(&(pipe, change)).copied();
        (owner, owner.is_some() || owners.contains_key(&(pipe, change ^ WAKE_READABLE ^ WAKE_WRITABLE)))
    };
    match owner {
        Some(Owner::Request(id)) => crate::device_notice::push_once(KIND_HOST_REQUEST, id),
        Some(Owner::Session) => mark_session(),
        Some(Owner::Host(token)) => mark_host(token),
        Some(Owner::Input(id)) => crate::device_notice::push_once(KIND_MACHINE_REQUEST, id),
        None => {}
    }
    ours
}

/// Whether the session is still due.
pub fn session_is_due() -> bool {
    SESSION_DUE.load(Ordering::Relaxed)
}

/// Whether some connection with the host is still due.
pub fn host_is_due() -> bool {
    !HOST_DUE.lock().is_empty()
}

/// The session has something to do. It does so when the kernel next settles,
/// for which this asks if the call is not in the kernel's own Worker.
#[inline]
pub fn mark_session() {
    if SESSION_USED.load(Ordering::Relaxed) && !SESSION_DUE.swap(true, Ordering::Relaxed) {
        crate::wakeup::push_device_notice();
    }
}

/// A connection with the host has something to do, when the kernel next
/// settles.
pub fn mark_host(token: u32) {
    let mut due = HOST_DUE.lock();
    if due.is_empty() {
        crate::wakeup::push_device_notice();
    }
    due.insert(token);
}

pub fn take_host_due() -> BTreeSet<u32> {
    core::mem::take(&mut *HOST_DUE.lock())
}

pub fn begin_session() {
    SESSION_USED.store(true, Ordering::Relaxed);
    mark_session();
}

pub fn take_session_due() -> bool {
    SESSION_DUE.load(Ordering::Relaxed) && SESSION_DUE.swap(false, Ordering::Relaxed)
}
