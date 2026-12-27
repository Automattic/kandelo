//! Kernel-host operation driver. Guest programs do not consume these records.
use crate::{Errno, memory_group::ReceiptRecord};
pub mod layout;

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
    pub const THREAD_BOUND: u32 = 5;
    pub const THREAD_DETACHED: u32 = 6;
    pub const THREAD_BINDING_FAILED: u32 = 22;
    pub const THREAD_BINDING_NO_MEMORY: u32 = 23;
    pub const THREAD_BINDING_ENTER: u32 = 24;
    pub const THREAD_NATIVE_POLL: u32 = 25;
    pub const THREAD_NATIVE_ENTERED: u32 = 26;
    pub const THREAD_NATIVE_COMPLETED: u32 = 27;
    pub const THREAD_NATIVE_FAILED: u32 = 28;
    pub const THREAD_NATIVE_TIMEOUT: u32 = 29;
    pub const THREAD_NATIVE_PROTOCOL_FAILED: u32 = 30;
    pub const THREAD_NATIVE_NO_MEMORY: u32 = 31;
    pub const THREAD_NATIVE_CONSTRUCTOR_UNKNOWN: u32 = 32;
    pub const THREAD_NATIVE_VALIDATE: u32 = 33;
    pub const THREAD_NATIVE_NOT_APPLIED: u32 = 34;
    pub const THREAD_SETUP_FAILED: u32 = 35;
    pub const THREAD_SETUP_NO_MEMORY: u32 = 36;
    pub const THREAD_SETUP_UNAVAILABLE: u32 = 37;
}
pub mod kind {
    pub const MAPPING: u32 = 1;
    pub const OWNED_MAPPING: u32 = 3;
    pub const FORK: u32 = 5;
    /// Complete clone operation, opened before the kernel allocates its task.
    pub const CLONE: u32 = 6;
    pub const fn is_thread(value: u32) -> bool {
        value == CLONE
    }
}
pub mod effect {
    pub const COMPLETE: u32 = 1;
    pub const WAIT_NATIVE: u32 = 2;
    pub const YIELD: u32 = 3;
    pub const WAIT_OPERATION: u32 = 4;
    pub const PREPARE_THREAD_BINDING: u32 = 5;
    pub const DETACH_THREAD_BINDING: u32 = 6;
    pub const KERNEL_THREAD_EXIT: u32 = 7;
    /// Make the child of `fork`, hand it over to its launch, or remove it. The
    /// kernel does each in the same entry (`ProcessTable::drive_group_fork`).
    pub const KERNEL_FORK_MAKE: u32 = 11;
    pub const KERNEL_FORK_LAUNCH: u32 = 12;
    pub const KERNEL_FORK_REMOVE: u32 = 14;
    pub const THREAD_LAUNCH: u32 = 13;
    pub const THREAD_OBJECTS: u32 = 44;
    pub const THREAD_BIND: u32 = 45;
    pub const THREAD_CONNECT: u32 = 46;
    pub const THREAD_START: u32 = 47;
    pub const THREAD_READY: u32 = 48;
    pub const THREAD_RUNTIME: u32 = 49;
    pub const THREAD_DELIVER: u32 = 50;
    pub const THREAD_CANCEL_NATIVE: u32 = 51;
    pub const THREAD_CONTAIN: u32 = 52;
    pub const THREAD_REFERENCES: u32 = 53;
    pub const THREAD_DISPOSE: u32 = 54;
    pub const THREAD_SUCCEEDED: u32 = 55;
    pub const THREAD_FAILED: u32 = 56;
    pub const THREAD_FATAL: u32 = 57;
}
pub mod flags {
    pub const DELIVER: u32 = 1;
    pub const OWNED_PACKET: u32 = 2;
    pub const THREAD_RETIRED: u32 = 8;
    pub const THREAD_EXECUTION: u32 = 16;
    pub const NATIVE_EXECUTE: u32 = 32;
    pub const NATIVE_PENDING: u32 = 64;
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
    ("threadBound", command::THREAD_BOUND),
    ("threadDetached", command::THREAD_DETACHED),
    ("threadBindingFailed", command::THREAD_BINDING_FAILED),
    ("threadBindingNoMemory", command::THREAD_BINDING_NO_MEMORY),
    ("threadBindingEnter", command::THREAD_BINDING_ENTER),
    ("threadNativePoll", command::THREAD_NATIVE_POLL),
    ("threadNativeEntered", command::THREAD_NATIVE_ENTERED),
    ("threadNativeCompleted", command::THREAD_NATIVE_COMPLETED),
    ("threadNativeFailed", command::THREAD_NATIVE_FAILED),
    ("threadNativeTimeout", command::THREAD_NATIVE_TIMEOUT),
    ("threadNativeProtocolFailed", command::THREAD_NATIVE_PROTOCOL_FAILED),
    ("threadNativeNoMemory", command::THREAD_NATIVE_NO_MEMORY),
    ("threadNativeConstructorUnknown", command::THREAD_NATIVE_CONSTRUCTOR_UNKNOWN),
    ("threadNativeValidate", command::THREAD_NATIVE_VALIDATE),
    ("threadNativeNotApplied", command::THREAD_NATIVE_NOT_APPLIED),
    ("threadSetupFailed", command::THREAD_SETUP_FAILED),
    ("threadSetupNoMemory", command::THREAD_SETUP_NO_MEMORY),
    ("threadSetupUnavailable", command::THREAD_SETUP_UNAVAILABLE),
];

pub const DRIVER_EFFECTS: &[(&str, u32)] = &[
    ("complete", effect::COMPLETE),
    ("native", effect::WAIT_NATIVE),
    ("yield", effect::YIELD),
    ("operation", effect::WAIT_OPERATION),
    ("prepareThreadBinding", effect::PREPARE_THREAD_BINDING),
    ("threadLaunch", effect::THREAD_LAUNCH),
    ("threadObjects", effect::THREAD_OBJECTS),
    ("threadBind", effect::THREAD_BIND),
    ("threadConnect", effect::THREAD_CONNECT),
    ("threadStart", effect::THREAD_START),
    ("threadReady", effect::THREAD_READY),
    ("threadRuntime", effect::THREAD_RUNTIME),
    ("threadDeliver", effect::THREAD_DELIVER),
    ("threadCancelNative", effect::THREAD_CANCEL_NATIVE),
    ("threadContain", effect::THREAD_CONTAIN),
    ("threadReferences", effect::THREAD_REFERENCES),
    ("threadDispose", effect::THREAD_DISPOSE),
    ("threadSucceeded", effect::THREAD_SUCCEEDED),
    ("threadFailed", effect::THREAD_FAILED),
    ("threadFatal", effect::THREAD_FATAL),
    ("detachThreadBinding", effect::DETACH_THREAD_BINDING),
];

pub const NATIVE_EVENT_RECORD_LIMIT: u32 = 64;
