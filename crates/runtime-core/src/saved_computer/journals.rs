//! Computers whose changes to their image are in a journal, the format before
//! KIFS disks: choosing the generation in force, converting and compacting it.
//!
//! The first journal is `journal`. A compaction writes the next generation to
//! numbered files: `g0.journal`, `g0.index` and `g0.seal`, which has the
//! digests of the other two and says what they were made of. The journal then
//! grows past what is sealed.
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use wasm_posix_shared::Errno;

#[cfg(test)]
mod tests;

use super::controls::Controls;
use super::files::{DiskHost, File, Files};
use super::{Refusal, volume_name};
use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::overlay_generation_policy::{Generation, Role, require_active, role};
use crate::overlay_recovery::{CONVERSION_BYTES, SourceEvidence, SourceKind, SourceVerdict};
use crate::overlay_seal::{Seal, Source};
use crate::persistent_overlay::{self, journal_header_base_digest};
use crate::persistent_overlay_index::CheckpointHeader;
use crate::positioned_storage::PositionedStorage;
use crate::rootfs::{self, ByteReq};

/// Slots a compaction takes in turn.
const RING: [u64; 3] = [0, 1, 2];
/// Slots looked at even when no file name shows them.
const FIRST_SLOTS: u64 = 4;
const MAX_NUMBER: u64 = (1 << 53) - 1;
/// How much a journal may grow past its seal.
pub(super) const TAIL_BYTES: u64 = 32 * 1024 * 1024;

/// Why the kernel did not take a journal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fault {
    Refused(Errno),
    /// It ran out of memory before it changed anything.
    TooLarge,
    /// The host could not read or write a file.
    Storage(Errno),
}

impl From<Fault> for Refusal {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Refused(error) | Fault::Storage(error) => Self::Failed(error),
            Fault::TooLarge => Self::Failed(Errno::ENOMEM),
        }
    }
}

/// The kernel's part. The tests have a model of it.
pub(super) trait Tree<H: DiskHost>: Send + Sync {
    /// Apply `journal`, sealed up to `index.1` with the index `index.0`, to
    /// the loaded image and keep changes in it from now on.
    fn enable(&self, journal: &File<H>, index: Option<(&File<H>, u64)>) -> Result<(), Fault>;
    fn convert(&self, source: &File<H>, target: &File<H>, index: &File<H>) -> Result<(), Fault>;
    fn prepare(&self, target: &File<H>) -> Result<(), Errno>;
    fn checkpoint(&self, index: &File<H>) -> Result<(), Errno>;
    fn activate(&self) -> Result<(), Errno>;
    fn cancel(&self);
    /// Keep no more changes: the records may not name the journal in use.
    fn refuse_writes(&self, error: Errno);
    fn under_pressure(&self) -> bool;
}

/// The mounted `/`.
pub(super) struct Rootfs<H> {
    pub(super) files: Files<H>,
    pub(super) base_digest: [u8; 32],
    pub(super) resizable: bool,
}

impl<H: DiskHost> Tree<H> for Rootfs<H> {
    fn enable(&self, journal: &File<H>, index: Option<(&File<H>, u64)>) -> Result<(), Fault> {
        let mut source = |request: ByteReq, bytes: &mut [u8]| match request {
            ByteReq::Image { offset } => self.files.host.image_read(offset, bytes),
            _ => Err(Errno::ENOSYS),
        };
        let (journal, base, source) = (journal.boxed(), self.base_digest, &mut source);
        self.files.attempt(|| match (index, self.resizable) {
            (Some((index, end)), true) => {
                rootfs::enable_resizable_persistence_indexed(journal, index.boxed(), base, end, source)
            }
            (Some((index, end)), false) => {
                rootfs::enable_fixed_persistence_indexed(journal, index.boxed(), base, end, source)
            }
            (None, true) => rootfs::enable_resizable_persistence(journal, base, source),
            (None, false) => rootfs::enable_fixed_persistence(journal, base, source),
        })
        .map_err(|fault| match fault {
            Fault::Refused(Errno::ENOMEM) if rootfs::persistence_recovery_is_pristine() => Fault::TooLarge,
            fault => fault,
        })
    }

