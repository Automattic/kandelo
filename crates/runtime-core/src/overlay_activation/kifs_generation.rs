//! A saved KIFS generation has a mutable volume and an immutable lineage seal.
//! KOGA binds the seal and supplies the expected volume identity.
//!
//! A KIFS generation is always checked with CRC32C. Its predecessor may be
//! a legacy journal generation, whose activation is checked with SHA-256.
use super::{ActivationRecord, Checksum, WIRE_BYTES, from_wire, next_activation, read_u64, to_wire};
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
// The verified source response uses the existing wire flags field. The
// journal requirement belongs to the selected seal, not the predecessor.
const REQUIRED_JOURNAL: u32 = 2;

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

pub(super) fn codec(op: u32, input: &[u8], output: &mut [u8]) -> Result<usize, Errno> {
    if op == 29 {
        if !matches!(input.len(), 64 | 96) || output.len() < 8 + input.len() {
            return Err(Errno::EINVAL);
        }
        let index = input.get(64..).filter(|index| !index.is_empty());
        let receipt = retirement_receipt(&input[..32], &input[32..64], index);
        output[..8 + input.len()].copy_from_slice(&receipt[..8 + input.len()]);
        return Ok(8 + input.len());
    }
    if op == 31 {
        let nonce = retirement_binding(input)?;
        output.get_mut(..32).ok_or(Errno::EINVAL)?.copy_from_slice(&nonce);
        return Ok(32);
    }
    if input.len() < WIRE_BYTES { return Err(Errno::EINVAL); }
    let authority = from_wire(&input[..WIRE_BYTES])?;
    authority.validate()?;
    let payload = &input[WIRE_BYTES..];
    match op {
        26 => {
            // A legacy predecessor names its CRC32C successor explicitly
            // (`[1]`); the retired SHA-256 successor had no marker.
            let journaled = match (authority.checksum, payload.get(32..)) {
                (Checksum::Sha256, Some([1])) | (Checksum::Crc32c, Some([])) => false,
                (_, Some([2])) => true,
                _ => return Err(Errno::EINVAL),
            };
            if output.len() < SEAL_BYTES { return Err(Errno::EINVAL); }
            let nonce = payload[..32].try_into().unwrap();
            output[..SEAL_BYTES].copy_from_slice(&seal(&authority, nonce, journaled));
            Ok(SEAL_BYTES)
        }
        27 | 28 => {
            if output.len() < WIRE_BYTES { return Err(Errno::EINVAL); }
            let (source, next) = lineage(payload)?;
            let record = match op {
                27 if next == authority => source,
                28 if source == authority => next,
                _ => return Err(Errno::EIO),
            };
            output[..WIRE_BYTES].copy_from_slice(&to_wire(&record));
            if op == 27 && journaled(payload.try_into().map_err(|_| Errno::EIO)?) {
                let flags = u32::from_le_bytes(output[28..32].try_into().unwrap());
                output[28..32].copy_from_slice(&(flags | REQUIRED_JOURNAL).to_le_bytes());
            }
            Ok(WIRE_BYTES)
        }
        30 => {
            if payload.len() < SEAL_BYTES { return Err(Errno::EINVAL); }
            let (seal, receipt) = payload.split_at(SEAL_BYTES);
            let digests = retired_digests(&authority, seal, receipt)?;
            if output.len() < digests.len() { return Err(Errno::EINVAL); }
            output[..digests.len()].copy_from_slice(digests);
            Ok(digests.len())
        }
        _ => Err(Errno::EINVAL),
    }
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

    fn stage(source: &ActivationRecord, nonce: u8) -> [u8; SEAL_BYTES] {
        let mut seal = [0; SEAL_BYTES];
        let successor: &[u8] = if source.checksum == Checksum::Sha256 { &[1] } else { &[] };
        let input = [to_wire(source).as_slice(), &[nonce; 32], successor].concat();
        assert_eq!(codec(26, &input, &mut seal), Ok(SEAL_BYTES));
        seal
    }

    #[test]
    fn each_attempt_binds_one_volume_and_its_exact_predecessor() {
        for (slot, expected) in [(None, 0), (Some(0), 1), (Some(1), 0), (Some(8), 0)] {
            let source = predecessor(slot);
            let seal = stage(&source, 1);
            let mut result = [0; WIRE_BYTES];
            let input = [to_wire(&source).as_slice(), &seal].concat();
            assert_eq!(codec(28, &input, &mut result), Ok(WIRE_BYTES));
            let next = from_wire(&result).unwrap();
            assert_eq!(next.slot, Some(expected));
            assert_eq!(next.sequence, source.sequence + 1);
            assert_eq!(next.generation, source.generation + 1);
            assert_eq!(next.base_digest, source.base_digest);
            let verify = |seal: &[u8], out: &mut [u8]| {
                codec(27, &[to_wire(&next).as_slice(), seal].concat(), out)
            };
            assert_eq!(verify(&seal, &mut result), Ok(WIRE_BYTES));
            assert_eq!(from_wire(&result).unwrap(), source);
            assert_eq!(verify(&stage(&source, 2), &mut result), Err(Errno::EIO));
            for index in [0, 4, 8, 16, 24, 32, 40, 72, 104] {
                let mut changed = seal;
                changed[index] ^= 1;
                assert!(verify(&changed, &mut result).is_err());
            }
            assert!(verify(&seal[..135], &mut result).is_err());
            assert_eq!(result, to_wire(&source));
        }
    }

    #[test]
    fn retirement_evidence_binds_each_predecessor_file_to_the_activated_seal() {
        let source = predecessor(Some(0));
        for size in [64, 96] {
            let mut receipt = [0; 104];
            let input = (0..size as u8).collect::<Vec<_>>();
            let length = codec(29, &input, &mut receipt).unwrap();
            let receipt = &receipt[..length];
            let mut seal = [0; SEAL_BYTES];
            assert_eq!(receipt[4..8], 2u32.to_le_bytes());
            let nonce = retirement_binding(receipt).unwrap();
            codec(26, &[&to_wire(&source)[..], &nonce[..], &[1]].concat(), &mut seal).unwrap();
            assert_eq!(seal[4..8], 2u32.to_le_bytes());
            let (previous, active) = lineage(&seal).unwrap();
            assert_eq!(previous, source);
            assert_eq!(active.checksum, Checksum::Crc32c);
            let mut proof = [&to_wire(&active)[..], &seal, receipt].concat();
            let mut files = [0; 64];
            assert_eq!(codec(30, &proof, &mut files), Ok(size - 32));
            assert_eq!(&files[..size - 32], &input[32..]);
            *proof.last_mut().unwrap() ^= 1;
            assert_eq!(codec(30, &proof, &mut files), Err(Errno::EIO));
        }
    }

    #[test]
    fn crc_lineage_keeps_generation_identity_entropy_and_requires_the_expected_seal() {
        let source = ActivationRecord { checksum: Checksum::Crc32c, ..predecessor(Some(0)) };
        let seal = stage(&source, 7);
        assert_eq!(seal[4..8], 3u32.to_le_bytes());
        let (previous, active) = lineage(&seal).unwrap();
        assert_eq!(previous, source);
        assert_eq!(active.checksum, Checksum::Crc32c);
        assert_eq!(active.seal_digest[..28], [7; 28]);

        let mut damaged = seal;
        damaged[135] ^= 1;
        let input = [to_wire(&active).as_slice(), &damaged].concat();
        assert_eq!(codec(27, &input, &mut [0; WIRE_BYTES]), Err(Errno::EIO));
    }

    #[test]
    fn journal_requirement_is_bound_to_the_selected_generation() {
        for (checksum, revision) in [(Checksum::Sha256, JOURNALED_FROM_SHA),
                                      (Checksum::Crc32c, JOURNALED_FROM_CRC)] {
            let source = ActivationRecord { checksum, ..predecessor(Some(0)) };
            let mut seal = [0; SEAL_BYTES];
            let input = [to_wire(&source).as_slice(), &[7; 32], &[2]].concat();
            assert_eq!(codec(26, &input, &mut seal), Ok(SEAL_BYTES));
            assert_eq!(seal[4..8], revision.to_le_bytes());
            let (_, active) = lineage(&seal).unwrap();
            assert_eq!(active.checksum, Checksum::Crc32c);
            let mut response = [0; WIRE_BYTES];
            let verify = |seal: &[u8], out: &mut [u8]| {
                codec(27, &[to_wire(&active).as_slice(), seal].concat(), out)
            };
            assert_eq!(verify(&seal, &mut response), Ok(WIRE_BYTES));
            let flags = u32::from_le_bytes(response[28..32].try_into().unwrap());
            assert_eq!(flags & REQUIRED_JOURNAL, REQUIRED_JOURNAL);
            seal[4..8].copy_from_slice(&(revision - 2).to_le_bytes());
            assert_eq!(verify(&seal, &mut response), Err(Errno::EIO));
        }
    }

    #[test]
    fn sha256_kifs_generations_are_retired() {
        let source = predecessor(Some(0));
        let mut seal = [0; SEAL_BYTES];
        let unmarked = [to_wire(&source).as_slice(), &[7; 32]].concat();
        assert_eq!(codec(26, &unmarked, &mut seal), Err(Errno::EINVAL));

        let mut retired = stage(&source, 7);
        retired[4..8].copy_from_slice(&RETIRED_SHA256_SEAL.to_le_bytes());
        let active = ActivationRecord { checksum: Checksum::Sha256, ..lineage(&stage(&source, 7)).unwrap().1 };
        let input = [to_wire(&active).as_slice(), &retired].concat();
        assert_eq!(codec(27, &input, &mut [0; WIRE_BYTES]), Err(Errno::EOPNOTSUPP));

        let mut receipt = [0; 72];
        let length = codec(29, &[3; 64], &mut receipt).unwrap();
        receipt[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(retirement_binding(&receipt[..length]), Err(Errno::EIO));
    }

    #[test]
    fn refuses_to_wrap_exhausted_activation_counters() {
        for source in [
            ActivationRecord { sequence: MAX_SAFE_INTEGER, ..predecessor(Some(0)) },
            ActivationRecord { generation: MAX_SAFE_INTEGER, ..predecessor(Some(0)) },
        ] {
            let seal = stage(&source, 1);
            assert!(lineage(&seal).is_err());
        }
    }
}
