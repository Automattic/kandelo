use sha2::{Digest, Sha256};
use wasm_posix_shared::Errno;

use crate::positioned_storage::PositionedStorage;

pub const MAX_HEADER_BYTES: usize = 144;
const MAX_SAFE: u64 = (1u64 << 53) - 1;
const CHUNK_BYTES: u64 = 1024 * 1024;
const DIGEST_BYTES: u64 = 32;

/// The generation a sealed one was made of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub(crate) slot: Option<u64>,
    pub(crate) length: u64,
    pub(crate) digest: Option<[u8; 32]>,
}

#[derive(Clone, Debug)]
pub(crate) struct Seal {
    pub(crate) generation: u64,
    pub(crate) journal_length: u64,
    pub(crate) base_digest: [u8; 32],
    pub(crate) index_length: Option<u64>,
    pub(crate) source: Option<Source>,
}

fn integer(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn header_length(prefix: &[u8]) -> Result<usize, Errno> {
    if prefix.len() != 8 || &prefix[..4] != b"KOGS" { return Err(Errno::EIO); }
    match u32::from_le_bytes(prefix[4..8].try_into().unwrap()) {
        1 => Ok(88), 2 => Ok(96), 3 => Ok(112), 4 => Ok(144), _ => Err(Errno::EIO),
    }
}

impl Seal {
    /// How long the seal is, with a digest for each chunk.
    fn total_bytes(&self, header_bytes: usize) -> Option<u64> {
        let chunks = self.journal_length.div_ceil(CHUNK_BYTES)
            .checked_add(self.index_length.unwrap_or(0).div_ceil(CHUNK_BYTES))?;
        chunks.checked_mul(DIGEST_BYTES)?.checked_add(header_bytes as u64).filter(|length| *length <= MAX_SAFE)
    }

    fn validate(&self) -> Result<(), Errno> {
        let length = |value: u64| value > 0 && value <= MAX_SAFE;
        if !length(self.generation) || !length(self.journal_length)
            || self.index_length.is_some_and(|value| !length(value))
        { return Err(Errno::EINVAL); }
        if let Some(source) = &self.source {
            if self.index_length.is_none() || !length(source.length)
                || source.slot.is_some_and(|slot| slot >= MAX_SAFE)
                || source.slot.is_none() != (self.generation == 1)
                || (source.digest.is_some() && source.slot.is_some())
            { return Err(Errno::EINVAL); }
        }
        Ok(())
    }

    fn encode(&self, output: &mut [u8; MAX_HEADER_BYTES]) -> Result<usize, Errno> {
        self.validate()?;
        let version = match &self.source {
            Some(source) if source.digest.is_some() => 4u32,
            Some(_) => 3,
            None if self.index_length.is_some() => 2,
            None => 1,
        };
        output[..4].copy_from_slice(b"KOGS");
        output[4..8].copy_from_slice(&version.to_le_bytes());
        output[8..16].copy_from_slice(&self.generation.to_le_bytes());
        output[16..24].copy_from_slice(&self.journal_length.to_le_bytes());
        output[24..56].copy_from_slice(&self.base_digest);
        if let Some(length) = self.index_length { output[56..64].copy_from_slice(&length.to_le_bytes()); }
        if let Some(source) = &self.source {
            output[64..72].copy_from_slice(&source.length.to_le_bytes());
            output[72..80].copy_from_slice(&source.slot.map_or(0, |slot| slot + 1).to_le_bytes());
            if let Some(digest) = source.digest { output[80..112].copy_from_slice(&digest); }
        }
        let count = header_length(&output[..8])?;
        let digest = Sha256::digest(&output[..count - 32]);
        output[count - 32..count].copy_from_slice(&digest);
        Ok(count)
    }

    fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() < 8 { return Err(Errno::EIO); }
        let count = header_length(&bytes[..8])?;
        if bytes.len() != count || Sha256::digest(&bytes[..count - 32])[..] != bytes[count - 32..] {
            return Err(Errno::EIO);
        }
        let source = if count >= 112 {
            Some(Source { slot: integer(bytes, 72).checked_sub(1), length: integer(bytes, 64),
                digest: if count == 144 { Some(bytes[80..112].try_into().unwrap()) } else { None } })
        } else { None };
        let seal = Self { generation: integer(bytes, 8), journal_length: integer(bytes, 16),
            base_digest: bytes[24..56].try_into().unwrap(),
            index_length: if count >= 96 { Some(integer(bytes, 56)) } else { None }, source };
        seal.validate().map_err(|_| Errno::EIO)?;
        Ok(seal)
    }
}

