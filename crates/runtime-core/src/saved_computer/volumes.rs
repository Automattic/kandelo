//! Disks that are KIFS v3 volumes, each with a redo journal beside it: making
//! one of an image, mounting it, and compacting it into the next generation.
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};
use wasm_posix_shared::Errno;

use super::controls::Controls;
use super::files::{DiskHost, File, Files, Note};
use super::journals::{Fault, Journal};
use super::{Refusal, legacy_name, volume_name};
use crate::overlay_activation::kifs_generation::{
    SEAL_BYTES, journaled, lineage, retired_digests, retirement_binding, retirement_receipt, seal,
};
use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::positioned_storage::PositionedStorage;
use crate::rootfs::{self, ByteReq};

pub(super) const FILES: [&str; 4] = ["volume", "volume-seal", "volume-redo", "retirement"];

/// The mounted disk.
pub(super) struct Disk {
    pub(super) journaled: bool,
    authority: ActivationRecord,
    /// Set while the older journal it was made from may still be there.
    unretired: Option<[u8; SEAL_BYTES]>,
}

/// What to put in a new generation.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// The image the kernel loaded. `in_place`: the volume file has its bytes.
    Image { in_place: bool },
    /// The mounted disk, unless this says to stop.
    Mounted(&'a AtomicBool),
    /// The mounted older journal. `receipt` is what allows removing it later.
    Journal { development: bool, receipt: &'a [u8] },
}

/// Mount the disk `controls` names. `None` when they name an older journal.
pub(super) async fn open<H: DiskHost>(
    files: &Files<H>,
    controls: &mut Controls<H>,
    expected_base: Option<[u8; 32]>,
) -> Result<Option<Disk>, Refusal> {
    let Some(authority) = controls.current().cloned() else { return Ok(None) };
    let Some(slot) = authority.slot else { return Ok(None) };
    // An older journal can have the number of an abandoned upgrade. Only the
    // seal that the record names can select a volume.
    let older = |sealed: Checksum| match sealed {
        Checksum::Crc32c => Err(Refusal::NoGeneration),
        Checksum::Sha256 => Ok(None),
    };
    let Some(marker) = files.open(&volume_name(slot, "volume-seal")).await? else {
        return older(authority.checksum);
    };
    let Some(seal) = marker.read_whole::<SEAL_BYTES>()? else { return older(authority.checksum) };
    if authority.checksum == Checksum::Sha256 && marker.digest()? != authority.seal_digest {
        return Ok(None);
    }
    drop(marker);
    let (_, sealed) = lineage(&seal).map_err(unproven)?;
    if sealed != authority || expected_base.is_some_and(|base| base != authority.base_digest) {
        return Err(Refusal::NoGeneration);
    }
    let volume = files.open(&volume_name(slot, "volume")).await?.ok_or(Refusal::NoGeneration)?;
    let redo = if journaled(&seal) {
        Some(files.open(&volume_name(slot, "volume-redo")).await?.ok_or(Refusal::NoGeneration)?)
    } else {
        None
    };
    controls.prepare().await?;
    mount(&volume, redo.as_ref(), authority.seal_digest)?;
    let mut disk = Disk { journaled: redo.is_some(), authority, unretired: Some(seal) };
    disk.finish_retirement(files).await;
    Ok(Some(disk))
}

fn mount<H: DiskHost>(volume: &File<H>, redo: Option<&File<H>>, identity: [u8; 32]) -> Result<(), Refusal> {
    match redo {
        Some(redo) => rootfs::mount_kifs_v3_journaled(volume.boxed(), redo.boxed(), identity, false),
        None => rootfs::mount_kifs_v3(volume.boxed(), identity),
    }
    .map_err(Refusal::Mount)
}

/// Make a new computer's disk of the loaded image and mount it.
///
/// The records first name the image as the predecessor, as an upgrade does. A
/// start that was interrupted after that finds the record and no files that
/// could hold anyone's work, and begins again.
pub(super) async fn install<H: DiskHost>(
    files: &Files<H>,
    base_digest: [u8; 32],
    in_place: bool,
) -> Result<Disk, Refusal> {
    let mut controls = Controls::open(files).await?;
    let image = controls.next(ActivationRecord {
        sequence: 0,
        generation: 0,
        slot: None,
        base_digest,
        seal_digest: [0; 32],
        checksum: Checksum::Sha256,
    })?;
    controls.prepare().await?;
    controls.publish(image.clone())?;
    write(files, &mut controls, &image, Source::Image { in_place }, true).await
}

/// Make a disk of the mounted older journal and mount it. `Ok(None)` when
/// there is no room for it now: the journal stays in use.
pub(super) async fn upgrade<H: DiskHost>(
    files: &Files<H>,
    journal: &Journal<H>,
    development: bool,
    journaled: bool,
) -> Result<Option<Disk>, Refusal> {
    let mut controls = Controls::open(files).await?;
    let previous = controls.current().cloned().ok_or(Refusal::NoGeneration)?;
    if !previous.same_identity(&journal.identity()?) {
        return Err(Refusal::NoGeneration);
    }
    files.host.note(Note::Upgrade, "Upgrading the saved filesystem to KIFS v3. Copying and checking files.");
    let mut entropy = [0; 32];
    files.host.random(&mut entropy)?;
    let index = journal.index.as_ref().map(File::digest).transpose()?;
    let receipt = retirement_receipt(&entropy, &journal.journal.digest()?, index.as_ref().map(|digest| &digest[..]));
    let receipt = &receipt[..if index.is_some() { 104 } else { 72 }];
    let result = write(files, &mut controls, &previous, Source::Journal { development, receipt }, journaled).await;
    let limit = match result {
        Ok(disk) => return Ok(Some(disk)),
        Err(Refusal::Failed(Errno::ENOSPC)) => "host storage quota or free space",
        Err(Refusal::Failed(Errno::ENOMEM) | Refusal::Install(Errno::ENOMEM)) => "filesystem memory budget",
        Err(Refusal::Install(Errno::ENOSPC)) => "logical volume capacity",
        Err(refusal) => return Err(refusal),
    };
    files.host.note(Note::Upgrade, &format!("Filesystem upgrade deferred due to {limit}."));
    Ok(None)
}

/// Write the mounted disk without its history, as the next generation.
/// Returns false when `stopped` was set before the copy.
pub(super) async fn compact<H: DiskHost>(
    files: &Files<H>,
    disk: &mut Disk,
    stopped: &AtomicBool,
) -> Result<bool, Refusal> {
    let mut controls = Controls::open(files).await?;
    if controls.current() != Some(&disk.authority) {
        return Err(Refusal::NoGeneration);
    }
    if stopped.load(Ordering::Relaxed) {
        return Ok(false);
    }
    disk.finish_retirement(files).await;
    if disk.unretired.is_some() {
        return Err(Refusal::Failed(Errno::EIO));
    }
    let old = disk.authority.clone();
    let next = match write(files, &mut controls, &old, Source::Mounted(stopped), disk.journaled).await {
        Err(Refusal::Stopped) => return Ok(false),
        next => next?,
    };
    *disk = next;
    // Both records and the mount name the new generation.
    let slot = old.slot.ok_or(Errno::EINVAL)?;
    for file in FILES.iter().take(if disk.journaled { 3 } else { 2 }) {
        if let Err(error) = files.remove(&volume_name(slot, file)).await {
            files.cleanup_failed("Could not remove the previous filesystem generation", error);
        }
    }
    if let Err(error) = files.host.flush_names() {
        files.cleanup_failed("Could not flush the names of the filesystem generation", error);
    }
    Ok(true)
}

/// Write the generation after `previous`, name it, and use it.
async fn write<H: DiskHost>(
    files: &Files<H>,
    controls: &mut Controls<H>,
    previous: &ActivationRecord,
    source: Source<'_>,
    journaled: bool,
) -> Result<Disk, Refusal> {
    controls.prepare().await?;
    let mut nonce = [0; 32];
    match source {
        Source::Journal { receipt, .. } => nonce = retirement_binding(receipt)?,
        _ => files.host.random(&mut nonce)?,
    }
    let seal = seal(previous, &nonce, journaled);
    let (_, authority) = lineage(&seal).map_err(unproven)?;
    let slot = authority.slot.ok_or(Errno::EINVAL)?;
    // A restart needs the record of the previous generation until this one is
    // named, so its name must be durable first.
    files.host.flush_names()?;
    let mut volume = files.create(&volume_name(slot, "volume")).await?;
    let mut redo = if journaled {
        let mut redo = files.create(&volume_name(slot, "volume-redo")).await?;
        redo.empty()?;
        Some(redo)
    } else {
        None
    };
    let mut unretired = None;
    if let Source::Journal { receipt, .. } = source {
        let mut file = files.create(&volume_name(slot, "retirement")).await?;
        file.save(receipt)?;
        unretired = Some(seal);
    } else {
        files.remove(&volume_name(slot, "retirement")).await?;
    }
    let mut marker = files.create(&volume_name(slot, "volume-seal")).await?;
    // From here nothing waits, so nobody changes the source meanwhile.
    let named = fill(files, controls, &authority, &seal, source, &mut volume, redo.as_mut(), &mut marker);
    if let Err(refusal) = named {
        if !matches!(refusal, Refusal::Unconfirmed(_)) {
            // Nothing names these files. Give their space back.
            for file in [Some(&mut marker), Some(&mut volume), redo.as_mut()].into_iter().flatten() {
                if let Err(error) = file.empty() {
                    files.cleanup_failed("Could not empty an unfinished filesystem generation", error);
                }
            }
        }
        return Err(refusal);
    }
    Ok(Disk { journaled, authority, unretired })
}

#[allow(clippy::too_many_arguments)]
fn fill<H: DiskHost>(
    files: &Files<H>,
    controls: &mut Controls<H>,
    authority: &ActivationRecord,
    seal: &[u8; SEAL_BYTES],
    source: Source<'_>,
    volume: &mut File<H>,
    redo: Option<&mut File<H>>,
    marker: &mut File<H>,
) -> Result<(), Refusal> {
    let identity = authority.seal_digest;
    marker.empty()?;
    if !matches!(source, Source::Image { in_place: true }) {
        volume.truncate(0)?;
    }
    volume.flush()?;
    let mut sealed = || {
        marker.save(seal)?;
        if marker.read_whole()? != Some(*seal) {
            return Err(Errno::EIO);
        }
        // Flushing a file covers its contents. The names of all of them must
        // be durable before a record names them.
        files.host.flush_names()
    };
    // An error once a record may have changed leaves it open which generation
    // the next start finds.
    let mut publish = || controls.publish(authority.clone());
    match (source, redo) {
        (Source::Mounted(stopped), _) if stopped.load(Ordering::Relaxed) => Err(Refusal::Stopped),
        (Source::Image { .. }, Some(redo)) => {
            let host = &files.host;
            rootfs::install_image(volume.clone(), redo.clone(), identity, |request, bytes| match request {
                ByteReq::Image { offset } => host.image_read(offset, bytes),
                _ => Err(Errno::ENOTSUP),
            })
            .map_err(Refusal::Install)?;
            sealed()?;
            publish().map_err(Refusal::Unconfirmed)?;
            mount(volume, Some(redo), identity).map_err(Refusal::unconfirmed)
        }
        (Source::Journal { development, .. }, redo) => {
            let host = &files.host;
            files.attempt(|| {
                rootfs::stage_saved_kifs_v3(volume.clone(), development, identity, |request, bytes| match request {
                    ByteReq::Image { offset } => host.image_read(offset, bytes),
                    _ => Err(Errno::ENOTSUP),
                })?;
                match &redo {
                    Some(redo) => {
                        rootfs::initialize_saved_kifs_journal(volume.clone(), (**redo).clone(), identity)
                    }
                    None => Ok(()),
                }
            })
            .map_err(|fault| match fault {
                Fault::Storage(error) => Refusal::Failed(error),
                Fault::Refused(error) => Refusal::Install(error),
                Fault::TooLarge => Refusal::Install(Errno::ENOMEM),
            })?;
            files.host.note(Note::Upgrade, "Verified the upgraded filesystem. Activating KIFS v3.");
            sealed()?;
            publish().map_err(Refusal::Unconfirmed)?;
            mount(volume, redo.as_deref(), identity).map_err(Refusal::unconfirmed)
        }
        (Source::Image { .. }, None) => Err(Refusal::Failed(Errno::EINVAL)),
        (Source::Mounted(_), Some(redo)) => {
            sealed()?;
            // A full journal refuses this write-back with EAGAIN, and only
            // compaction can empty it. What could not be written stays dirty
            // and reaches the next journal.
            match files.host.fence_mappings() {
                Ok(()) | Err(Errno::EAGAIN) => {}
                Err(error) => return Err(error.into()),
            }
            let mut publishing = false;
            rootfs::rotate_kifs_v3_journal(volume.boxed(), redo.boxed(), identity, |_| {
                publishing = true;
                publish()
            })
            .map_err(|error| if publishing { Refusal::Unconfirmed(error) } else { Refusal::Failed(error) })
        }
        (Source::Mounted(_), None) => {
            files.host.fence_mappings()?;
            rootfs::prepare_kifs_handoff(volume.boxed(), identity)?;
            if let Err(error) = sealed() {
                rootfs::cancel_kifs_handoff().map_err(Refusal::Unconfirmed)?;
                return Err(error.into());
            }
            publish().and_then(|()| rootfs::activate_kifs_handoff(volume.boxed())).map_err(Refusal::Unconfirmed)
        }
    }
}

impl Disk {
    /// Remove the older journal this disk was made from. A failure is reported
    /// and tried again before the next compaction: the disk itself is in use.
    pub(super) async fn finish_retirement<H: DiskHost>(&mut self, files: &Files<H>) {
        let Some(seal) = self.unretired else { return };
        match self.retire(files, &seal).await {
            Ok(()) => self.unretired = None,
            Err(error) => files.cleanup_failed("Could not finish legacy journal retirement", error),
        }
    }

    /// Compares everything that is still there before it removes any of it,
    /// including what the journal got after its checkpoint. Missing files are
    /// already retired.
    async fn retire<H: DiskHost>(&self, files: &Files<H>, seal: &[u8; SEAL_BYTES]) -> Result<(), Errno> {
        let slot = self.authority.slot.ok_or(Errno::EINVAL)?;
        let receipt_name = volume_name(slot, "retirement");
        let Some(receipt) = files.open(&receipt_name).await? else { return Ok(()) };
        let mut bytes = [0; 104];
        let bytes = if let Some(whole) = receipt.read_whole::<104>()? {
            bytes = whole;
            &bytes[..]
        } else if let Some(whole) = receipt.read_whole::<72>()? {
            bytes[..72].copy_from_slice(&whole);
            &bytes[..72]
        } else {
            &[]
        };
        drop(receipt);
        let Ok(digests) = retired_digests(&self.authority, seal, bytes) else {
            // A damaged receipt is no reason to erase somebody's files.
            files.host.note(Note::General,
                "Could not verify legacy retirement evidence. Preserved the predecessor files.");
            return Ok(());
        };
        files.host.note(Note::Upgrade,
            "Finishing the filesystem upgrade. Checking the previous journal for cleanup.");
        let source = lineage(seal)?.0;
        let expected: [Option<(String, &[u8])>; 3] = [
            Some((legacy_name(source.slot, "journal"), &digests[..32])),
            (digests.len() > 32).then(|| (legacy_name(source.slot, "index"), &digests[32..])),
            source.slot.is_some().then(|| (legacy_name(source.slot, "seal"), &source.seal_digest[..])),
        ];
        for (name, digest) in expected.iter().flatten() {
            let Some(file) = files.open(name).await? else { continue };
            if file.digest()? != **digest {
                files.host.note(Note::General,
                    "Legacy files changed after migration. Preserved the predecessor files.");
                // The receipt can never allow removing them now.
                drop(file);
                return files.remove(&receipt_name).await;
            }
        }
        // The new names first, then the removals, then the receipt.
        files.host.flush_names()?;
        for (name, _) in expected.iter().flatten() {
            files.remove(name).await?;
        }
        files.host.flush_names()?;
        files.remove(&receipt_name).await?;
        files.host.flush_names()
    }
}

fn unproven(error: Errno) -> Refusal {
    match error {
        Errno::EOPNOTSUPP => Refusal::Mount(error),
        _ => Refusal::NoGeneration,
    }
}
