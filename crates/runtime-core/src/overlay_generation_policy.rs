//! Which generations of a saved computer may be used, written over or removed.
use wasm_posix_shared::Errno;
use crate::overlay_activation::ActivationRecord;

/// A generation of an older journal and the numbered files it is in. `None`
/// is the first journal, before there were generations: its number is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Generation {
    pub(crate) slot: Option<u64>,
    pub(crate) number: u64,
}

impl Generation {
    pub(crate) fn predecessor_of(self, active: Self) -> bool {
        (self.number > 0 || self.slot.is_none())
            && self.number.checked_add(1) == Some(active.number) && self.slot != active.slot
    }

    /// Whether an unpublished generation's files may be written over.
    pub(crate) fn reusable_after(self, active: Self) -> bool {
        self.slot.is_some() && self.number > active.number && self.slot != active.slot
    }

    /// Whether the next generation may be written into this slot.
    pub(crate) fn may_stage(self, active: Self, source: Option<Self>) -> bool {
        self.slot.is_some() && self.slot != active.slot && source.is_none_or(|source| self.slot != source.slot)
    }

    /// Whether this is older than `source`, the generation `active` was made of.
    pub(crate) fn may_retire(self, active: Self, source: Self) -> bool {
        source.slot.is_some() && source.number > 0 && source.predecessor_of(active)
            && self.slot.is_some() && self.number > 0 && self.number < source.number
            && self.slot != source.slot && self.slot != active.slot
    }

