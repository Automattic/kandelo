//! The list of the shared libraries that a process has loaded, as the kernel
//! and the process's Workers exchange it (`runtime_core::libraries`,
//! `host/src/program/process-libraries.ts`).
//!
//! A Worker sends `extension_requests::LIBRARIES` on its own channel:
//! `(buffer, size, op, argument, after)`. All numbers are little-endian. It holds
//! the process's lock for libraries over all requests that belong together.
//!
//! A generation counts the changes. The one in which a library was added is its
//! number. A library never changes, and no other one of the process gets its
//! number, though libc's record of another may come to the same address.

/// The most that one request carries, and so the longest change of the table.
pub const CHUNK_BYTES: usize = 32 * 1024;

pub mod op {
    /// Copy from byte `argument` what a Worker at generation `after` lacks into
    /// the buffer: the header, the numbers of all libraries (u64 each), the
    /// libraries that are newer, then the changes of the table that are. Returns
    /// how many bytes that is; fewer than `size` is the end. A library of the
    /// Worker's whose number is not there is gone.
    pub const READ: u32 = 1;
    /// Add the library in the buffer. Writes [`super::answer`].
    pub const ADD: u32 = 2;
    /// Take away library `argument`. Writes [`super::answer`].
    pub const REMOVE: u32 = 3;
    /// Append the table change in the buffer. Its generation is written into it.
    /// `ENOSPC` when there are too many: then save the whole table.
    pub const CHANGE: u32 = 4;
    /// The whole table was saved at address `argument`: drop all changes. Writes
    /// [`super::answer`].
    pub const SAVE: u32 = 5;
}

/// What the kernel writes over the buffer of a request that changes the list.
pub mod answer {
    pub const GENERATION: usize = 0;
    /// Where the whole table was saved before, or 0.
    pub const TABLE: usize = 8;
    /// 1 if the program changed the table since it started, or 0.
    pub const TABLE_CHANGED: usize = 16;
    pub const BYTES: usize = 24;
}

/// The header of what `op::READ` copies.
pub mod header {
    pub const GENERATION: usize = 0;
    /// The saved table, or 0, and the generation in which it was saved.
    pub const TABLE: usize = 8;
    pub const TABLE_GENERATION: usize = 16;
    /// How many numbers, libraries and changes follow.
    pub const NUMBERS: usize = 24;
    pub const LIBRARIES: usize = 28;
    pub const CHANGES: usize = 32;
    pub const BYTES: usize = 40;
}

/// A library. All fields but the last are u64.
pub mod library {
    /// 0 in `op::ADD`.
    pub const NUMBER: usize = 0;
    /// libc's record of it (libc/glue/dlopen.c), which has its name, what it
    /// needs and what its imports are bound to, and libc's number in that record.
    /// Every Worker takes these from there.
    pub const RECORD: usize = 8;
    pub const RECORD_GENERATION: usize = 16;
    pub const MEMORY: usize = 24;
    pub const TABLE: usize = 32;
    /// The thread-local block of the thread that loaded it, or 0.
    pub const TLS: usize = 40;
    /// The mapping that its memory is in, or 0.
    pub const MAPPING: usize = 48;
    pub const MAPPING_BYTES: usize = 56;
    /// Where the library's bytes are in the process's memory, for a Worker that
    /// has no image of it; or 0.
    pub const STORED: usize = 64;
    pub const STORED_BYTES: usize = 72;
    /// The SHA-256 of its bytes, which names its image.
    pub const IMAGE: usize = 80;
    pub const BYTES: usize = 112;
}

/// A change of a table: from `START` on, it has these functions. One entry of
/// [`change::RUN_BYTES`] for each run of slots follows: how many (u64), then the
/// number for `fork` of the library that has the function, and the function's in
/// it, plus one. A run of empty slots has 0 there.
pub mod change {
    pub const GENERATION: usize = 0;
    /// Of the whole change (u32).
    pub const LENGTH: usize = 8;
    /// The table: the library that has it, and its number there.
    pub const ACTIVATION: usize = 16;
    pub const OWNER: usize = 20;
    pub const START: usize = 24;
    pub const TABLE_LENGTH: usize = 32;
    pub const BYTES: usize = 40;
    pub const RUN_BYTES: usize = 16;
}

/// A process that has this many libraries gets `ENOMEM` for another: the
/// kernel's memory is everybody's, and never shrinks.
pub const MAX_LIBRARIES: usize = 16 * 1024;

/// More changes than this are not kept: the whole table is saved.
pub const MAX_CHANGES: usize = 256;
pub const MAX_CHANGE_BYTES: usize = 1024 * 1024;
