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
                let crc = !parts.iter().fold(u32::MAX, |crc, part| update_crc32c(crc, part));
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

const fn slicing_tables() -> [[u32; 256]; 16] {
    let mut tables = [[0; 256]; 16];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ 0x82f63b78u32.wrapping_mul(crc & 1);
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut column = 1;
    while column < 16 {
        let mut byte = 0;
        while byte < 256 {
            let crc = tables[column - 1][byte];
            tables[column][byte] = tables[0][(crc & 255) as usize] ^ (crc >> 8);
            byte += 1;
        }
        column += 1;
    }
    tables
}

static TABLES: [[u32; 256]; 16] = slicing_tables();

// 2026-12-01: Fold sixteen bytes per iteration so fewer dependent CRC
// steps are needed for large journal frames. The eight-byte step keeps
// short records and unaligned segment ends on the same polynomial.
#[optimize(speed)]
fn update_crc32c(mut crc: u32, bytes: &[u8]) -> u32 {
    let (words, tail) = bytes.as_chunks::<16>();
    for word in words {
        let prefix = (u32::from_le_bytes([word[0], word[1], word[2], word[3]]) ^ crc).to_le_bytes();
        crc = TABLES[15][prefix[0] as usize]
            ^ TABLES[14][prefix[1] as usize]
            ^ TABLES[13][prefix[2] as usize]
            ^ TABLES[12][prefix[3] as usize]
            ^ TABLES[11][word[4] as usize]
            ^ TABLES[10][word[5] as usize]
            ^ TABLES[9][word[6] as usize]
            ^ TABLES[8][word[7] as usize]
            ^ TABLES[7][word[8] as usize]
            ^ TABLES[6][word[9] as usize]
            ^ TABLES[5][word[10] as usize]
            ^ TABLES[4][word[11] as usize]
            ^ TABLES[3][word[12] as usize]
            ^ TABLES[2][word[13] as usize]
            ^ TABLES[1][word[14] as usize]
            ^ TABLES[0][word[15] as usize];
    }
    let (words, tail) = tail.as_chunks::<8>();
    for word in words {
        let value = (u64::from_le_bytes(*word) ^ u64::from(crc)).to_le_bytes();
        crc = TABLES[7][value[0] as usize]
            ^ TABLES[6][value[1] as usize]
            ^ TABLES[5][value[2] as usize]
            ^ TABLES[4][value[3] as usize]
            ^ TABLES[3][value[4] as usize]
            ^ TABLES[2][value[5] as usize]
            ^ TABLES[1][value[6] as usize]
            ^ TABLES[0][value[7] as usize];
    }
    for &byte in tail {
        crc = TABLES[0][((crc ^ u32::from(byte)) & 255) as usize] ^ (crc >> 8);
    }
    crc
}

#[test]
fn crc32c_uses_the_standard_polynomial_and_preserves_segment_order() {
    let mut expected = [0; 32];
    expected[..4].copy_from_slice(&0xe3069283u32.to_le_bytes());
    expected[28..].copy_from_slice(b"CRC!");
    assert_eq!(Checksum::Crc32c.digest(b"123456789"), expected);
    assert_eq!(Checksum::Crc32c.digest_parts(&[b"1", b"2345", b"", b"6789"]), expected);
}
