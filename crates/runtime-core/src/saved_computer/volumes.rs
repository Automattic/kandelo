//! Disks are KIFS v3 volumes, each with a redo journal beside it: making
//! one of an image, mounting it, and compacting it into the next generation.
use core::sync::atomic::{AtomicBool, Ordering};
use wasm_posix_shared::Errno;

use super::controls::Controls;
use super::files::{DiskHost, File, Files};
use super::{Refusal, volume_name};
use crate::overlay_activation::kifs_generation::{SEAL_BYTES, journaled, lineage, seal};
use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::positioned_storage::PositionedStorage;
use crate::rootfs::{self, ByteReq};

pub(super) const FILES: [&str; 3] = ["volume", "volume-seal", "volume-redo"];

/// The mounted disk.
pub(super) struct Disk {
    pub(super) journaled: bool,
    authority: ActivationRecord,
}

/// What to put in a new generation.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// The image the kernel loaded. `in_place`: the volume file has its bytes.
    Image { in_place: bool },
    /// The mounted disk, unless this says to stop.
    Mounted(&'a AtomicBool),
}

/// Mount the disk `controls` names. `None` when they name none.
pub(super) async fn open<H: DiskHost>(
    files: &Files<H>,
    controls: &mut Controls<H>,
    expected_base: Option<[u8; 32]>,
) -> Result<Option<Disk>, Refusal> {
    let Some(authority) = controls.current().cloned() else { return Ok(None) };
    let Some(slot) = authority.slot else { return Ok(None) };
    let marker = files.open(&volume_name(slot, "volume-seal")).await?.ok_or(Refusal::NoGeneration)?;
    let seal = marker.read_whole::<SEAL_BYTES>()?.ok_or(Refusal::NoGeneration)?;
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
    Ok(Some(Disk { journaled: redo.is_some(), authority }))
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
/// The records first name the image as the predecessor. A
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
    files.host.random(&mut nonce)?;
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
    Ok(Disk { journaled, authority })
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

fn unproven(error: Errno) -> Refusal {
    match error {
        Errno::EOPNOTSUPP => Refusal::Mount(error),
        _ => Refusal::NoGeneration,
    }
}
