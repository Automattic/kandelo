//! Saved computers: which files are the disk, and in what order they change.
//!
//! A saved computer is a set of files that hold its disk. The disk exists in
//! generations: compaction writes the next one beside the current one, and
//! two small records ([`controls`]) name the one in force. Losing power at any
//! point leaves the old generation or the new one, whole. When the files
//! cannot prove which generation is the latest, the computer is refused: an
//! older disk or an empty one would lose somebody's work.
//!
//! Each operation is one `async fn`. It waits only for the few things a
//! browser does asynchronously ([`DiskHost::open`] and its neighbours). What
//! lies between two waits runs in one kernel entry, so no program and no
//! other host event comes between naming a generation and using it.
//!
//! A disk is a KIFS v3 volume ([`volumes`]). Computers from before that kept
//! their changes to an image in a journal. Kandelo no longer reads those. It
//! refuses such a computer and leaves its files alone.

mod controls;
mod files;
mod volumes;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::future::Future;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use wasm_posix_shared::Errno;

use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::rootfs;
use controls::Controls;
pub use files::{DiskHost, FileHost};
use files::{Files, Runner};
use volumes::Disk;

/// How long automatic compaction rests after a failure.
const REST_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Open,
    Compact,
}

/// The disk is mounted; after a compaction, in its new generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mounted {
    pub journaled: bool,
}

/// Why an operation stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// Nothing proves which generation is the latest.
    NoGeneration,
    /// The computer keeps its changes in a journal from before KIFS v3.
    OlderFormat,
    /// No install of this disk ever finished, so nobody's work is on it.
    Unfinished,
    /// The records may name either generation. Nothing may be written until
    /// the computer starts again.
    Unconfirmed(Errno),
    /// The disk is damaged or in a format this kernel does not read.
    Mount(Errno),
    /// The image could not be made into a disk.
    Install(Errno),
    /// Reading or writing the files failed.
    Failed(Errno),
    /// [`SavedComputer::stop`] came first.
    Stopped,
}

impl Refusal {
    /// The same failure after a record may have changed.
    fn unconfirmed(self) -> Self {
        match self {
            Self::Mount(error) | Self::Install(error) | Self::Failed(error) => Self::Unconfirmed(error),
            _ => Self::Unconfirmed(Errno::EIO),
        }
    }
}

impl From<Errno> for Refusal {
    fn from(error: Errno) -> Self {
        Self::Failed(error)
    }
}

/// What the host knows about the computer it wants to open.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// Make the disk. Its first volume file already holds the image with the
    /// digest `base`.
    pub install: bool,
    /// The disk is there, and no image is.
    pub without_image: bool,
    /// Refuse to make a new disk.
    pub require_existing: bool,
    /// The digest of the image the computer started from.
    pub base: Option<[u8; 32]>,
    pub nosuid: bool,
}

pub struct SavedComputer<H: DiskHost> {
    runner: Runner<H, Result<Mounted, Refusal>>,
    operation: Operation,
    saved: Arc<Mutex<Option<Disk>>>,
    stopped: Arc<AtomicBool>,
    rest_until: u64,
}

impl<H: DiskHost> SavedComputer<H> {
    pub fn new(host: H) -> Self {
        Self {
            runner: Runner::new(host),
            operation: Operation::Open,
            saved: Arc::default(),
            stopped: Arc::default(),
            rest_until: 0,
        }
    }

    /// Open the computer. The host hears of the end through
    /// [`DiskHost::done`], perhaps before this returns.
    pub fn open(&mut self, options: Options) -> Result<(), Errno> {
        if self.runner.is_running() || self.saved.lock().is_some() {
            return Err(Errno::EBUSY);
        }
        let (files, saved) = (self.runner.files.clone(), self.saved.clone());
        self.start(Operation::Open, async move {
            let opened = open(&files, options).await?;
            rootfs::set_nosuid(options.nosuid);
            // Programs must be able to walk to every host directory.
            rootfs::ensure_foreign_mount_parents();
            rootfs::set_enabled(true);
            let mounted = Mounted { journaled: opened.journaled };
            *saved.lock() = Some(opened);
            Ok(mounted)
        });
        Ok(())
    }