/// Digest each `CHUNK_BYTES` of the first `length` bytes of `storage`.
fn chunks<S: PositionedStorage>(
    storage: &mut S, length: u64, mut visit: impl FnMut([u8; 32]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let mut start = 0;
    while start < length {
        let count = CHUNK_BYTES.min(length - start);
        visit(crate::storage_digest::digest(count, |offset, bytes| {
            storage.read_exact_at(start + offset, bytes)?;
            Ok(bytes.len())
        })?)?;
        start += count;
    }
    Ok(())
}

impl Seal {
    /// Seal what `journal` and `index` hold. The lengths are taken from them.
    pub(crate) fn write<S: PositionedStorage>(
        generation: u64, base_digest: [u8; 32], source: Option<Source>,
        journal: &mut S, index: Option<&mut S>, seal: &mut S,
    ) -> Result<Self, Errno> {
        journal.flush()?;
        let mut index = index;
        let index_length = match index.as_deref_mut() {
            Some(index) => { index.flush()?; Some(index.len()?) }
            None => None,
        };
        let record = Self { generation, journal_length: journal.len()?, base_digest, index_length, source };
        let mut header = [0; MAX_HEADER_BYTES];
        let mut offset = record.encode(&mut header)? as u64;
        seal.truncate(0)?;
        seal.write_all_at(0, &header[..offset as usize])?;
        let mut put = |digest: [u8; 32]| {
            seal.write_all_at(offset, &digest)?;
            offset += DIGEST_BYTES;
            Ok(())
        };
        chunks(journal, record.journal_length, &mut put)?;
        if let (Some(index), Some(length)) = (index, index_length) { chunks(index, length, &mut put)?; }
        seal.flush()?;
        Ok(record)
    }

    /// Whether `seal` has a sound header and all its digests.
    pub(crate) fn is_whole<S: PositionedStorage>(seal: &mut S) -> Result<bool, Errno> {
        let length = seal.len()?;
        let mut header = [0; MAX_HEADER_BYTES];
        if length < 8 { return Ok(false); }
        seal.read_exact_at(0, &mut header[..8])?;
        let Ok(count) = header_length(&header[..8]) else { return Ok(false) };
        if length < count as u64 { return Ok(false); }
        seal.read_exact_at(0, &mut header[..count])?;
        let record = Self::decode(&header[..count]).ok();
        Ok(record.and_then(|record| record.total_bytes(count)) == Some(length))
    }

    /// The seal, when it is whole and the files are what it says. `None` when
    /// they are not. With `tail` the journal may have grown since.
    pub(crate) fn verify<S: PositionedStorage>(
        seal: &mut S, journal: &mut S, index: Option<&mut S>, base_digest: Option<[u8; 32]>, tail: bool,
    ) -> Result<Option<Self>, Errno> {
        let length = seal.len()?;
        if length < 8 { return Ok(None); }
        let mut header = [0; MAX_HEADER_BYTES];
        seal.read_exact_at(0, &mut header[..8])?;
        let Ok(count) = header_length(&header[..8]) else { return Ok(None) };
        if length < count as u64 { return Ok(None); }
        seal.read_exact_at(0, &mut header[..count])?;
        let Ok(record) = Self::decode(&header[..count]) else { return Ok(None) };
        let mut index = index;
        let index_length = match index.as_deref_mut() {
            Some(index) => Some(index.len()?),
            None => None,
        };
        let sizes = Sizes { journal: journal.len()?, index: index_length, seal: length };
        if !record.matches(count, sizes, base_digest, tail) { return Ok(None); }
        let mut offset = count as u64;
        let mut same = true;
        let mut check = |digest: [u8; 32]| {
            let mut stored = [0; 32];
            seal.read_exact_at(offset, &mut stored)?;
            offset += DIGEST_BYTES;
            same &= stored == digest;
            Ok(())
        };
        chunks(journal, record.journal_length, &mut check)?;
        if let (Some(index), Some(length)) = (index, record.index_length) { chunks(index, length, &mut check)?; }
        Ok(same.then_some(record))
    }

    fn matches(&self, header_bytes: usize, sizes: Sizes, base_digest: Option<[u8; 32]>, tail: bool) -> bool {
        self.total_bytes(header_bytes) == Some(sizes.seal)
            && self.index_length.is_none_or(|expected| sizes.index == Some(expected))
            && (if tail { sizes.journal >= self.journal_length } else { sizes.journal == self.journal_length })
            && base_digest.is_none_or(|expected| expected == self.base_digest)
    }
}

struct Sizes {
    journal: u64,
    index: Option<u64>,
    seal: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[derive(Default)]
    struct Memory(Vec<u8>, usize);

    impl PositionedStorage for Memory {
        fn len(&mut self) -> Result<u64, Errno> { Ok(self.0.len() as u64) }
        fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
            self.1 = self.1.max(bytes.len());
            bytes.copy_from_slice(self.0.get(offset as usize..offset as usize + bytes.len()).ok_or(Errno::EIO)?);
            Ok(())
        }
        fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
            let end = offset as usize + bytes.len();
            self.0.resize(self.0.len().max(end), 0);
            self.0[offset as usize..end].copy_from_slice(bytes);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), Errno> { Ok(()) }
        fn truncate(&mut self, length: u64) -> Result<(), Errno> { self.0.resize(length as usize, 0); Ok(()) }
    }

    fn seal(journal_length: u64, index_length: Option<u64>, source: Option<Source>) -> Seal {
        let generation = if source.as_ref().is_some_and(|source| source.slot.is_none()) { 1 } else { 2 };
        Seal { generation, journal_length, base_digest: [7; 32], index_length, source }
    }

    #[test]
    fn a_seal_has_a_digest_for_each_chunk() {
        for journal in [1, CHUNK_BYTES, CHUNK_BYTES + 1, 1u64 << 32, MAX_SAFE] {
            for index in [None, Some(1), Some(CHUNK_BYTES + 1), Some(MAX_SAFE)] {
                let seal = seal(journal, index, None);
                let mut header = [0; MAX_HEADER_BYTES];
                let count = seal.encode(&mut header).unwrap();
                let chunks = journal.div_ceil(CHUNK_BYTES) + index.unwrap_or(0).div_ceil(CHUNK_BYTES);
                assert_eq!(seal.total_bytes(count), Some(count as u64 + 32 * chunks));
            }
        }
    }

    #[test]
    fn sizes_decide_before_anything_is_digested() {
        let record = seal(1024, Some(128), None);
        let length = record.total_bytes(96).unwrap();
        for journal in [1023, 1024, 1025] {
            for tail in [false, true] {
                for index in [None, Some(127), Some(128), Some(129)] {
                    for size in [length - 1, length, length + 1] {
                        let valid = index == Some(128) && size == length
                            && if tail { journal >= 1024 } else { journal == 1024 };
                        for (base, same) in [(None, true), (Some([7; 32]), true), (Some([8; 32]), false)] {
                            let sizes = Sizes { journal, index, seal: size };
                            assert_eq!(record.matches(96, sizes, base, tail), valid && same);
                        }
                    }
                }
            }
        }
        // Without an index in the seal, one beside it does not matter.
        let record = seal(1024, None, None);
        let sizes = Sizes { journal: 1024, index: Some(999), seal: record.total_bytes(88).unwrap() };
        assert!(record.matches(88, sizes, None, false));
    }

    #[test]
    fn every_version_round_trips_and_refuses_any_damage() {
        let sealed = Source { slot: Some(0), length: 4, digest: None };
        let first = Source { slot: None, length: 4, digest: Some([9; 32]) };
        for (version, index, source) in
            [(1, None, None), (2, Some(1), None), (3, Some(1), Some(sealed)), (4, Some(1), Some(first))]
        {
            let seal = seal(3, index, source);
            let mut bytes = [0; MAX_HEADER_BYTES];
            let count = seal.encode(&mut bytes).unwrap();
            assert_eq!(bytes[4], version);
            let decoded = Seal::decode(&bytes[..count]).unwrap();
            assert_eq!((decoded.generation, decoded.journal_length), (seal.generation, 3));
            assert_eq!((decoded.base_digest, decoded.index_length, decoded.source), ([7; 32], index, seal.source));
            for offset in 0..count {
                let mut damaged = bytes;
                damaged[offset] ^= 1;
                assert!(Seal::decode(&damaged[..count]).is_err());
            }
        }
        for size in [0, 7, 8, 87, 89, 145] { assert!(Seal::decode(&alloc::vec![0; size]).is_err()); }
        assert_eq!(seal(0, None, None).encode(&mut [0; MAX_HEADER_BYTES]), Err(Errno::EINVAL));
    }

    #[test]
    fn a_written_seal_finds_damage_in_every_chunk() {
        let length = CHUNK_BYTES as usize + 100;
        let mut journal = Memory(alloc::vec![3; length], 0);
        let mut index = Memory(alloc::vec![4; 50], 0);
        let mut file = Memory::default();
        Seal::write(2, [7; 32], None, &mut journal, Some(&mut index), &mut file).unwrap();
        assert!(Seal::is_whole(&mut file).unwrap());
        assert!(journal.1 <= 64 * 1024, "{} bytes in one read", journal.1);
        journal.0.push(9);
        let mut verify = |journal: &mut Memory, index: &mut Memory, file: &mut Memory, tail| {
            Seal::verify(file, journal, Some(index), Some([7; 32]), tail).unwrap().is_some()
        };
        assert!(verify(&mut journal, &mut index, &mut file, true));
        assert!(!verify(&mut journal, &mut index, &mut file, false));
        for at in [0, CHUNK_BYTES as usize + 50] {
            journal.0[at] ^= 1;
            assert!(!verify(&mut journal, &mut index, &mut file, true));
            journal.0[at] ^= 1;
        }
        index.0[49] ^= 1;
        assert!(!verify(&mut journal, &mut index, &mut file, true));
        index.0[49] ^= 1;
        file.0.pop();
        assert!(!verify(&mut journal, &mut index, &mut file, true));
        assert!(!Seal::is_whole(&mut file).unwrap());
    }
}
