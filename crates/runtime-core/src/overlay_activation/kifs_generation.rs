//! A saved KIFS generation has a mutable volume and an immutable lineage seal.
//! KOGA binds the seal and supplies the expected volume identity.
//!
//! A KIFS generation is always checked with CRC32C. Its predecessor may be
//! a legacy journal generation, whose activation is checked with SHA-256.
use super::{ActivationRecord, Checksum, next_activation, read_u64};
use crate::kifs_v3::checksum;
use wasm_posix_shared::Errno;

pub(crate) const SEAL_BYTES: usize = 136;
// Seal version 1 and receipt revision 1 named SHA-256 KIFS volumes, which
// only development builds made from 2026-11-27 to 2026-12-03 wrote.
const RETIRED_SHA256_SEAL: u32 = 1;
const FROM_SHA: u32 = 2;
const FROM_CRC: u32 = 3;
const JOURNALED_FROM_SHA: u32 = 4;
const JOURNALED_FROM_CRC: u32 = 5;

// These two slots contain only KIFS volume files. Legacy journals and
// checkpoints in the same numbered slots use separate filenames.
fn target_slot(source: &ActivationRecord) -> u64 {
    u64::from(source.slot == Some(0))
}

fn binding(bytes: &[u8], entropy: &[u8]) -> [u8; 32] {
    // 2026-12-01: Volume identities still need entropy. Keep 224 random
    // bits while using the remaining bytes to check the seal.
    let mut tag = [0; 32];
    tag[..28].copy_from_slice(&entropy[..28]);
    tag[28..].copy_from_slice(&checksum::digest(bytes)[..4]);
    tag
}

/// The predecessor's checksum. The sealed generation itself is CRC32C.
fn seal_format(seal: &[u8]) -> Result<Checksum, Errno> {
    if seal.len() != SEAL_BYTES || seal[..4] != *b"KIFG" {
        return Err(Errno::EIO);
    }
    let version = u32::from_le_bytes(seal[4..8].try_into().unwrap());
    match version {
        RETIRED_SHA256_SEAL => Err(Errno::EOPNOTSUPP),
        FROM_SHA | JOURNALED_FROM_SHA => Ok(Checksum::Sha256),
        FROM_CRC | JOURNALED_FROM_CRC => Ok(Checksum::Crc32c),
        _ => Err(Errno::EIO),
    }
}

/// The seal of the generation after `source`. `journaled` binds the need for a
/// redo journal to it: older readers can select its record and refuse to mount.
pub(crate) fn seal(source: &ActivationRecord, nonce: &[u8; 32], journaled: bool) -> [u8; SEAL_BYTES] {
    let version = match (source.checksum, journaled) {
        (Checksum::Sha256, false) => FROM_SHA,
        (Checksum::Crc32c, false) => FROM_CRC,
        (Checksum::Sha256, true) => JOURNALED_FROM_SHA,
        (Checksum::Crc32c, true) => JOURNALED_FROM_CRC,
    };
    let mut out = [0; SEAL_BYTES];
    out[..4].copy_from_slice(b"KIFG");
    out[4..8].copy_from_slice(&version.to_le_bytes());
    out[8..16].copy_from_slice(&target_slot(source).to_le_bytes());
    out[16..24].copy_from_slice(&source.sequence.to_le_bytes());
    out[24..32].copy_from_slice(&source.generation.to_le_bytes());
    out[32..40].copy_from_slice(&source.slot.map_or(0, |slot| slot + 1).to_le_bytes());
    out[40..72].copy_from_slice(&source.base_digest);
    out[72..104].copy_from_slice(&source.seal_digest);
    out[104..].copy_from_slice(nonce);
    out
}

/// Whether a disk with this seal needs its redo journal.
pub(crate) fn journaled(seal: &[u8; SEAL_BYTES]) -> bool {
    matches!(u32::from_le_bytes(seal[4..8].try_into().unwrap()), JOURNALED_FROM_SHA | JOURNALED_FROM_CRC)
}

/// The generation before a seal, and the one it seals.
pub(crate) fn lineage(seal: &[u8]) -> Result<(ActivationRecord, ActivationRecord), Errno> {
    let previous_checksum = seal_format(seal)?;
    let source = ActivationRecord {
        sequence: read_u64(seal, 16),
        generation: read_u64(seal, 24),
        slot: read_u64(seal, 32).checked_sub(1),
        base_digest: seal[40..72].try_into().unwrap(),
        seal_digest: seal[72..104].try_into().unwrap(),
        checksum: previous_checksum,
    };
    let slot = target_slot(&source);
    if read_u64(seal, 8) != slot { return Err(Errno::EIO); }
    source.validate()?;
    let next = next_activation(Some(&source), ActivationRecord {
        sequence: 0,
        generation: source.generation + 1,
        slot: Some(slot),
        base_digest: source.base_digest,
        seal_digest: binding(seal, &seal[104..]),
        checksum: Checksum::Crc32c,
    })?;
    Ok((source, next))
}

const RECEIPT_REVISION: u32 = 2;

/// KIFR carries fresh entropy and the digests of the complete journal and its
/// index that a disk was made of. The seal binds the receipt through its nonce
/// field. It is 72 bytes long without an index.
pub(crate) fn retirement_receipt(entropy: &[u8], journal: &[u8], index: Option<&[u8]>) -> [u8; 104] {
    let mut receipt = [0; 104];
    receipt[..4].copy_from_slice(b"KIFR");
    receipt[4..8].copy_from_slice(&RECEIPT_REVISION.to_le_bytes());
    receipt[8..40].copy_from_slice(entropy);
    receipt[40..72].copy_from_slice(journal);
    if let Some(index) = index { receipt[72..].copy_from_slice(index); }
    receipt
}

