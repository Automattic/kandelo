//! KIFS v3 checks its superblocks, records, pages, file blocks and redo
//! journal with CRC32C. The check catches accidental corruption and torn
//! writes; it is not an authenticity check.
use wasm_posix_shared::Errno;

use super::BLOCK_BYTES;

/// The disk revision a volume's superblock carries.
pub(super) const REVISION: u32 = 4;

/// Revision 3 checked volumes with SHA-256. Only development builds made
/// from 2026-11-27 to 2026-12-03 created it, and it is refused with
/// `EOPNOTSUPP` so the boundary is visible rather than reported as damage.
pub(super) const RETIRED_SHA256_REVISION: u32 = 3;

pub(crate) fn digest(bytes: &[u8]) -> [u8; 32] {
    digest_parts(&[bytes])
}

pub(crate) fn digest_parts(parts: &[&[u8]]) -> [u8; 32] {
    // 2026-12-01: Keep record sizes and quota charges stable while
    // replacing the persistent integrity algorithm. End the field with a
    // marker to expose a torn, zero-filled suffix even when the checksum's
    // first four bytes survived.
    let mut digest = [0; 32];
    let crc = !parts.iter().fold(u32::MAX, |crc, part| crate::crc32c::update(crc, part));
    digest[..4].copy_from_slice(&crc.to_le_bytes());
    digest[28..].copy_from_slice(b"CRC!");
    digest
}

pub(super) fn for_each_block(
    bytes: &[u8],
    mut consume: impl FnMut(usize, [u8; 32]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    debug_assert_eq!(bytes.len() % BLOCK_BYTES, 0);
    for (index, block) in bytes.chunks_exact(BLOCK_BYTES).enumerate() {
        consume(index, digest(block))?;
    }
    Ok(())
}

#[test]
fn crc32c_uses_the_standard_polynomial_and_preserves_segment_order() {
    let mut expected = [0; 32];
    expected[..4].copy_from_slice(&0xe3069283u32.to_le_bytes());
    expected[28..].copy_from_slice(b"CRC!");
    assert_eq!(digest(b"123456789"), expected);
    assert_eq!(digest_parts(&[b"1", b"2345", b"", b"6789"]), expected);
}
