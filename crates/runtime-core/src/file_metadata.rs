//! Filesystem allocation units and preferred transfer sizes for stat.
use wasm_posix_shared::{WasmStat, mode};

/// Preferred transfer size for virtual regular files and memory files.
/// See docs/measurements/file-block-metadata.md for the syscall and buffer costs.
pub const REGULAR_IO_SIZE: u32 = 32768;
/// Preferred transfer size for virtual streams, devices and metadata.
pub const STREAM_IO_SIZE: u32 = 4096;

/// POSIX leaves the unit implementation-defined. Kandelo uses 512 bytes.
const ALLOCATION_UNIT: u64 = 512;

pub(crate) fn memory_blocks(materialized_bytes: u64) -> u64 {
    materialized_bytes.div_ceil(ALLOCATION_UNIT)
}

pub(crate) fn filesystem_blocks(blocks: u64, block_bytes: u64) -> u64 {
    blocks * (block_bytes / ALLOCATION_UNIT)
}

/// Apply the virtual I/O preference when the host supplies no native value.
pub fn complete_host_stat(mut stat: WasmStat) -> WasmStat {
    if stat.st_blksize == wasm_posix_shared::STAT_BLKSIZE_UNKNOWN {
        stat.st_blksize = if stat.st_mode & mode::S_IFMT == mode::S_IFREG {
            REGULAR_IO_SIZE
        } else {
            STREAM_IO_SIZE
        };
    }
    stat
}
