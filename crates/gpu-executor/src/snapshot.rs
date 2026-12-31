//! What a machine checkpoint carries of the device.
//!
//! The contents of a kgpu BO exist only in the renderer, and so does every
//! object of a context. A machine that is restored in a new host
//! (`runtime_core::freeze`) would find every BO zeroed and every context
//! lost. At a checkpoint the executor reads each BO into bytes that the
//! shell keeps, writes the streams that make each context again
//! (`crate::carry`) to those bytes too, and writes this index of them. The
//! executor of the new host gets the index before its first record. It
//! gives a BO its bytes when the kernel's replay creates it again with the
//! same size and format, and runs the streams of a context when the replay
//! names it (`SubmissionKind::ContextRestore`).
//!
//! The index is opaque to the shell and to the hosts. Its bytes are
//! little-endian `u32` words: `MAGIC`, `VERSION`, the count of BOs and the
//! count of streams; then for each BO its id, width, height, whether it is
//! RGB only, and where its `width * height * 4` RGBA8 bytes begin in the
//! shell's bytes; then for each stream its context, and where the
//! submission record that names it begins and how long that record is. The
//! streams of one context are in the order they run. A checkpoint comes
//! from another computer, so `decode` takes nothing on trust: the executor
//! compares each BO entry with the BO that the kernel names, and plans each
//! stream as it plans a stream of a guest.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const MAGIC: u32 = u32::from_le_bytes(*b"KGSN");
const VERSION: u32 = 2;
const HEADER_BYTES: usize = 16;
const BO_BYTES: usize = 20;
const STREAM_BYTES: usize = 12;
/// The kernel's BO budget bounds the BOs to this many
/// (`runtime_core::dri::bo::kgpu_accounted_bytes`).
const MAX_BOS: usize = 65_536;
/// The most streams an index names. A context past it is not carried.
pub const MAX_STREAMS: usize = 16_384;

/// The contents of one BO in the shell's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptBo {
    pub width: u32,
    pub height: u32,
    pub rgb_only: bool,
    pub at: u32,
}

pub type KeptBos = BTreeMap<u32, KeptBo>;

/// The submission record of one stream in the shell's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptStream {
    pub at: u32,
    pub len: u32,
}

/// What an index names: each BO, and the streams of each context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    pub bos: KeptBos,
    pub contexts: BTreeMap<u32, Vec<KeptStream>>,
}

impl Kept {
    fn streams(&self) -> usize {
        self.contexts.values().map(Vec::len).sum()
    }

    /// Whether the index still has room for `more` streams.
    pub fn room(&self, more: usize) -> bool {
        self.streams() + more <= MAX_STREAMS
    }
}

pub fn encode(kept: &Kept) -> Vec<u8> {
    let streams = kept.streams();
    let mut out = Vec::with_capacity(HEADER_BYTES + kept.bos.len() * BO_BYTES + streams * STREAM_BYTES);
    let mut word = |word: u32| out.extend_from_slice(&word.to_le_bytes());
    for header in [MAGIC, VERSION, kept.bos.len() as u32, streams as u32] {
        word(header);
    }
    for (&bo, kept) in &kept.bos {
        for field in [bo, kept.width, kept.height, u32::from(kept.rgb_only), kept.at] {
            word(field);
        }
    }
    for (&context, streams) in &kept.contexts {
        for stream in streams {
            for field in [context, stream.at, stream.len] {
                word(field);
            }
        }
    }
    out
}

/// What an index names, or `None` for bytes that are no index.
pub fn decode(bytes: &[u8]) -> Option<Kept> {
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let (bos, streams) = (word(8)? as usize, word(12)? as usize);
    if word(0)? != MAGIC
        || word(4)? != VERSION
        || bos > MAX_BOS
        || streams > MAX_STREAMS
        || bytes.len() != HEADER_BYTES + bos * BO_BYTES + streams * STREAM_BYTES
    {
        return None;
    }
    let mut kept = Kept::default();
    let first_stream = HEADER_BYTES + bos * BO_BYTES;
    for at in (HEADER_BYTES..first_stream).step_by(BO_BYTES) {
        let rgb_only = match word(at + 12)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let bo = KeptBo { width: word(at + 4)?, height: word(at + 8)?, rgb_only, at: word(at + 16)? };
        if kept.bos.insert(word(at)?, bo).is_some() {
            return None;
        }
    }
    for at in (first_stream..bytes.len()).step_by(STREAM_BYTES) {
        let stream = KeptStream { at: word(at + 4)?, len: word(at + 8)? };
        kept.contexts.entry(word(at)?).or_default().push(stream);
    }
    Some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_names_each_bo_once_and_the_streams_of_each_context_in_order() {
        let mut kept = Kept::default();
        kept.bos.insert(3, KeptBo { width: 64, height: 32, rgb_only: false, at: 0 });
        kept.bos.insert(5, KeptBo { width: 8, height: 8, rgb_only: true, at: 8192 });
        kept.contexts.insert(9, [KeptStream { at: 8448, len: 80 }, KeptStream { at: 8600, len: 48 }].into());
        kept.contexts.insert(2, [KeptStream { at: 8700, len: 64 }].into());
        let bytes = encode(&kept);
        assert_eq!(decode(&bytes), Some(kept));
        assert_eq!(decode(&encode(&Kept::default())), Some(Kept::default()));

        let mut twice = bytes.clone();
        twice.splice(HEADER_BYTES..HEADER_BYTES, bytes[HEADER_BYTES..HEADER_BYTES + BO_BYTES].to_vec());
        twice[8] = 3;
        assert_eq!(decode(&twice), None, "a BO named twice");
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None, "a cut entry");
        assert_eq!(decode(&bytes[..4]), None, "a cut header");
        let mut other = bytes.clone();
        other[4] = 1;
        assert_eq!(decode(&other), None, "another version");
        other = bytes.clone();
        other[12] = 4;
        assert_eq!(decode(&other), None, "a count that the bytes do not hold");
        other = bytes;
        other[HEADER_BYTES + 12] = 2;
        assert_eq!(decode(&other), None, "a format that is no format");
    }
}
