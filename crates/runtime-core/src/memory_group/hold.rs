//! References that keep a kernel-created memory group alive without being
//! members of it: an open group descriptor, a process's exec memory group,
//! and an exec that committed into the group but has not been admitted yet.
//!
//! Every holder of one group shares one reference-counted object, so `dup`,
//! `fork`, `posix_spawn` and `SCM_RIGHTS` need no explicit accounting:
//! cloning the holder shares it and dropping the last clone releases the
//! group. The ledger reads "is this group held" from the object's count and
//! is asked to settle lifetimes when the last holder goes.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use core::cell::RefCell;
use core::fmt;

use super::MemoryGroupId;

struct Inner {
    group: u32,
}

/// One reference to a group. Cloning shares the same reference object.
#[derive(Clone)]
pub struct GroupHold(Rc<Inner>);

impl fmt::Debug for GroupHold {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GroupHold(#{})", self.0.group)
    }
}

impl PartialEq for GroupHold {
    fn eq(&self, other: &Self) -> bool {
        self.0.group == other.0.group
    }
}
impl Eq for GroupHold {}

struct Live {
    holds: BTreeMap<u32, Weak<Inner>>,
    settle: bool,
}

#[cfg(not(test))]
struct LiveCell(RefCell<Live>);
#[cfg(not(test))]
unsafe impl Sync for LiveCell {}
#[cfg(not(test))]
static LIVE: LiveCell = LiveCell(RefCell::new(Live { holds: BTreeMap::new(), settle: false }));
#[cfg(test)]
std::thread_local! {
    static LIVE: RefCell<Live> = const { RefCell::new(Live { holds: BTreeMap::new(), settle: false }) };
}

/// For destructors: a test thread's storage may already be torn down when
/// its last objects drop at thread exit; nothing is left to update then.
fn with_live_on_drop(f: impl FnOnce(&mut Live)) {
    #[cfg(not(test))]
    { f(&mut LIVE.0.borrow_mut()) }
    #[cfg(test)]
    { let _ = LIVE.try_with(|live| f(&mut live.borrow_mut())); }
}

fn with_live<R>(f: impl FnOnce(&mut Live) -> R) -> R {
    #[cfg(not(test))]
    { f(&mut LIVE.0.borrow_mut()) }
    #[cfg(test)]
    { LIVE.with(|live| f(&mut live.borrow_mut())) }
}

/// How the kernel asks its host for a later entry, installed once by the
/// kernel crate. A group's last member retires through host-called exports
/// with no syscall after it, and its last holder can drop anywhere, so the
/// request for a lifetime pass asks for that entry itself instead of relying
/// on which call happens to come next. Zero is "none": native tests settle
/// explicitly.
static SETTLE_WAKER: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Install the function that asks the host for a background step. It is
/// called from inside kernel calls and must only record the request.
pub fn set_settle_waker(waker: fn()) {
    SETTLE_WAKER.store(waker as usize, core::sync::atomic::Ordering::Relaxed);
}

fn wake_for_settle() {
    let waker = SETTLE_WAKER.load(core::sync::atomic::Ordering::Relaxed);
    if waker != 0 {
        // SAFETY: the only writer stores a valid `fn()`.
        let waker: fn() = unsafe { core::mem::transmute(waker) };
        waker();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let group = self.group;
        with_live_on_drop(|live| {
            live.holds.remove(&group);
            live.settle = true;
        });
        wake_for_settle();
    }
}

impl GroupHold {
    /// A reference to `group`, shared with every existing holder of it.
    /// The caller has already resolved `group` in the ledger.
    pub(crate) fn acquire(group: MemoryGroupId) -> Self {
        let raw = group.as_raw();
        with_live(|live| {
            if let Some(existing) = live.holds.get(&raw).and_then(Weak::upgrade) {
                return GroupHold(existing);
            }
            let inner = Rc::new(Inner { group: raw });
            live.holds.insert(raw, Rc::downgrade(&inner));
            GroupHold(inner)
        })
    }

    /// The live reference to the group with this raw id, if anything holds
    /// it (fork reconstruction of a descriptor or an exec memory group).
    pub fn lookup(raw: u32) -> Option<Self> {
        with_live(|live| live.holds.get(&raw).and_then(Weak::upgrade)).map(GroupHold)
    }

    /// The raw id of the group this reference names.
    pub fn raw_group(&self) -> u32 {
        self.0.group
    }
}

/// Whether a descriptor or an exec reference names this group.
pub(crate) fn held(raw: u32) -> bool {
    with_live(|live| live.holds.get(&raw).is_some_and(|weak| weak.strong_count() > 0))
}

/// Ask for a lifetime pass at the next kernel boundary.
pub(crate) fn request_settle() {
    with_live(|live| live.settle = true);
    wake_for_settle();
}

/// Whether a holder or a member went away since the last pass. Reading
/// clears the request.
pub fn take_settle_request() -> bool {
    with_live(|live| core::mem::take(&mut live.settle))
}
