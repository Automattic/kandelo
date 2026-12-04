use sha2::{Digest, Sha256};
use wasm_posix_shared::Errno;

use super::{BLOCK_BYTES, block_hash};

/// Persistent integrity policy selected by the volume's disk revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Checksum {
    Sha256,
    Crc32c,
}

impl Checksum {
    pub(super) const fn revision(self) -> u32 {
        match self {
            Self::Sha256 => super::VERSION,
            Self::Crc32c => 4,
        }
    }

    pub(super) const fn from_revision(revision: u32) -> Option<Self> {
        match revision {
            super::VERSION => Some(Self::Sha256),
            4 => Some(Self::Crc32c),
            _ => None,
        }
    }

    pub(crate) fn digest(self, bytes: &[u8]) -> [u8; 32] {
        self.digest_parts(&[bytes])
    }

    pub(crate) fn digest_parts(self, parts: &[&[u8]]) -> [u8; 32] {
        match self {
            Self::Sha256 => {
                let mut hash = Sha256::new();
                for part in parts {
                    hash.update(part);
                }
                hash.finalize().into()
            }
            Self::Crc32c => {
                // 2026-12-01: Keep record sizes and quota charges stable
                // while replacing the persistent integrity algorithm.
                // End the field with a marker to expose a torn, zero-filled
                // suffix even when the checksum's first four bytes survived.
                let mut digest = [0; 32];
                let crc = !parts.iter().fold(u32::MAX, |crc, part| crate::crc32c::update(crc, part));
                digest[..4].copy_from_slice(&crc.to_le_bytes());
                digest[28..].copy_from_slice(b"CRC!");
                digest
            }
        }
    }

    pub(super) fn for_each_block(
        self,
        bytes: &[u8],
        mut consume: impl FnMut(usize, [u8; 32]) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        if self == Self::Sha256 {
            return block_hash::for_each_digest(bytes, consume);
        }
        debug_assert_eq!(bytes.len() % BLOCK_BYTES, 0);
        for (index, block) in bytes.chunks_exact(BLOCK_BYTES).enumerate() {
            consume(index, self.digest(block))?;
        }
        Ok(())
    }
}

#[test]
fn crc32c_uses_the_standard_polynomial_and_preserves_segment_order() {
    let mut expected = [0; 32];
    expected[..4].copy_from_slice(&0xe3069283u32.to_le_bytes());
    expected[28..].copy_from_slice(b"CRC!");
    assert_eq!(Checksum::Crc32c.digest(b"123456789"), expected);
    assert_eq!(Checksum::Crc32c.digest_parts(&[b"1", b"2345", b"", b"6789"]), expected);
}
