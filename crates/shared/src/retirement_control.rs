//! How a thread of a memory group gives back what it had, once its Worker is
//! gone. A whole program goes through `group_place`.
pub mod command {
    pub const BEGIN_THREAD: u32 = 2;
    pub const POLL: u32 = 3;
    pub const PLATFORM_DETACHED: u32 = 4;
    pub const ACK: u32 = 5;
    pub const BIND_REFERENCES: u32 = 12;
    pub const BEGIN_REFERENCES: u32 = 13;
    pub const REFERENCES_DETACHED: u32 = 14;
    pub const WORKER_FENCE: u32 = 15;
    pub const NATIVE_JOIN: u32 = 16;
    pub const SEALED_ABSENCE: u32 = 17;
    pub const WORKER_CONTAINED: u32 = 18;
}
pub const DETACH_PLATFORM: u32 = 14;
pub const DETACH_REFERENCES: u32 = 17;

pub const CONTAIN_WORKER: u32 = 18;
pub const WORKER_JOINED: u32 = 1;

pub const NATIVE_JOIN_CAPABILITY: u32 = 1;
pub const STOP_ACCEPTED: u32 = 2;

/// Scalar-only preparation transport. These messages never carry guest memory.
pub const WORKER_MESSAGES: &[(&str, &str)] = &[
    ("prepare", "kandelo.memory-group.worker-prepare.v3"),
    ("ready", "kandelo.memory-group.worker-ready.v3"),
    ("launch", "kandelo.memory-group.worker-launch.v3"),
    ("cancel", "kandelo.memory-group.worker-cancel.v3"),
];
