//! Kernel-host operation driver. Guest programs do not consume these records.
use crate::{Errno, memory_group::ReceiptRecord};

pub const REQUEST_BYTES: usize = 384;
pub const REPLY_BYTES: usize = 512;
pub const PAYLOAD_BYTES: usize = 320;
pub const REQUEST_FIELDS: &[(&str, usize)] = &[
    ("kind", 0),
    ("syscall", 4),
    ("args", 8),
    ("reservedTask", 56),
    ("reserved", 60),
    ("payload", 64),
];
pub const REPLY_FIELDS: &[(&str, usize)] = &[
    ("effect", 0),
    ("flags", 4),
    ("operation", 8),
    ("value", 16),
    ("errno", 24),
    ("delay", 28),
    ("waitToken", 32),
    ("waitAddress", 40),
    ("waitExpected", 44),
    ("receipt", 48),
    ("storage", 80),
    ("payloadBytes", 160),
    ("length", 164),
    ("payload", 168),
];
pub mod command {
    pub const BEGIN: u32 = 1;
    pub const POLL: u32 = 2;
    pub const CANCEL: u32 = 3;
    pub const ACK: u32 = 4;
}
pub mod kind {
    pub const MAPPING: u32 = 1;
    pub const OWNED_MAPPING: u32 = 3;
    pub const FORK: u32 = 5;
    /// Make a thread, up to its Worker. The reply then has `THREAD_LAUNCH`.
    pub const CLONE: u32 = 6;
}
pub mod effect {
    pub const COMPLETE: u32 = 1;
    pub const WAIT_NATIVE: u32 = 2;
    pub const YIELD: u32 = 3;
    pub const WAIT_OPERATION: u32 = 4;
    /// Make the child of `fork`, hand it over to its launch, or remove it. The
    /// kernel does each in the same entry (`ProcessTable::drive_group_fork`).
    pub const KERNEL_FORK_MAKE: u32 = 11;
    pub const KERNEL_FORK_LAUNCH: u32 = 12;
    pub const KERNEL_FORK_REMOVE: u32 = 14;
}
pub mod flags {
    pub const DELIVER: u32 = 1;
    pub const OWNED_PACKET: u32 = 2;
    /// The operation made a thread, which starts as any other. The payload says
    /// how, as `thread_slot_contract` lays it out, and the storage record what
    /// its Worker needs of the group's memory.
    pub const THREAD_LAUNCH: u32 = 16;
}
pub const TRANSPORT_GONE: u32 = 1 << 31;

#[derive(Clone, Copy)]
pub struct Request {
    pub kind: u32,
    pub syscall: u32,
    pub args: [u64; 6],
}
impl Request {
    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() != REQUEST_BYTES || bytes[60..64] != [0; 4] {
            return Err(Errno::EINVAL);
        }
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        let request = Self {
            kind: word(0),
            syscall: word(4),
            args: core::array::from_fn(|at| {
                u64::from_le_bytes(bytes[8 + at * 8..16 + at * 8].try_into().unwrap())
            }),
        };
        if !matches!(
            request.kind,
            kind::MAPPING | kind::OWNED_MAPPING | kind::FORK | kind::CLONE
        ) || word(56) != 0
            || request.kind != kind::OWNED_MAPPING && bytes[64..].iter().any(|byte| *byte != 0)
        {
            return Err(Errno::EINVAL);
        }
        Ok(request)
    }
}

pub struct Reply {
    pub effect: u32,
    pub flags: u32,
    pub operation: u64,
    pub value: i64,
    pub errno: u32,
    pub delay: u32,
    pub wait_token: u64,
    pub wait_address: u32,
    pub wait_expected: u32,
    pub receipt: ReceiptRecord,
    pub storage: [u8; 80],
    pub payload: [u8; PAYLOAD_BYTES],
    pub payload_bytes: u32,
    pub length: u32,
}
impl Reply {
    pub fn new(receipt: ReceiptRecord, operation: u64, effect: u32) -> Self {
        Self {
            effect,
            flags: flags::DELIVER,
            operation,
            value: 0,
            errno: 0,
            delay: 0,
            wait_token: 0,
            wait_address: 0,
            wait_expected: 0,
            receipt,
            storage: [0; 80],
            payload: [0; PAYLOAD_BYTES],
            payload_bytes: 0,
            length: 0,
        }
    }
    pub fn encode(&self, bytes: &mut [u8]) -> Result<(), Errno> {
        if bytes.len() != REPLY_BYTES || self.payload_bytes as usize > PAYLOAD_BYTES {
            return Err(Errno::EINVAL);
        }
        bytes.fill(0);
        for (at, value) in [
            (0, self.effect),
            (4, self.flags),
            (24, self.errno),
            (28, self.delay),
            (40, self.wait_address),
            (44, self.wait_expected),
            (160, self.payload_bytes),
            (164, self.length),
        ] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[8..16].copy_from_slice(&self.operation.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.value.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.wait_token.to_le_bytes());
        self.receipt.encode(&mut bytes[48..80])?;
        bytes[80..160].copy_from_slice(&self.storage);
        bytes[168..168 + self.payload_bytes as usize]
            .copy_from_slice(&self.payload[..self.payload_bytes as usize]);
        Ok(())
    }
}

pub const COMMANDS: &[(&str, u32)] = &[
    ("begin", command::BEGIN),
    ("poll", command::POLL),
    ("cancel", command::CANCEL),
    ("ack", command::ACK),
];

pub const DRIVER_EFFECTS: &[(&str, u32)] = &[
    ("complete", effect::COMPLETE),
    ("native", effect::WAIT_NATIVE),
    ("yield", effect::YIELD),
    ("operation", effect::WAIT_OPERATION),
];
