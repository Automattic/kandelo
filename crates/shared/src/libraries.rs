//! The list of the shared libraries that a process has loaded, as the kernel
//! and the process's Workers exchange it (`runtime_core::libraries`,
//! `host/src/program/process-libraries.ts`).
//!
//! A Worker sends `extension_requests::LIBRARIES` on its own channel:
//! `(buffer, size, op, argument, after)`. All numbers are little-endian, and
//! every record is a multiple of 8 bytes long and begins with its length and
//! its kind, both u32.

/// The most that one request carries, and so the longest record.
pub const CHUNK_BYTES: usize = 32 * 1024;

pub mod op {
    /// Copy the list from byte `argument` into the buffer: the header, the
    /// records, then the table changes of generations later than `after`.
    /// Returns how many bytes that is; fewer than `size` is the end.
    ///
    /// The Worker holds the process's lock for libraries over all its requests,
    /// so they belong to one generation.
    pub const READ: u32 = 1;
    /// Tell a part of a new list of libraries: the records in the buffer come
    /// after the `after` records told before. With 0 a new list begins, and what
    /// was told before is dropped. A length of 0 ends the records.
    pub const PUT: u32 = 2;
    /// Tell its last part, or all of it, and make it the list. `argument` is the
    /// next handle. Writes two u64 into the buffer: the generation, and 1 if the
    /// program changed the table, or 0.
    pub const COMMIT: u32 = 3;
    /// Append the table change in the buffer. Its generation is written into it.
    /// `ENOSPC` when there are too many: then save the whole table.
    pub const CHANGE: u32 = 4;
    /// The whole table was saved at address `argument`: drop all changes. Writes
    /// the generation and the address of the table saved before, or 0 (two u64).
    pub const SAVE: u32 = 5;
}

pub mod kind {
    pub const LIBRARY: u32 = 1;
    /// A `dlopen` that waits for the program to run a start entry.
    pub const OPENING: u32 = 2;
    pub const CHANGE: u32 = 3;
}

/// The header of what `op::READ` copies.
pub mod header {
    pub const GENERATION: usize = 0;
    pub const NEXT_HANDLE: usize = 8;
    /// The saved table, or 0, and the generation in which it was saved.
    pub const TABLE: usize = 16;
    pub const TABLE_GENERATION: usize = 24;
    /// How many records and changes follow.
    pub const RECORDS: usize = 32;
    pub const CHANGES: usize = 36;
    pub const BYTES: usize = 40;
}

/// [`kind::LIBRARY`]. The name follows, then the names of the libraries whose
/// symbols it got at run time, each after its length (u32), then zeros up to a
/// multiple of 8, then its mappings: four u64 each, the address and size that
/// the library uses and those of the mapping. A name may have zeros in it.
pub mod library {
    /// u32
    pub const NAME_BYTES: usize = 8;
    pub const PROVIDERS_BYTES: usize = 12;
    pub const MAPPINGS: usize = 16;
    pub const FLAGS: usize = 20;
    /// Its number for `fork`, its handle and how often it is open, or 0. The
    /// handle, the count and the flags are for programs with loader version 1 or
    /// 2, and go with ABI 57: from version 3 on, libc keeps them.
    pub const ACTIVATION: usize = 24;
    pub const HANDLE: usize = 28;
    pub const REFERENCES: usize = 32;
    /// The `dlopen` that waits for a start entry of this library, which one, and
    /// its place in the table; or 0.
    pub const OPENING: usize = 36;
    pub const STAGE: usize = 40;
    /// u64
    pub const ENTRY: usize = 48;
    pub const MEMORY: usize = 56;
    pub const TABLE: usize = 64;
    pub const TLS: usize = 72;
    /// Where the library's bytes are in the process's memory, for a Worker that
    /// has no image of it; or 0.
    pub const STORED: usize = 80;
    pub const STORED_BYTES: usize = 88;
    /// The SHA-256 of its bytes, which names its image.
    pub const IMAGE: usize = 96;
    pub const BYTES: usize = 128;

    pub const FLAG_GLOBAL: u32 = 1;
    /// A `dlopen` with `RTLD_GLOBAL` chose it.
    pub const FLAG_GLOBAL_ROOT: u32 = 2;
    pub const FLAGS_KNOWN: u32 = FLAG_GLOBAL | FLAG_GLOBAL_ROOT;
}

/// [`kind::OPENING`]. The name follows, then zeros.
pub mod opening {
    pub const NAME_BYTES: usize = 8;
    pub const TOKEN: usize = 12;
    /// `library::FLAG_GLOBAL`, or 0.
    pub const FLAGS: usize = 16;
    pub const STORED: usize = 24;
    pub const STORED_BYTES: usize = 32;
    pub const IMAGE: usize = 40;
    pub const BYTES: usize = 72;
}

/// [`kind::CHANGE`]: from `START` on, a table has these functions. One entry of
/// [`RUN_BYTES`] for each run of slots follows: how many (u64), then the number
/// for `fork` of the library that has the function, and the function's in it,
/// plus one. A run of empty slots has 0 there.
pub mod change {
    pub const GENERATION: usize = 8;
    /// The table: the library that has it, and its number there.
    pub const ACTIVATION: usize = 16;
    pub const OWNER: usize = 20;
    pub const START: usize = 24;
    pub const TABLE_LENGTH: usize = 32;
    pub const BYTES: usize = 40;
    pub const RUN_BYTES: usize = 16;
}

/// The longest list. A program that has more libraries, or names of more than
/// this, gets `ENOMEM`: the kernel's memory is everybody's, and never shrinks.
/// 60 libraries need about 15 KiB.
pub const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;

/// More changes than this are not kept: the whole table is saved.
pub const MAX_CHANGES: usize = 256;
pub const MAX_CHANGE_BYTES: usize = 1024 * 1024;