    fn convert(&self, source: &File<H>, target: &File<H>, index: &File<H>) -> Result<(), Fault> {
        let mut source = source.clone();
        self.files.attempt(|| {
            let base = persistent_overlay::read_overlay_base_digest(&mut source)?;
            if self.resizable {
                persistent_overlay::convert_unindexed_resizable_journal(&mut source, target.clone(), index.clone(), base)
            } else {
                persistent_overlay::convert_unindexed_fixed_journal(&mut source, target.clone(), index.clone(), base)
            }
            .map(drop)
        })
    }

    fn prepare(&self, target: &File<H>) -> Result<(), Errno> {
        rootfs::prepare_persistence_compaction(target.boxed())
    }

    fn checkpoint(&self, index: &File<H>) -> Result<(), Errno> {
        rootfs::checkpoint_prepared_persistence(index.boxed())
    }

    fn activate(&self) -> Result<(), Errno> {
        rootfs::activate_persistence_compaction()
    }

    fn cancel(&self) {
        rootfs::cancel_persistence_compaction();
    }

    fn refuse_writes(&self, error: Errno) {
        rootfs::refuse_persistence(error);
    }

    fn under_pressure(&self) -> bool {
        rootfs::journal_state_memory_pressure()
    }
}

/// A generation and its files.
pub(super) struct Journal<H: DiskHost> {
    pub(super) journal: File<H>,
    pub(super) index: Option<File<H>>,
    place: Generation,
    /// What the seal covers of the journal; 0 for the first one.
    sealed: u64,
    source: Option<Source>,
    /// The generation this start converted it from.
    converted_from: Option<Generation>,
    /// `None` for the first journal, which may not have its header yet.
    identity: Option<ActivationRecord>,
    /// The generation in each slot, 0 where none is proven.
    known: BTreeMap<u64, u64>,
    /// Slots of generations that were never named, by their number.
    reusable: BTreeMap<u64, u64>,
}

impl<H: DiskHost> Journal<H> {
    /// What a record of this generation says.
    pub(super) fn identity(&self) -> Result<ActivationRecord, Refusal> {
        match &self.identity {
            Some(identity) => Ok(identity.clone()),
            None => Ok(named(self.place, header_base(&self.journal)?, [0; 32])),
        }
    }

    /// The generation this one was made of, which must survive until the next.
    fn protected(&self) -> Option<Generation> {
        self.converted_from.or_else(|| {
            let slot = self.source.as_ref()?.slot;
            Some(Generation { slot, number: self.number_in(slot) })
        })
    }

    fn number_in(&self, slot: Option<u64>) -> u64 {
        slot.and_then(|slot| self.known.get(&slot).copied()).unwrap_or(0)
    }

    fn may_stage(&self, slot: u64) -> bool {
        let target = Generation { slot: Some(slot), number: self.number_in(Some(slot)) };
        target.may_stage(self.place, self.protected())
    }

    fn reusable(&self) -> Option<u64> {
        self.reusable.get(&(self.place.number + 1)).copied().filter(|slot| self.may_stage(*slot))
    }

    pub(super) fn left(self) -> Left {
        Left { place: self.place, source: self.source }
    }

    /// Whether the journal has grown enough past its seal to compact it.
    pub(super) fn needs_compaction(&self, tree: &impl Tree<H>, tail: u64) -> Result<bool, Errno> {
        Ok(self.journal.clone().len()?.saturating_sub(self.sealed) >= tail || tree.under_pressure())
    }
}

fn named(place: Generation, base_digest: [u8; 32], seal_digest: [u8; 32]) -> ActivationRecord {
    ActivationRecord {
        sequence: 0,
        generation: place.number,
        slot: place.slot,
        base_digest,
        seal_digest,
        checksum: Checksum::Sha256,
    }
}

