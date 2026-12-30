//! What a machine checkpoint carries of the device.
//!
//! The contents of a kgpu BO exist only in the renderer, so a machine that
//! is restored in a new host (`runtime_core::freeze`) would find every BO
//! zeroed. At a checkpoint the executor reads each BO into bytes that the
//! shell keeps, and writes this index of them. The executor of the new host
//! gets the index before its first record, and gives a BO its bytes when
//! the kernel's replay creates it again with the same size and format.
//!
//! The index is opaque to the shell and to the hosts. Its bytes are
//! little-endian: `MAGIC`, `VERSION`, then for each BO its id, width,
//! height, whether it is RGB only, and where its `width * height * 4` RGBA8
//! bytes begin in the shell's bytes, each a `u32`. A checkpoint comes from
//! another computer, so `decode` takes nothing on trust: the executor
//! compares each entry with the BO that the kernel names.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const MAGIC: u32 = u32::from_le_bytes(*b"KGSN");
const VERSION: u32 = 1;
const HEADER_BYTES: usize = 8;
const BO_BYTES: usize = 20;
/// The kernel's BO budget bounds the BOs to this many
/// (`runtime_core::dri::bo::kgpu_accounted_bytes`).
const MAX_BOS: usize = 65_536;

/// The contents of one BO in the shell's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptBo {
    pub width: u32,
    pub height: u32,
    pub rgb_only: bool,
    pub at: u32,
}

pub type KeptBos = BTreeMap<u32, KeptBo>;

pub fn encode(bos: &KeptBos) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_BYTES + bos.len() * BO_BYTES);
    for word in [MAGIC, VERSION] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    for (&bo, kept) in bos {
        for word in [bo, kept.width, kept.height, u32::from(kept.rgb_only), kept.at] {
            out.extend_from_slice(&word.to_le_bytes());
        }
    }
    out
}

/// The BOs of an index, or `None` for bytes that are no index.
pub fn decode(bytes: &[u8]) -> Option<KeptBos> {
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let entries = bytes.len().checked_sub(HEADER_BYTES)?;
    if word(0)? != MAGIC || word(4)? != VERSION || entries % BO_BYTES != 0 || entries / BO_BYTES > MAX_BOS {
        return None;
    }
    let mut bos = KeptBos::new();
    for at in (HEADER_BYTES..bytes.len()).step_by(BO_BYTES) {
        let rgb_only = match word(at + 12)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let kept = KeptBo { width: word(at + 4)?, height: word(at + 8)?, rgb_only, at: word(at + 16)? };
        if bos.insert(word(at)?, kept).is_some() {
            return None;
        }
    }
    Some(bos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_names_each_bo_once() {
        let mut bos = KeptBos::new();
        bos.insert(3, KeptBo { width: 64, height: 32, rgb_only: false, at: 0 });
        bos.insert(5, KeptBo { width: 8, height: 8, rgb_only: true, at: 8192 });
        let bytes = encode(&bos);
        assert_eq!(decode(&bytes), Some(bos));
        assert_eq!(decode(&encode(&KeptBos::new())), Some(KeptBos::new()));

        let mut twice = bytes.clone();
        twice.extend_from_slice(&bytes[HEADER_BYTES..HEADER_BYTES + BO_BYTES]);
        assert_eq!(decode(&twice), None, "a BO named twice");
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None, "a cut entry");
        assert_eq!(decode(&bytes[..4]), None, "a cut header");
        let mut other = bytes.clone();
        other[4] = 2;
        assert_eq!(decode(&other), None, "another version");
        other = bytes;
        other[HEADER_BYTES + 12] = 2;
        assert_eq!(decode(&other), None, "a format that is no format");
    }
}
