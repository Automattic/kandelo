//! What the kernel tells the host about its devices.
//!
//! A host asks a device for something that ends later, such as an offer of
//! clipboard text, or acts on a device's state, such as sound that starts. The
//! kernel queues one notice and raises a wake record, so the host collects it in the kernel entry
//! that is already draining records, without polling and without an extra
//! call per syscall. Layout: [`wasm_posix_shared::device_notice_wire`].

extern crate alloc;

use alloc::vec::Vec;
#[cfg(not(test))]
use core::cell::UnsafeCell;

use wasm_posix_shared::device_notice_wire as wire;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceNotice {
    pub kind: u32,
    pub id: u32,
    pub status: i32,
}

impl DeviceNotice {
    pub fn encode(self) -> [u8; wire::RECORD_BYTES] {
        let mut record = [0; wire::RECORD_BYTES];
        record[wire::KIND_OFFSET..][..4].copy_from_slice(&self.kind.to_le_bytes());
        record[wire::ID_OFFSET..][..4].copy_from_slice(&self.id.to_le_bytes());
        record[wire::STATUS_OFFSET..][..4].copy_from_slice(&self.status.to_le_bytes());
        record
    }
}

#[cfg(not(test))]
struct Queue(UnsafeCell<Vec<DeviceNotice>>);
// SAFETY: the kernel is entered by one caller at a time.
#[cfg(not(test))]
unsafe impl Sync for Queue {}
#[cfg(not(test))]
static QUEUE: Queue = Queue(UnsafeCell::new(Vec::new()));

// Native unit tests run in parallel; give each its own queue.
#[cfg(test)]
std::thread_local! {
    static TEST_QUEUE: core::cell::RefCell<Vec<DeviceNotice>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

fn with_queue<R>(f: impl FnOnce(&mut Vec<DeviceNotice>) -> R) -> R {
    #[cfg(test)]
    return TEST_QUEUE.with(|queue| f(&mut queue.borrow_mut()));
    // SAFETY: see `Queue`.
    #[cfg(not(test))]
    f(unsafe { &mut *QUEUE.0.get() })
}

pub fn push(kind: u32, id: u32, status: i32) {
    with_queue(|queue| queue.push(DeviceNotice { kind, id, status }));
    crate::wakeup::push_device_notice();
}

/// [`push`] unless the host has yet to collect the same notice.
pub fn push_once(kind: u32, id: u32) {
    let notice = DeviceNotice { kind, id, status: 0 };
    if !with_queue(|queue| queue.contains(&notice)) {
        push(kind, id, 0);
    }
}

pub fn is_empty() -> bool {
    with_queue(|queue| queue.is_empty())
}

/// The oldest `max` notices. The rest stay queued in order.
pub fn take(max: usize) -> Vec<DeviceNotice> {
    with_queue(|queue| {
        let count = max.min(queue.len());
        queue.drain(..count).collect()
    })
}
