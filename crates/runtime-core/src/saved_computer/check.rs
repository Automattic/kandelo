//! What the page asks of a saved computer before it opens it: does it belong to
//! this image? This only reads. Opening it checks the disk itself.
use wasm_posix_shared::Errno;

use super::controls::Controls;
use super::files::{FileHost, Files, Runner};
use super::{Refusal, has_volume_files, journal_slots, legacy_name, volume_name};
use crate::overlay_activation::kifs_generation::{SEAL_BYTES, journaled, lineage};
use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::overlay_seal::Seal;
use crate::persistent_overlay::{HEADER_BYTES, journal_header_base_digest};
use crate::positioned_storage::PositionedStorage;

/// Whether the computer started from the image. False when nothing here did,
/// and a refusal when that cannot be known.
pub type Checked = Result<bool, Refusal>;

pub struct BaseCheck<H> {
    runner: Runner<H, Checked>,
}

impl<H: FileHost> BaseCheck<H> {
    /// Check that a computer started from the image with the digest `base`.
    /// `Some` when that is known at once.
    pub fn start(host: H, base: [u8; 32]) -> (Self, Option<Checked>) {
        let mut runner = Runner::new(host);
        let files = runner.files.clone();
        let ended = runner.start(async move { check(&files, base).await });
        (Self { runner }, ended)
    }

    /// One file name, in answer to [`FileHost::list`].
    pub fn name(&mut self, request: u32, name: &[u8]) -> Result<(), Errno> {
        self.runner.name(request, name)
    }

    /// The answer to `request`; the result once it is known.
    pub fn reply(&mut self, request: u32, answer: Result<u32, Errno>) -> Result<Option<Checked>, Errno> {
        self.runner.reply(request, answer)
    }
}

async fn check<H: FileHost>(files: &Files<H>, base: [u8; 32]) -> Checked {
    let controls = Controls::open(files).await?;
    let Some(record) = controls.current() else { return without_records(files, base).await };
    let started_here = record.base_digest == base
        && (names_disk(files, record).await?
            || sealed(files, record).await? && begins_with(files, &legacy_name(record.slot, "journal"), base).await?);
    started_here.then_some(true).ok_or(Refusal::NoGeneration)
}

/// Whether the record names a KIFS disk whose files are there.
async fn names_disk<H: FileHost>(files: &Files<H>, record: &ActivationRecord) -> Result<bool, Refusal> {
    let Some(slot) = record.slot else { return Ok(false) };
    let marker = files.open(&volume_name(slot, "volume-seal")).await?;
    let seal = match &marker {
        Some(marker) => marker.read_whole::<SEAL_BYTES>()?,
        None => None,
    };
    let Some(seal) = seal.filter(|_| record.checksum == Checksum::Crc32c) else {
        return if record.checksum == Checksum::Crc32c { Err(Refusal::NoGeneration) } else { Ok(false) };
    };
    if !lineage(&seal).is_ok_and(|(_, sealed)| sealed == *record) {
        return Err(Refusal::NoGeneration);
    }
    for file in ["volume", "volume-redo"].iter().take(if journaled(&seal) { 2 } else { 1 }) {
        let file = files.open(&volume_name(slot, file)).await?;
        if file.map_or(Ok(0), |mut file| file.len())? == 0 {
            return Err(Refusal::NoGeneration);
        }
    }
    Ok(true)
}

/// Whether the seal of an older journal is the one the record names. The
/// numbers of journals and abandoned disks overlap.
async fn sealed<H: FileHost>(files: &Files<H>, record: &ActivationRecord) -> Result<bool, Refusal> {
    let Some(slot) = record.slot else { return Ok(true) };
    let Some(mut seal) = files.open(&volume_name(slot, "seal")).await? else { return Ok(false) };
    Ok(Seal::is_whole(&mut seal)? && seal.digest()? == record.seal_digest)
}

/// Whether a journal changes the image with the digest `base`.
async fn begins_with<H: FileHost>(files: &Files<H>, name: &str, base: [u8; 32]) -> Result<bool, Refusal> {
    let Some(mut journal) = files.open(name).await? else { return Ok(false) };
    let mut header = [0; HEADER_BYTES];
    if journal.len()? < header.len() as u64 {
        return Ok(false);
    }
    journal.read_exact_at(0, &mut header)?;
    Ok(journal_header_base_digest(&header) == Ok(base))
}

async fn without_records<H: FileHost>(files: &Files<H>, base: [u8; 32]) -> Checked {
    // An upgrade first records what it starts from.
    if has_volume_files(files, 2, false).await? {
        return Err(Refusal::NoGeneration);
    }
    if begins_with(files, "journal", base).await? {
        return Ok(true);
    }
    for slot in journal_slots(files).await? {
        if begins_with(files, &volume_name(slot, "journal"), base).await? {
            return Ok(true);
        }
    }
    Ok(false)
}
