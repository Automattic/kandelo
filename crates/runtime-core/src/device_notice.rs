//! What the kernel tells the host about its devices.
//!
//! A host asks a device for something that ends later: an offer of clipboard
//! text, the desktop's next selection. The kernel queues one notice when it
//! ends and raises a wake record, so the host collects it in the kernel entry
//! that is already draining records, without polling and without an extra
//! call per syscall. Layout: [`wasm_posix_shared::device_notice_wire`].

extern crate alloc;

use alloc::vec::Vec;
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

struct Queue(UnsafeCell<Vec<DeviceNotice>>);
// SAFETY: the kernel is entered by one caller at a time. Tests that touch a
// device hold that device's lock.
unsafe impl Sync for Queue {}

static QUEUE: Queue = Queue(UnsafeCell::new(Vec::new()));

pub fn push(kind: u32, id: u32, status: i32) {
    // SAFETY: see `Queue`.
    unsafe { &mut *QUEUE.0.get() }.push(DeviceNotice { kind, id, status });
    crate::wakeup::push_device_notice();
}

/// The oldest `max` notices. The rest stay queued in order.
pub fn take(max: usize) -> Vec<DeviceNotice> {
    // SAFETY: see `Queue`.
    let queue = unsafe { &mut *QUEUE.0.get() };
    let count = max.min(queue.len());
    queue.drain(..count).collect()
}