/// The digest of the image that a journal changes.
fn header_base<H: DiskHost>(journal: &File<H>) -> Result<[u8; 32], Refusal> {
    let mut journal = journal.clone();
    let mut header = [0; persistent_overlay::HEADER_BYTES];
    if journal.len()? < header.len() as u64 {
        return Err(Refusal::NoGeneration);
    }
    journal.read_exact_at(0, &mut header)?;
    journal_header_base_digest(&header).map_err(|_| Refusal::NoGeneration)
}

/// Whether an index is of the kind that conversion replaces.
fn outdated<H: DiskHost>(index: &File<H>) -> Result<bool, Refusal> {
    let mut index = index.clone();
    let mut header = [0; CheckpointHeader::BYTES];
    if index.len()? < header.len() as u64 {
        return Err(Refusal::NoGeneration);
    }
    index.read_exact_at(0, &mut header)?;
    let header = CheckpointHeader::decode(&header).map_err(|_| Refusal::NoGeneration)?;
    Ok(header.requires_conversion())
}

fn proven(result: Result<(), Errno>) -> Result<(), Refusal> {
    result.map_err(|_| Refusal::NoGeneration)
}

/// Sizes at which work starts. The tests use small ones.
#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub(super) convert: u64,
    pub(super) tail: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self { convert: CONVERSION_BYTES, tail: TAIL_BYTES }
    }
}

/// Mount the journal in force, or start the first one.
pub(super) async fn open<H: DiskHost>(
    files: &Files<H>,
    tree: &impl Tree<H>,
    limits: Limits,
    require_existing: bool,
) -> Result<Journal<H>, Refusal> {
    let mut controls = Controls::open(files).await?;
    let mut journal = choose(files, tree, limits, require_existing, &mut controls).await?;
    record(files, &mut controls, &journal).await.map_err(Refusal::unconfirmed)?;
    drop(controls);
    collect_at_start(files, &mut journal).await?;
    if journal.needs_compaction(tree, limits.tail)? {
        match compact(files, tree, &mut journal, &AtomicBool::new(false)).await {
            Err(Refusal::Failed(Errno::ENOSPC)) => {
                files.cleanup_failed("Boot compaction deferred", Errno::ENOSPC);
            }
            result => { result?; }
        }
    }
    Ok(journal)
}

async fn record<H: DiskHost>(files: &Files<H>, controls: &mut Controls<H>, journal: &Journal<H>) -> Result<(), Refusal> {
    controls.prepare().await?;
    // A new journal must not lose its name after somebody saved to it.
    files.host.flush_names()?;
    let next = controls.next(journal.identity()?)?;
    controls.publish(next)?;
    Ok(())
}

/// Before anything is written, the records must name what is there.
async fn anchor<H: DiskHost>(controls: &mut Controls<H>, identity: ActivationRecord) -> Result<(), Refusal> {
    controls.prepare().await?;
    if controls.current().is_some() {
        return proven(require_active(controls.current(), Some(&identity), false));
    }
    let next = controls.next(identity)?;
    Ok(controls.publish(next)?)
}

/// What a start knows about the numbered files.
struct Inventory<H: DiskHost> {
    /// Verified generations, the newest last.
    sealed: Vec<Journal<H>>,
    /// The lengths of a journal and its seal that do not prove a generation.
    unverified: BTreeMap<u64, (u64, u64)>,
    slots: BTreeSet<u64>,
    known: BTreeMap<u64, u64>,
    reusable: BTreeMap<u64, u64>,
    any_file: bool,
}

