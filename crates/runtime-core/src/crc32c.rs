//! CRC32C (Castagnoli) shared by every on-disk format that selects it.
//!
//! `update` takes and returns the running register. Callers start from
//! `u32::MAX` and invert the final value, so a checksum can be fed in any
//! number of segments.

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
pub(crate) fn update(mut crc: u32, bytes: &[u8]) -> u32 {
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