    /// Compact the mounted disk, or join the compaction under way.
    pub fn compact(&mut self) -> Result<(), Errno> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(Errno::ESHUTDOWN);
        }
        if self.runner.is_running() {
            return if self.operation == Operation::Compact { Ok(()) } else { Err(Errno::EBUSY) };
        }
        let mut disk = self.saved.lock().take().ok_or(Errno::ENODEV)?;
        let (files, place, stopped) = (self.runner.files.clone(), self.saved.clone(), self.stopped.clone());
        self.start(Operation::Compact, async move {
            let result = volumes::compact(&files, &mut disk, &stopped).await;
            let mounted = Mounted { journaled: disk.journaled };
            *place.lock() = Some(disk);
            if result? { Ok(mounted) } else { Err(Refusal::Stopped) }
        });
        Ok(())
    }

    /// Compact when the disk has grown enough. The host asks after it wrote
    /// the disk's changes back.
    pub fn compact_if_needed(&mut self) {
        if !self.runner.is_running()
            && !self.stopped.load(Ordering::Relaxed)
            && self.runner.files.host.now_ms() >= self.rest_until
            && self.saved.lock().is_some()
            && rootfs::kifs_compaction_needed() == Ok(true)
        {
            let _ = self.compact();
        }
    }

    /// Start no compaction any more. True when one is under way: the host
    /// still answers it and hears of its end.
    pub fn stop(&mut self) -> bool {
        self.stopped.store(true, Ordering::Relaxed);
        self.runner.is_running()
    }

    /// One file name, in answer to [`FileHost::list`].
    pub fn name(&mut self, request: u32, name: &[u8]) -> Result<(), Errno> {
        self.runner.name(request, name)
    }

    /// The answer to `request`.
    pub fn reply(&mut self, request: u32, answer: Result<u32, Errno>) -> Result<(), Errno> {
        let ended = self.runner.reply(request, answer)?;
        self.ended(ended);
        Ok(())
    }

    fn start(&mut self, operation: Operation, task: impl Future<Output = Result<Mounted, Refusal>> + Send + 'static) {
        self.operation = operation;
        let ended = self.runner.start(task);
        self.ended(ended);
    }

    fn ended(&mut self, result: Option<Result<Mounted, Refusal>>) {
        let Some(result) = result else { return };
        let host = &self.runner.files.host;
        if result.is_err() {
            self.rest_until = host.now_ms().saturating_add(REST_MS);
        }
        if matches!(result, Err(Refusal::Unconfirmed(_))) {
            self.stopped.store(true, Ordering::Relaxed);
        }
        host.done(self.operation, result);
    }
}

async fn open<H: DiskHost>(files: &Files<H>, options: Options) -> Result<Disk, Refusal> {
    let mut controls = match Controls::open(files).await {
        // The first record can be torn. Nothing was on the disk then.
        Err(Refusal::NoGeneration) if unfinished(files, None).await? => {
            if options.without_image { return Err(Refusal::Unfinished); }
            if options.install || options.require_existing { return Err(Refusal::NoGeneration); }
            Controls::forget(files).await?;
            Controls::open(files).await?
        }
        controls => controls?,
    };
    match controls.current() {
        // A generation checked with SHA-256 is a journal from before KIFS v3.
        Some(record) if record.slot.is_some() && record.checksum == Checksum::Sha256 => {
            return Err(Refusal::OlderFormat);
        }
        Some(record) if record.slot.is_some() => {}
        record => {
            if unfinished(files, record).await? && options.without_image {
                return Err(Refusal::Unfinished);
            }
        }
    }
    // A disk that is to be made has nothing but the image in its first volume.
    if options.install && (controls.current().is_some() || options.require_existing) {
        return Err(Refusal::NoGeneration);
    }
    if let Some(disk) = volumes::open(files, &mut controls, options.base).await? {
        return Ok(disk);
    }
    // An install first records what it starts from, so even one of its files
    // without a record is a loss of evidence.
    if controls.current().is_none() && has_volume_files(files, 2, options.install).await? {
        return Err(Refusal::NoGeneration);
    }
    drop(controls);
    if options.without_image || options.require_existing {
        return Err(Refusal::NoGeneration);
    }

    files.load_image().await?;
    let base = match options.base.filter(|_| options.install) {
        Some(base) => base,
        None => image_digest(&files.host)?,
    };
    volumes::install(files, base, options.install).await
}

/// The SHA-256 of the loaded image, which names what a computer started from.
fn image_digest<H: DiskHost>(host: &H) -> Result<[u8; 32], Errno> {
    let length = rootfs::image_length().ok_or(Errno::ENODEV)?;
    crate::storage_digest::digest(length, |offset, bytes| host.image_read(offset, bytes))
}

/// Whether no install of this disk ever finished. `record` names no disk.
///
/// An install records the image as the predecessor and names its own
/// generation last, before the disk is mounted. Until a record names a
/// generation, nothing has run on the disk, so the host may remove it and
/// install again. Any other fault is damage and never a reason to make the
/// disk again. A torn first record reads as none.
///
/// A computer from before KIFS v3 has the same first record, and somebody's
/// work beside it. It is refused here, before anything can take it for an
/// install.
async fn unfinished<H: FileHost>(files: &Files<H>, record: Option<&ActivationRecord>) -> Result<bool, Refusal> {
    if has_older_journal(files).await? {
        return Err(Refusal::OlderFormat);
    }
    Ok(record.is_some() || !has_volume_files(files, 2, true).await?)
}

/// Whether there are files of a KIFS disk, except, if `image`, the first
/// volume, which can be an image that was moved in.
async fn has_volume_files<H: FileHost>(files: &Files<H>, slots: u64, image: bool) -> Result<bool, Refusal> {
    for slot in 0..slots {
        for file in volumes::FILES {
            if image && slot == 0 && file == "volume" { continue; }
            if files.exists(&volume_name(slot, file)).await? { return Ok(true); }
        }
    }
    Ok(false)
}

/// Whether there are files of a journal from before KIFS v3: `journal`, or
/// `g0.journal` with its `g0.index` and `g0.seal`.
async fn has_older_journal<H: FileHost>(files: &Files<H>) -> Result<bool, Refusal> {
    Ok(files.list().await?.iter().any(|name| {
        let mut parts = name.splitn(2, |byte| *byte == b'.');
        let generation = parts.next().and_then(|part| part.strip_prefix(b"g"));
        name == b"journal"
            || generation.is_some_and(|number| !number.is_empty() && number.iter().all(u8::is_ascii_digit))
                && matches!(parts.next(), Some(b"journal" | b"index" | b"seal"))
    }))
}

fn volume_name(slot: u64, file: &str) -> String {
    format!("g{slot}.{file}")
}
