//! What `kernel_group_place_reserve` tells a host. Program ABI has no part in
//! it.

/// 64-bit words: the program's generation, the number of the group's memory
/// (`host_group_memory_create`), then a [`crate::process_layout_contract`] record.
pub const LAYOUT_OFFSET: usize = 2 * 8;
pub const RESERVED_BYTES: usize = LAYOUT_OFFSET + crate::process_layout_contract::RECORD_BYTES as usize;