async fn inventory<H: DiskHost>(files: &Files<H>) -> Result<Inventory<H>, Refusal> {
    let named_slots = super::journal_slots(files).await?;
    let mut found = Inventory {
        sealed: Vec::new(),
        unverified: BTreeMap::new(),
        slots: (0..FIRST_SLOTS).chain(named_slots.iter().copied()).collect(),
        known: named_slots.into_iter().map(|slot| (slot, 0)).collect(),
        reusable: BTreeMap::new(),
        any_file: false,
    };
    for &slot in &found.slots {
        let mut journal = files.open(&volume_name(slot, "journal")).await?;
        let mut seal = files.open(&volume_name(slot, "seal")).await?;
        let mut index = files.open(&volume_name(slot, "index")).await?;
        found.any_file |= journal.is_some() || seal.is_some() || index.is_some();
        let verified = match (&mut seal, &mut journal) {
            (Some(seal), Some(journal)) => match Seal::verify(seal, journal, index.as_mut(), None, true)? {
                Some(record) => Some((record, seal.digest()?)),
                None => None,
            },
            _ => None,
        };
        let Some((record, seal_digest)) = verified else {
            let lengths = [&mut journal, &mut seal, &mut index]
                .map(|file| file.as_mut().map_or(Ok(0), PositionedStorage::len));
            let [journal, seal, index] = lengths;
            let (journal, seal) = (journal?, seal?);
            if journal > 0 || seal > 0 || index? > 0 {
                found.unverified.insert(slot, (journal, seal));
            }
            continue;
        };
        let place = Generation { slot: Some(slot), number: record.generation };
        found.known.insert(slot, record.generation);
        found.sealed.push(Journal {
            journal: journal.ok_or(Errno::EIO)?,
            index: index.filter(|_| record.index_length.is_some()),
            place,
            sealed: record.journal_length,
            source: record.source,
            converted_from: None,
            identity: Some(named(place, record.base_digest, seal_digest)),
            known: BTreeMap::new(),
            reusable: BTreeMap::new(),
        });
    }
    Ok(found)
}

async fn choose<H: DiskHost>(
    files: &Files<H>,
    tree: &impl Tree<H>,
    limits: Limits,
    require_existing: bool,
    controls: &mut Controls<H>,
) -> Result<Journal<H>, Refusal> {
    let active = controls.current().cloned();
    let mut found = inventory(files).await?;
    let mut named = None;
    let mut candidates = Vec::new();
    for journal in core::mem::take(&mut found.sealed) {
        let identity = journal.identity()?;
        match role(active.as_ref(), &identity).map_err(|_| Refusal::NoGeneration)? {
            Role::Unanchored => {}
            Role::Active => named = Some(identity),
            Role::Unpublished => {
                found.reusable.insert(journal.place.number, journal.place.slot.ok_or(Errno::EIO)?);
                continue;
            }
            Role::Inactive => continue,
        }
        candidates.push(journal);
    }
    let unproven = found.unverified.values().any(|(journal, seal)| *journal > 0 || *seal > 0);
    proven(require_active(active.as_ref(), named.as_ref(), unproven))?;
    candidates.sort_by_key(|journal| journal.place.number);
    if candidates.windows(2).any(|pair| pair[0].place.number == pair[1].place.number) {
        return Err(Refusal::NoGeneration);
    }
    let mut unresolved = false;
    if active.is_none() {
        candidates = without_records(files, candidates, &mut found, &mut unresolved).await?;
    }
    if let Some(mut newest) = candidates.pop() {
        drop(candidates);
        if unresolved {
            return Err(Refusal::NoGeneration);
        }
        newest.known = found.known;
        newest.reusable = found.reusable;
        let convert = match &newest.index {
            Some(index) => newest.journal.len()? >= limits.convert && outdated(index)?,
            None => false,
        };
        anchor(controls, newest.identity()?).await?;
        return mount(files, tree, newest, &found.slots, convert).await;
    }

    let create = !found.any_file && !require_existing;
    let first = if create { Some(files.create("journal").await?) } else { files.open("journal").await? };
    let mut first = first.ok_or(Refusal::NoGeneration)?;
    let length = first.len()?;
    if length == 0 && (found.any_file || require_existing || active.is_some()) {
        return Err(Refusal::NoGeneration);
    }
    let journal = Journal {
        journal: first,
        index: None,
        place: Generation { slot: None, number: 0 },
        sealed: 0,
        source: None,
        converted_from: None,
        identity: None,
        known: found.known,
        reusable: found.reusable,
    };
    if length > 0 {
        anchor(controls, journal.identity()?).await?;
    }
    mount(files, tree, journal, &found.slots, length >= limits.convert).await
}

