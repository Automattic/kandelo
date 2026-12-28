//! Pipes whose other end is outside the machine.
//!
//! The kernel itself reads and writes the far end of a host's request to a
//! server ([`crate::host_request`]) and of a connection to another machine
//! ([`crate::session`]). It does so when a program has changed the pipe, which
//! it learns here.

use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicBool, Ordering};

use wasm_posix_shared::device_notice_wire::KIND_HOST_REQUEST;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// A host's request, by its number.
    Request(u32),
    Session,
}

/// A pipe, and `WAKE_READABLE` or `WAKE_WRITABLE`.
type Change = (usize, u8);

static OWNERS: spin::Mutex<BTreeMap<(u32, u8), Owner>> = spin::Mutex::new(BTreeMap::new());
/// Whether there is any owner: the wake hook's fast path.
static WATCHING: AtomicBool = AtomicBool::new(false);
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

/// `crate::wakeup::push` saw a change of a pipe.
#[inline]
pub fn on_wake(pipe: u32, change: u8) {
    if !WATCHING.load(Ordering::Relaxed) {
        return;
    }
    let owner = OWNERS.lock().get(&(pipe, change)).copied();
    match owner {
        Some(Owner::Request(id)) => crate::device_notice::push_once(KIND_HOST_REQUEST, id),
        Some(Owner::Session) => mark_session(),
        None => {}
    }
}

/// The session has something to do. It does so when the kernel next settles,
/// for which this asks if the call is not in the kernel's own Worker.
#[inline]
pub fn mark_session() {
    if SESSION_USED.load(Ordering::Relaxed) && !SESSION_DUE.swap(true, Ordering::Relaxed) {
        crate::wakeup::push_device_notice();
    }
}

pub fn begin_session() {
    SESSION_USED.store(true, Ordering::Relaxed);
    mark_session();
}

pub fn take_session_due() -> bool {
    SESSION_DUE.load(Ordering::Relaxed) && SESSION_DUE.swap(false, Ordering::Relaxed)
}