pub(crate) fn retirement_binding(receipt: &[u8]) -> Result<[u8; 32], Errno> {
    if !matches!(receipt.len(), 72 | 104) || receipt[..4] != *b"KIFR"
        || receipt[4..8] != RECEIPT_REVISION.to_le_bytes()
    {
        return Err(Errno::EIO);
    }
    Ok(binding(receipt, &receipt[8..40]))
}

/// The digests of the older journal, and of its index if it had one, that
/// `receipt` allows to be removed. `EIO` when it is not the receipt that the
/// seal of `active` names.
pub(crate) fn retired_digests<'a>(
    active: &ActivationRecord, seal: &[u8], receipt: &'a [u8],
) -> Result<&'a [u8], Errno> {
    if lineage(seal)?.1 != *active || retirement_binding(receipt)?[..] != seal[104..] {
        return Err(Errno::EIO);
    }
    Ok(&receipt[40..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_activation::MAX_SAFE_INTEGER;

    fn predecessor(slot: Option<u64>) -> ActivationRecord {
        ActivationRecord {
            sequence: 12,
            generation: if slot.is_some() { 8 } else { 0 },
            slot,
            base_digest: [7; 32],
            seal_digest: if slot.is_some() { [9; 32] } else { [0; 32] },
            checksum: Checksum::Sha256,
        }
    }

    #[test]
    fn each_attempt_binds_one_volume_and_its_exact_predecessor() {
        for checksum in [Checksum::Sha256, Checksum::Crc32c] {
            for (slot, expected) in [(None, 0), (Some(0), 1), (Some(1), 0), (Some(8), 0)] {
                let source = ActivationRecord { checksum, ..predecessor(slot) };
                let sealed = seal(&source, &[1; 32], false);
                let (previous, next) = lineage(&sealed).unwrap();
                assert_eq!(previous, source);
                assert_eq!(next.slot, Some(expected));
                assert_eq!(next.sequence, source.sequence + 1);
                assert_eq!(next.generation, source.generation + 1);
                assert_eq!(next.base_digest, source.base_digest);
                assert_eq!(next.checksum, Checksum::Crc32c);
                assert_eq!(next.seal_digest[..28], [1; 28]);
                assert_ne!(lineage(&seal(&source, &[2; 32], false)).unwrap().1, next);
                for index in 0..SEAL_BYTES {
                    let mut changed = sealed;
                    changed[index] ^= 1;
                    assert!(lineage(&changed).ok().is_none_or(|(_, other)| other != next), "byte {index}");
                }
                assert!(lineage(&sealed[..SEAL_BYTES - 1]).is_err());
            }
        }
    }

    #[test]
    fn a_receipt_binds_each_older_file_to_the_seal() {
        let source = predecessor(Some(0));
        for index in [None, Some(&[6; 32][..])] {
            let receipt = retirement_receipt(&[4; 32], &[5; 32], index);
            let receipt = &receipt[..if index.is_some() { 104 } else { 72 }];
            let sealed = seal(&source, &retirement_binding(receipt).unwrap(), false);
            let (_, active) = lineage(&sealed).unwrap();
            let digests = [&[5; 32][..], index.unwrap_or_default()].concat();
            assert_eq!(retired_digests(&active, &sealed, receipt), Ok(&digests[..]));
            for at in 0..receipt.len() {
                let mut changed = receipt.to_vec();
                changed[at] ^= 1;
                assert_eq!(retired_digests(&active, &sealed, &changed), Err(Errno::EIO), "byte {at}");
            }
            assert_eq!(retired_digests(&source, &sealed, receipt), Err(Errno::EIO));
        }
        let mut old = retirement_receipt(&[4; 32], &[5; 32], None);
        old[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(retirement_binding(&old[..72]), Err(Errno::EIO));
    }

    #[test]
    fn the_need_for_a_journal_is_bound_to_the_seal() {
        for (checksum, revision) in [(Checksum::Sha256, JOURNALED_FROM_SHA), (Checksum::Crc32c, JOURNALED_FROM_CRC)] {
            let source = ActivationRecord { checksum, ..predecessor(Some(0)) };
            let mut sealed = seal(&source, &[7; 32], true);
            assert_eq!(sealed[4..8], revision.to_le_bytes());
            assert!(journaled(&sealed));
            let (_, active) = lineage(&sealed).unwrap();
            sealed[4..8].copy_from_slice(&(revision - 2).to_le_bytes());
            assert!(!journaled(&sealed));
            assert_ne!(lineage(&sealed).unwrap().1, active);
        }
    }

    #[test]
    fn sha256_kifs_generations_are_retired() {
        let mut retired = seal(&predecessor(Some(0)), &[7; 32], false);
        retired[4..8].copy_from_slice(&RETIRED_SHA256_SEAL.to_le_bytes());
        assert_eq!(lineage(&retired), Err(Errno::EOPNOTSUPP));
    }

    #[test]
    fn refuses_to_wrap_exhausted_activation_counters() {
        for source in [
            ActivationRecord { sequence: MAX_SAFE_INTEGER, ..predecessor(Some(0)) },
            ActivationRecord { generation: MAX_SAFE_INTEGER, ..predecessor(Some(0)) },
        ] {
            assert!(lineage(&seal(&source, &[1; 32], false)).is_err());
        }
    }
}