/// A computer from before there were records. Each seal says what it was made
/// of, and a source that changed afterwards is newer than what was made of it.
/// Drops what was overtaken. `unresolved` tells whether the newest generation
/// left may have been overtaken by a source that nobody can verify.
async fn without_records<H: DiskHost>(
    files: &Files<H>,
    candidates: Vec<Journal<H>>,
    found: &mut Inventory<H>,
    unresolved: &mut bool,
) -> Result<Vec<Journal<H>>, Refusal> {
    let mut sizes = Vec::new();
    for journal in &candidates {
        sizes.push((journal.place, journal.journal.clone().len()?));
    }
    let mut superseded = BTreeSet::new();
    let mut left = Vec::new();
    for journal in candidates {
        let verdict = verdict(files, &journal, &sizes, &superseded, &found.unverified).await?;
        let slot = journal.place.slot.ok_or(Errno::EIO)?;
        *unresolved = verdict == SourceVerdict::Unresolved;
        match verdict {
            SourceVerdict::Superseded => { superseded.insert(slot); }
            SourceVerdict::Stale => {}
            _ => {
                left.push((journal, *unresolved));
                continue;
            }
        }
        found.reusable.insert(journal.place.number, slot);
    }
    *unresolved = left.last().is_some_and(|(_, unresolved)| *unresolved);
    Ok(left.into_iter().map(|(journal, _)| journal).collect())
}

async fn verdict<H: DiskHost>(
    files: &Files<H>,
    journal: &Journal<H>,
    sizes: &[(Generation, u64)],
    superseded: &BTreeSet<u64>,
    unverified: &BTreeMap<u64, (u64, u64)>,
) -> Result<SourceVerdict, Refusal> {
    let Some(source) = &journal.source else { return Ok(SourceVerdict::Eligible) };
    if source.slot == journal.place.slot {
        return Ok(SourceEvidence { kind: SourceKind::SelfBound, ..Default::default() }.classify());
    }
    let Some(slot) = source.slot else {
        let mut first = files.open("journal").await?;
        let mut evidence = SourceEvidence {
            kind: SourceKind::Unsealed,
            expected_length: source.length,
            observed_length: first.as_mut().map_or(Ok(0), PositionedStorage::len)?,
            has_digest: source.digest.is_some(),
            ..Default::default()
        };
        if let (SourceVerdict::VerifyDigest, Some(first)) = (evidence.classify(), &first) {
            evidence.digest_matches = Some(source.digest == Some(first.digest()?));
        }
        return Ok(evidence.classify());
    };
    let reused = sizes.iter().any(|(place, _)| place.slot == Some(slot));
    let predecessor = sizes.iter()
        .find(|(place, _)| place.slot == Some(slot) && place.predecessor_of(journal.place));
    let (unverified_length, unverified_seal_length) = unverified.get(&slot).copied().unwrap_or_default();
    Ok(SourceEvidence {
        kind: SourceKind::Sealed,
        expected_length: source.length,
        observed_length: predecessor.map_or(unverified_length, |(_, length)| *length),
        unverified_seal_length,
        verified_predecessor: predecessor.is_some(),
        superseded_predecessor: predecessor.is_some() && superseded.contains(&slot),
        slot_reused: reused,
        ..Default::default()
    }
    .classify())
}

