//! What an operation is asked for, and what it needs before it can go on.
use crate::{memory_group::ReplicaDescriptor, thread_create::ThreadLaunch};
use kandelo_shared::memory_group::ReceiptRecord;

/// The bytes of an owned resource's `ioctl` argument.
pub const PAYLOAD_BYTES: usize = 320;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `mmap`, `munmap`, `mprotect`, `mremap` or `brk`.
    Mapping,
    OwnedMapping,
    Fork,
    /// Make a thread, up to its Worker.
    Clone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// It is over.
    Complete,
    /// Wait for a word in the group's memory.
    WaitWord,
    /// Let others go on for `delay` milliseconds.
    Yield,
    /// Wait for room in the group, until its `MemoryGroups::room_changes` is no
    /// longer `wait_token`.
    WaitRoom,
    /// Wait for the earlier operation `wait_token` on the same program.
    WaitOperation,
    /// Make the child of `fork`, hand it over to its launch, or remove it
    /// (`ProcessTable::drive_group_fork`).
    ForkMake,
    ForkLaunch,
    ForkRemove,
}

#[derive(Clone, Copy)]
pub struct Request {
    pub kind: Kind,
    pub syscall: u32,
    pub args: [u64; 6],
}

/// Where an operation is. The result is that of the call, once it is over.
pub struct Step {
    pub effect: Effect,
    pub operation: u64,
    pub receipt: ReceiptRecord,
    pub value: i64,
    pub errno: u32,
    pub delay: u32,
    pub wait_token: u64,
    pub wait_address: u32,
    pub wait_expected: u32,
    /// The thread that a `clone` made, which starts as any other.
    pub thread: Option<(ThreadLaunch, ReplicaDescriptor)>,
    /// What the caller gets back in its argument.
    pub packet: Option<[u8; PAYLOAD_BYTES]>,
}

impl Step {
    pub fn new(receipt: ReceiptRecord, operation: u64, effect: Effect) -> Self {
        Self {
            effect,
            operation,
            receipt,
            value: 0,
            errno: 0,
            delay: 0,
            wait_token: 0,
            wait_address: 0,
            wait_expected: 0,
            thread: None,
            packet: None,
        }
    }
}