    /// Whether this slot holds only a copy that nothing ever named.
    pub(crate) fn may_reclaim(self, active: Self, source: Self) -> bool {
        active.slot.is_some() && self.slot.is_some() && self.number == 0 && self.slot != active.slot
            && source.number > 0 && source.predecessor_of(active) && self.slot != source.slot
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// No record names any generation.
    Unanchored,
    Active,
    /// Newer than the active one: its activation never happened.
    Unpublished,
    Inactive,
}

/// What a verified generation is to the one the records name. `EIO` when it
/// is in that one's slot and is another.
pub(crate) fn role(active: Option<&ActivationRecord>, candidate: &ActivationRecord) -> Result<Role, Errno> {
    let Some(active) = active else { return Ok(Role::Unanchored) };
    if active.slot == candidate.slot {
        return if active.same_identity(candidate) { Ok(Role::Active) } else { Err(Errno::EIO) };
    }
    Ok(if candidate.generation > active.generation { Role::Unpublished } else { Role::Inactive })
}

/// `EIO` unless `found` is the generation the records name. Without records,
/// files that nobody could verify leave open which one is the latest.
pub(crate) fn require_active(
    active: Option<&ActivationRecord>, found: Option<&ActivationRecord>, unverified: bool,
) -> Result<(), Errno> {
    let proven = match (active, found) {
        (None, _) => !unverified,
        (Some(active), Some(found)) => active.same_identity(found),
        (Some(active), None) => active.slot.is_none(),
    };
    proven.then_some(()).ok_or(Errno::EIO)
}

/// Whether no install of this disk ever finished.
///
/// An install records the image as the predecessor and names its own
/// generation last, before the disk is mounted. Until a record names a
/// generation, nothing has run on the disk, so the host may remove it and
/// install again. Any other fault is damage and never a reason to make the
/// disk again. A torn first record reads as none.
///
/// `installed`: there are an install's files, beyond an image in the first
/// volume. `earlier_journal`: there is a journal in the format before KIFS,
/// which holds somebody's work.
pub(crate) fn install_unfinished(record: Option<&ActivationRecord>, installed: bool, earlier_journal: bool) -> bool {
    let unfinished = match record {
        Some(record) => record.slot.is_none() && record.generation == 0,
        None => !installed,
    };
    unfinished && !earlier_journal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_activation::Checksum;

    fn at(slot: Option<u64>, number: u64) -> Generation {
        Generation { slot, number }
    }

    fn record(slot: Option<u64>, generation: u64, digest: u8) -> ActivationRecord {
        let seal_digest = if slot.is_some() { [digest; 32] } else { [0; 32] };
        ActivationRecord { sequence: 1, generation, slot, base_digest: [7; 32], seal_digest, checksum: Checksum::Sha256 }
    }

    #[test]
    fn a_generation_must_be_the_one_the_records_name() {
        let active = record(Some(1), 3, 9);
        assert_eq!(role(Some(&active), &active), Ok(Role::Active));
        assert_eq!(role(Some(&active), &record(Some(1), 3, 10)), Err(Errno::EIO));
        assert_eq!(role(Some(&active), &record(Some(1), 4, 9)), Err(Errno::EIO));
        assert_eq!(role(Some(&active), &record(Some(2), 4, 9)), Ok(Role::Unpublished));
        assert_eq!(role(Some(&active), &record(Some(2), 2, 9)), Ok(Role::Inactive));
        assert_eq!(role(None, &active), Ok(Role::Unanchored));
        assert_eq!(role(Some(&record(None, 0, 0)), &active), Ok(Role::Unpublished));

        assert_eq!(require_active(Some(&active), Some(&active), true), Ok(()));
        assert_eq!(require_active(Some(&active), None, false), Err(Errno::EIO));
        assert_eq!(require_active(Some(&active), Some(&record(Some(2), 4, 9)), false), Err(Errno::EIO));
        // The first journal has no seal to find.
        assert_eq!(require_active(Some(&record(None, 0, 0)), None, true), Ok(()));
        // Without records, a damaged file may have been the latest.
        assert_eq!(require_active(None, None, false), Ok(()));
        assert_eq!(require_active(None, Some(&active), false), Ok(()));
        assert_eq!(require_active(None, None, true), Err(Errno::EIO));
    }

    #[test]
    fn only_a_disk_that_no_record_names_is_unfinished() {
        let image = record(None, 0, 0);
        // Nothing, or an image that was moved in. Then any point of an install.
        assert!(install_unfinished(None, false, false));
        for installed in [false, true] { assert!(install_unfinished(Some(&image), installed, false)); }
        // Files without a readable record are damage.
        assert!(!install_unfinished(None, true, false));
        // An installed disk stays one, whatever is missing beside it.
        for (slot, generation) in [(0, 1), (1, 2), (0, 9)] {
            for installed in [false, true] {
                assert!(!install_unfinished(Some(&record(Some(slot), generation, 9)), installed, false));
            }
        }
        // An older journal holds work.
        for record in [None, Some(&image)] {
            for installed in [false, true] { assert!(!install_unfinished(record, installed, true)); }
        }
    }

    #[test]
    fn a_predecessor_has_the_number_before_and_another_slot() {
        let active = at(Some(2), 8);
        assert!(at(Some(0), 7).predecessor_of(active));
        for other in [at(Some(0), 9), at(Some(0), 6), at(Some(2), 7), at(Some(0), 0)] {
            assert!(!other.predecessor_of(active));
        }
        assert!(at(None, 0).predecessor_of(at(Some(2), 1)));
        assert!(!at(Some(0), 0).predecessor_of(at(Some(2), 1)));
    }

    #[test]
    fn retirement_keeps_the_active_generation_its_source_and_the_unknown() {
        let (active, source) = (at(Some(2), 8), at(Some(1), 7));
        assert!(at(Some(0), 6).may_retire(active, source));
        for kept in [active, source, at(Some(0), 8), at(Some(0), 9), at(Some(0), 0), at(None, 0)] {
            assert!(!kept.may_retire(active, source));
        }
        assert!(!at(Some(0), 5).may_retire(active, at(Some(1), 6)));

        assert!(at(Some(0), 0).may_reclaim(active, source));
        for kept in [at(Some(2), 0), at(Some(1), 0), at(Some(0), 9), at(None, 0)] {
            assert!(!kept.may_reclaim(active, source));
        }
    }

    #[test]
    fn a_new_generation_never_overwrites_the_active_one_or_its_source() {
        let (active, source) = (at(Some(2), 8), at(Some(1), 7));
        for kept in [active, source, at(Some(1), 0), at(Some(2), 0), at(None, 0)] {
            assert!(!kept.may_stage(active, Some(source)));
        }
        for free in [at(Some(0), 0), at(Some(0), 6), at(Some(0), 8), at(Some(0), 9)] {
            assert!(free.may_stage(active, Some(source)));
        }
        assert!(at(Some(0), 0).may_stage(at(None, 0), None));
        assert!(at(Some(0), 9).reusable_after(active));
        for other in [at(Some(0), 8), at(Some(2), 9), at(None, 9)] { assert!(!other.reusable_after(active)); }
    }
}