/// Have the kernel take `journal`, or a converted copy: at once when `convert`
/// is set, and when the journal needs more memory than there is.
async fn mount<H: DiskHost>(
    files: &Files<H>,
    tree: &impl Tree<H>,
    journal: Journal<H>,
    slots: &BTreeSet<u64>,
    convert: bool,
) -> Result<Journal<H>, Refusal> {
    let empty = journal.journal.clone().len()? == 0;
    let mut journal = journal;
    if convert {
        match self::convert(files, tree, &mut journal, slots).await {
            Err(Unconverted::Target | Unconverted::Other(Refusal::Failed(Errno::ENOSPC))) => {}
            Err(Unconverted::Other(refusal)) => return Err(refusal),
            Ok(converted) => return Ok(converted),
        }
    }
    let end = journal.sealed;
    let result = tree.enable(&journal.journal, journal.index.as_ref().map(|index| (index, end)));
    match result {
        Ok(()) => Ok(keep(journal)),
        Err(Fault::TooLarge) if !convert && !empty => match self::convert(files, tree, &mut journal, slots).await {
            Ok(converted) => Ok(converted),
            Err(Unconverted::Target) => Err(Refusal::Failed(Errno::EIO)),
            Err(Unconverted::Other(refusal)) => Err(refusal),
        },
        Err(Fault::Refused(Errno::EIO)) if !empty => Err(Refusal::NoGeneration),
        Err(fault) => Err(fault.into()),
    }
}

/// Remember only the slots this generation's successors may take.
fn keep<H: DiskHost>(mut journal: Journal<H>) -> Journal<H> {
    let place = journal.place;
    journal.reusable.retain(|number, slot| Generation { slot: Some(*slot), number: *number }.reusable_after(place));
    if let Some(slot) = place.slot {
        journal.known.insert(slot, place.number);
    }
    journal
}

enum Unconverted {
    /// The kernel did not take the copy. That says nothing about its source.
    Target,
    Other(Refusal),
}

impl<E: Into<Refusal>> From<E> for Unconverted {
    fn from(error: E) -> Self {
        Self::Other(error.into())
    }
}

/// Write a copy with an index as the next generation and have the kernel take
/// it. The records name it afterwards.
async fn convert<H: DiskHost>(
    files: &Files<H>,
    tree: &impl Tree<H>,
    source: &mut Journal<H>,
    slots: &BTreeSet<u64>,
) -> Result<Journal<H>, Unconverted> {
    let slot = conversion_slot(source, slots)?;
    source.known.insert(slot, 0);
    let place = Generation { slot: Some(slot), number: next_number(source.place)? };
    let mut target = files.create(&volume_name(slot, "journal")).await?;
    let mut index = files.create(&volume_name(slot, "index")).await?;
    let mut seal = files.create(&volume_name(slot, "seal")).await?;
    let copy = (|| {
        seal.empty()?;
        target.empty()?;
        index.empty()?;
        let length = source.journal.len()?;
        let base = header_base(&source.journal)?;
        match tree.convert(&source.journal, &target, &index) {
            Err(Fault::Refused(Errno::EIO)) => return Err(Refusal::NoGeneration.into()),
            result => result?,
        }
        let made_of = made_of(source.place, &source.journal, length)?;
        let (identity, sealed) = write_seal(place, base, made_of.clone(), &mut target, &mut index, &mut seal)?;
        files.host.flush_names()?;
        match tree.enable(&target, Some((&index, sealed))) {
            Err(Fault::Refused(Errno::EIO)) => return Err(Unconverted::Target),
            result => result?,
        }
        Ok((made_of, identity, sealed))
    })();
    match copy {
        Ok((made_of, identity, sealed)) => Ok(keep(Journal {
            journal: target,
            index: Some(index),
            place,
            sealed,
            source: Some(made_of),
            converted_from: Some(source.place),
            identity: Some(identity),
            known: core::mem::take(&mut source.known),
            reusable: core::mem::take(&mut source.reusable),
        })),
        Err(error) => {
            discard(files, &mut seal, &mut index, &mut target);
            Err(error)
        }
    }
}

fn conversion_slot<H: DiskHost>(source: &Journal<H>, slots: &BTreeSet<u64>) -> Result<u64, Refusal> {
    let first = source.place.slot.is_none().then_some(0).filter(|slot| source.may_stage(*slot));
    let vacant = || slots.iter().copied().find(|slot| source.number_in(Some(*slot)) == 0 && source.may_stage(*slot));
    let beyond = || {
        let next = slots.last().map_or(0, |last| last + 1);
        (next..next.saturating_add(3).min(MAX_NUMBER)).find(|slot| source.may_stage(*slot))
    };
    source.reusable().or(first).or_else(vacant).or_else(beyond).ok_or(Refusal::NoGeneration)
}

