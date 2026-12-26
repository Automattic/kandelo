use sha2::{Digest, Sha256};
use wasm_posix_shared::Errno;
pub(crate) mod kifs_generation;

/// How an activation record and the generation it names are checked.
///
/// `Sha256` is the format of every activation written for the legacy
/// KOVL overlay journal, which `main` builds still use for saved
/// computers. It stays readable so those computers can be converted to
/// KIFS v3 generations, which always use CRC32C. Remove it together with
/// the legacy journal, once `main` ships the conversion and saved
/// computers have had time to convert.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Checksum {
    Sha256,
    Crc32c,
}

impl Checksum {
    fn digest(self, bytes: &[u8]) -> [u8; 32] {
        match self {
            Self::Sha256 => Sha256::digest(bytes).into(),
            Self::Crc32c => crate::kifs_v3::checksum::digest(bytes),
        }
    }
}

pub const RECORD_BYTES: usize = 128;
const MAX_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivationRecord {
    pub sequence: u64,
    pub generation: u64,
    pub slot: Option<u64>,
    pub base_digest: [u8; 32],
    pub seal_digest: [u8; 32],
    pub(crate) checksum: Checksum,
}

impl ActivationRecord {
    pub(crate) fn validate(&self) -> Result<(), Errno> {
        if self.sequence == 0 || self.sequence > MAX_SAFE_INTEGER
            || self.generation > MAX_SAFE_INTEGER
            || self.slot.is_none() != (self.generation == 0)
            || self.slot.is_some_and(|slot| slot >= MAX_SAFE_INTEGER)
            || (self.slot.is_none() && self.seal_digest != [0; 32])
        {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    pub(crate) fn same_identity(&self, other: &Self) -> bool {
        self.generation == other.generation && self.slot == other.slot
            && self.base_digest == other.base_digest && self.seal_digest == other.seal_digest
            && self.checksum == other.checksum
    }

    pub fn encode(&self) -> Result<[u8; RECORD_BYTES], Errno> {
        self.validate()?;
        let mut bytes = [0u8; RECORD_BYTES];
        bytes[..4].copy_from_slice(b"KOGA");
        // 2026-12-01: A CRC activation uses a versioned record so a
        // legacy generation and its repair retain their original format.
        let version = if self.checksum == Checksum::Crc32c { 2u32 } else { 1 };
        bytes[4..8].copy_from_slice(&version.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.generation.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.slot.map_or(0, |slot| slot + 1).to_le_bytes());
        bytes[32..64].copy_from_slice(&self.base_digest);
        bytes[64..96].copy_from_slice(&self.seal_digest);
        let digest = self.checksum.digest(&bytes[..96]);
        bytes[96..].copy_from_slice(&digest);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Errno> {
        if bytes.len() != RECORD_BYTES || &bytes[..4] != b"KOGA" {
            return Err(Errno::EIO);
        }
        let checksum = match read_u32(bytes, 4) {
            1 => Checksum::Sha256,
            2 => Checksum::Crc32c,
            _ => return Err(Errno::EIO),
        };
        if checksum.digest(&bytes[..96])[..] != bytes[96..] {
            return Err(Errno::EIO);
        }
        let slot = read_u64(bytes, 24);
        let record = Self {
            sequence: read_u64(bytes, 8), generation: read_u64(bytes, 16),
            slot: slot.checked_sub(1),
            base_digest: bytes[32..64].try_into().map_err(|_| Errno::EIO)?,
            seal_digest: bytes[64..96].try_into().map_err(|_| Errno::EIO)?,
            checksum,
        };
        record.validate().map_err(|_| Errno::EIO)?;
        Ok(record)
    }
}

pub fn next_activation(current: Option<&ActivationRecord>, mut identity: ActivationRecord) -> Result<ActivationRecord, Errno> {
    if let Some(current) = current {
        current.validate()?;
        let unchanged = current.same_identity(&identity);
        if !unchanged && (identity.generation != current.generation + 1 || identity.base_digest != current.base_digest) {
            return Err(Errno::EINVAL);
        }
        identity.sequence = if unchanged { current.sequence } else { current.sequence + 1 };
    } else {
        identity.sequence = 1;
    }
    identity.validate()?;
    Ok(identity)
}

pub fn select_activation(first: Option<ActivationRecord>, second: Option<ActivationRecord>, invalid: bool) -> Result<Option<ActivationRecord>, Errno> {
    for record in [&first, &second].into_iter().flatten() {
        record.validate()?;
    }
    match (first, second) {
        (None, None) if invalid => Err(Errno::EIO),
        (None, None) => Ok(None),
        (Some(record), None) | (None, Some(record)) => Ok(Some(record)),
        (Some(first), Some(second)) => {
            if first.sequence == second.sequence && !first.same_identity(&second) {
                return Err(Errno::EIO);
            }
            Ok(Some(if first.sequence >= second.sequence { first } else { second }))
        }
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn initial() -> ActivationRecord {
        ActivationRecord { sequence: 1, generation: 0, slot: None, base_digest: [7; 32], seal_digest: [0; 32], checksum: Checksum::Sha256 }
    }

    fn sealed() -> ActivationRecord {
        ActivationRecord { sequence: 2, generation: 1, slot: Some(0), base_digest: [7; 32], seal_digest: [9; 32], checksum: Checksum::Sha256 }
    }

    #[test]
    fn records_round_trip_and_every_single_byte_damage_refuses() {
        for record in [initial(), sealed(), ActivationRecord { slot: Some(MAX_SAFE_INTEGER - 1), ..sealed() },
            ActivationRecord { checksum: Checksum::Crc32c, ..sealed() }] {
            let bytes = record.encode().unwrap();
            assert_eq!(ActivationRecord::decode(&bytes), Ok(record));
            for index in 0..bytes.len() {
                let mut damaged = bytes;
                damaged[index] ^= 1;
                assert_eq!(ActivationRecord::decode(&damaged), Err(Errno::EIO));
            }
        }
    }

    #[test]
    fn invalid_record_geometry_and_unsafe_numbers_refuse() {
        for record in [ActivationRecord { sequence: 0, ..initial() },
            ActivationRecord { sequence: MAX_SAFE_INTEGER + 1, ..initial() },
            ActivationRecord { generation: MAX_SAFE_INTEGER + 1, ..sealed() },
            ActivationRecord { generation: 1, ..initial() },
            ActivationRecord { seal_digest: [1; 32], ..initial() },
            ActivationRecord { slot: Some(MAX_SAFE_INTEGER), ..sealed() }] {
            assert_eq!(record.encode(), Err(Errno::EINVAL));
        }
    }

    #[test]
    fn activation_requires_same_base_and_next_generation_with_bounded_sequence() {
        assert_eq!(next_activation(None, sealed()).unwrap().sequence, 1);
        assert_eq!(next_activation(Some(&initial()), sealed()), Ok(sealed()));
        assert_eq!(next_activation(Some(&sealed()), sealed()), Ok(sealed()));
        assert_eq!(next_activation(Some(&initial()), ActivationRecord { base_digest: [4; 32], ..sealed() }), Err(Errno::EINVAL));
        assert_eq!(next_activation(Some(&initial()), ActivationRecord { generation: 2, ..sealed() }), Err(Errno::EINVAL));
        let current = ActivationRecord { sequence: MAX_SAFE_INTEGER, ..initial() };
        assert_eq!(next_activation(Some(&current), initial()), Ok(current.clone()));
        assert_eq!(next_activation(Some(&current), sealed()), Err(Errno::EINVAL));
    }

    #[test]
    fn selection_repairs_one_invalid_or_stale_control_but_refuses_ambiguity() {
        assert_eq!(select_activation(None, None, false), Ok(None));
        assert_eq!(select_activation(None, None, true), Err(Errno::EIO));
        assert_eq!(select_activation(Some(initial()), Some(sealed()), false), Ok(Some(sealed())));
        assert_eq!(select_activation(None, Some(sealed()), true), Ok(Some(sealed())));
        assert_eq!(select_activation(Some(sealed()), Some(ActivationRecord { seal_digest: [4; 32], ..sealed() }), false), Err(Errno::EIO));
    }
}