fn next_number(place: Generation) -> Result<u64, Errno> {
    Some(place.number + 1).filter(|number| *number <= MAX_NUMBER).ok_or(Errno::EOVERFLOW)
}

/// What a seal says about its source. The first journal has no seal of its
/// own, so the new one has its digest.
fn made_of<H: DiskHost>(place: Generation, journal: &File<H>, length: u64) -> Result<Source, Errno> {
    let digest = if place.slot.is_none() { Some(journal.digest()?) } else { None };
    Ok(Source { slot: place.slot, length, digest })
}

/// Seal a new generation and read all of it back.
fn write_seal<H: DiskHost>(
    place: Generation,
    base: [u8; 32],
    source: Source,
    journal: &mut File<H>,
    index: &mut File<H>,
    seal: &mut File<H>,
) -> Result<(ActivationRecord, u64), Errno> {
    let record = Seal::write(place.number, base, Some(source), journal, Some(index), seal)?;
    Seal::verify(seal, journal, Some(index), Some(base), false)?.ok_or(Errno::EIO)?;
    Ok((named(place, base, seal.digest()?), record.journal_length))
}

/// Give back the space of a copy that nothing names. The seal goes first:
/// without it the rest proves nothing.
fn discard<H: DiskHost>(files: &Files<H>, seal: &mut File<H>, index: &mut File<H>, journal: &mut File<H>) {
    for file in [seal, index, journal] {
        if let Err(error) = file.empty() {
            files.cleanup_failed("Could not empty an unfinished journal generation", error);
            return;
        }
    }
}

/// Write the changes without their history as the next generation. Returns
/// false when `stopped` was set before the copy.
pub(super) async fn compact<H: DiskHost>(
    files: &Files<H>,
    tree: &impl Tree<H>,
    active: &mut Journal<H>,
    stopped: &AtomicBool,
) -> Result<bool, Refusal> {
    let place = Generation { slot: Some(ring_slot(active)?), number: next_number(active.place)? };
    let slot = place.slot.ok_or(Errno::EINVAL)?;
    let mut controls = Controls::open(files).await?;
    anchor(&mut controls, active.identity()?).await?;
    let mut target = files.create(&volume_name(slot, "journal")).await?;
    let mut seal = files.create(&volume_name(slot, "seal")).await?;
    let mut index = files.create(&volume_name(slot, "index")).await?;
    if stopped.load(Ordering::Relaxed) {
        return Ok(false);
    }
    // From here nothing waits, so nobody changes the source meanwhile.
    let base = controls.current().ok_or(Errno::EINVAL)?.base_digest;
    let mut prepared = false;
    let copy = (|| {
        seal.empty()?;
        target.empty()?;
        index.empty()?;
        tree.prepare(&target)?;
        prepared = true;
        let length = active.journal.len()?;
        tree.checkpoint(&index)?;
        let made_of = made_of(active.place, &active.journal, length)?;
        let (identity, sealed) = write_seal(place, base, made_of.clone(), &mut target, &mut index, &mut seal)?;
        let next = controls.next(identity.clone())?;
        // Flushing a file covers its contents. A record may only name files
        // whose names are durable.
        files.host.flush_names()?;
        tree.activate().and_then(|()| controls.publish(next)).map_err(|error| {
            tree.refuse_writes(error);
            Refusal::Unconfirmed(error)
        })?;
        Ok((made_of, identity, sealed))
    })();
    let (made_of, identity, sealed) = match copy {
        Ok(copy) => copy,
        Err(refusal @ Refusal::Unconfirmed(_)) => return Err(refusal),
        Err(refusal) => {
            if prepared {
                tree.cancel();
            }
            discard(files, &mut seal, &mut index, &mut target);
            return Err(refusal);
        }
    };
    drop(seal);
    let next = Journal {
        journal: target,
        index: Some(index),
        place,
        sealed,
        source: Some(made_of),
        converted_from: None,
        identity: Some(identity),
        known: core::mem::take(&mut active.known),
        reusable: core::mem::take(&mut active.reusable),
    };
    let previous = core::mem::replace(active, keep(next)).left();
    retire_older(files, active, previous.place).await;
    previous.retire_first(files).await;
    Ok(true)
}

fn ring_slot<H: DiskHost>(active: &Journal<H>) -> Result<u64, Refusal> {
    let after = active.place.slot.and_then(|slot| RING.iter().position(|other| *other == slot)).map_or(0, |at| at + 1);
    let next = || (0..RING.len()).map(|offset| RING[(after + offset) % RING.len()]).find(|slot| active.may_stage(*slot));
    active.reusable().or_else(next).ok_or(Refusal::NoGeneration)
}

/// Two generations remain in the three slots of the ring. Conversions can use
/// more slots; once they did, remove what is older than `source`, which
/// `active` was made of, and copies that never became a generation.
async fn retire_older<H: DiskHost>(files: &Files<H>, active: &mut Journal<H>, source: Generation) {
    if !active.known.keys().any(|slot| *slot >= FIRST_SLOTS - 1) {
        return;
    }
    for (slot, number) in active.known.clone() {
        let candidate = Generation { slot: Some(slot), number };
        if !candidate.may_retire(active.place, source) && !candidate.may_reclaim(active.place, source) {
            continue;
        }
        match retire(files, slot).await {
            Ok(()) => { active.known.remove(&slot); }
            Err(error) => files.cleanup_failed("Could not remove an old journal generation", error),
        }
    }
}

async fn retire<H: DiskHost>(files: &Files<H>, slot: u64) -> Result<(), Errno> {
    if let Some(mut seal) = files.open(&volume_name(slot, "seal")).await? {
        seal.empty()?;
    }
    for file in ["index", "journal", "seal"] {
        files.remove(&volume_name(slot, file)).await?;
    }
    Ok(())
}

/// A generation that has a successor in force. Its files are closed.
pub(super) struct Left {
    place: Generation,
    source: Option<Source>,
}

impl Left {
    /// Remove the first journal, if this was made of it and it is still the
    /// same.
    pub(super) async fn retire_first<H: DiskHost>(&self, files: &Files<H>) {
        if let Some(Source { slot: None, length, digest: Some(digest) }) = self.source
            && let Err(error) = remove_first(files, length, digest).await
        {
            files.cleanup_failed("Could not remove the first journal", error);
        }
    }
}

async fn remove_first<H: DiskHost>(files: &Files<H>, length: u64, digest: [u8; 32]) -> Result<(), Errno> {
    let Some(mut journal) = files.open("journal").await? else { return Ok(()) };
    if length == 0 || journal.len()? != length || journal.digest()? != digest {
        return Ok(());
    }
    journal.empty()?;
    drop(journal);
    files.remove("journal").await?;
    files.host.flush_names()
}

/// Finish what an earlier start could not remove.
async fn collect_at_start<H: DiskHost>(files: &Files<H>, active: &mut Journal<H>) -> Result<(), Refusal> {
    if active.place.slot.is_none() {
        return Ok(());
    }
    let source = active.protected()
        .filter(|source| source.slot.is_some() && source.predecessor_of(active.place));
    if let Some(source) = source {
        let controls = Controls::open(files).await?;
        if controls.current().is_some() {
            proven(require_active(controls.current(), Some(&active.identity()?), false))?;
            retire_older(files, active, source).await;
        }
    }
    if let Err(error) = remove_empty_first(files).await {
        files.cleanup_failed("Could not remove an empty first journal", error);
    }
    Ok(())
}

async fn remove_empty_first<H: DiskHost>(files: &Files<H>) -> Result<(), Errno> {
    match files.open("journal").await? {
        Some(journal) if journal.clone().len()? == 0 => {}
        _ => return Ok(()),
    }
    files.remove("journal").await
}
