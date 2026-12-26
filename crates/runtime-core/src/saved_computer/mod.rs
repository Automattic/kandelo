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
//! The older journals are still chosen, compacted and upgraded by the host.

mod controls;
mod files;
mod volumes;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll, Waker};
use spin::Mutex;
use wasm_posix_shared::Errno;

use crate::overlay_generation_policy::install_unfinished;
use crate::rootfs;
use controls::Controls;
pub use files::{DiskHost, Note};
use files::Files;
use volumes::Disk;

/// How long automatic compaction rests after a failure.
const REST_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    Open,
    Compact,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// The disk is mounted; for a compaction, in its new generation.
    Mounted { journaled: bool },
    /// The image is loaded, and the computer keeps its changes in an older
    /// journal, or is to do so.
    Journal,
}

/// Why an operation stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// Nothing proves which generation is the latest.
    NoGeneration,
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
    /// Make a new computer's disk also of an image in the older format.
    pub convert_image: bool,
    /// The digest of the image the computer started from.
    pub base: Option<[u8; 32]>,
    pub nosuid: bool,
}

type Task = Pin<Box<dyn Future<Output = Result<Outcome, Refusal>> + Send>>;

pub struct SavedComputer<H: DiskHost> {
    files: Files<H>,
    running: Option<(Operation, Task)>,
    disk: Arc<Mutex<Option<Disk>>>,
    stopped: Arc<AtomicBool>,
    rest_until: u64,
}

impl<H: DiskHost> SavedComputer<H> {
    pub fn new(host: H) -> Self {
        Self {
            files: Files::new(host),
            running: None,
            disk: Arc::default(),
            stopped: Arc::default(),
            rest_until: 0,
        }
    }

    /// Open the computer. The host hears of the end through
    /// [`DiskHost::done`], perhaps before this returns.
    pub fn open(&mut self, options: Options) -> Result<(), Errno> {
        if self.running.is_some() || self.disk.lock().is_some() {
            return Err(Errno::EBUSY);
        }
        let (files, disk) = (self.files.clone(), self.disk.clone());
        self.start(Operation::Open, async move {
            let Some(opened) = open(&files, options).await? else { return Ok(Outcome::Journal) };
            rootfs::set_nosuid(options.nosuid);
            // Programs must be able to walk to every host directory.
            rootfs::ensure_foreign_mount_parents();
            rootfs::set_enabled(true);
            let journaled = opened.journaled;
            *disk.lock() = Some(opened);
            Ok(Outcome::Mounted { journaled })
        });
        Ok(())
    }

    /// Compact the mounted disk, or join the compaction under way.
    pub fn compact(&mut self) -> Result<(), Errno> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(Errno::ESHUTDOWN);
        }
        match self.running {
            Some((Operation::Compact, _)) => return Ok(()),
            Some(_) => return Err(Errno::EBUSY),
            None => {}
        }
        let mut disk = self.disk.lock().take().ok_or(Errno::ENODEV)?;
        let (files, place, stopped) = (self.files.clone(), self.disk.clone(), self.stopped.clone());
        self.start(Operation::Compact, async move {
            let result = volumes::compact(&files, &mut disk, &stopped).await;
            let journaled = disk.journaled;
            *place.lock() = Some(disk);
            if result? { Ok(Outcome::Mounted { journaled }) } else { Err(Refusal::Stopped) }
        });
        Ok(())
    }

    /// Compact when the disk has grown enough. The host asks after it wrote
    /// the disk's changes back.
    pub fn compact_if_needed(&mut self) {
        if self.running.is_none()
            && self.disk.lock().is_some()
            && !self.stopped.load(Ordering::Relaxed)
            && rootfs::kifs_compaction_needed() == Ok(true)
            && self.files.host.now_ms() >= self.rest_until
        {
            let _ = self.compact();
        }
    }

    /// Start no compaction any more. True when one is under way: the host
    /// still answers it and hears of its end.
    pub fn stop(&mut self) -> bool {
        self.stopped.store(true, Ordering::Relaxed);
        self.running.is_some()
    }

    /// One file name, in answer to [`DiskHost::list`].
    pub fn name(&mut self, request: u32, name: &[u8]) -> Result<(), Errno> {
        self.files.question.lock().name(request, name)
    }

    /// The answer to `request`.
    pub fn reply(&mut self, request: u32, answer: Result<u32, Errno>) -> Result<(), Errno> {
        self.files.question.lock().reply(request, answer)?;
        self.poll();
        Ok(())
    }

    fn start(&mut self, operation: Operation, task: impl Future<Output = Result<Outcome, Refusal>> + Send + 'static) {
        self.running = Some((operation, Box::pin(task)));
        self.poll();
    }

    /// The only task runs until it asks the host something. Its answer is what
    /// wakes it, so it needs no waker.
    fn poll(&mut self) {
        let Some((operation, task)) = &mut self.running else { return };
        let operation = *operation;
        let Poll::Ready(result) = task.as_mut().poll(&mut Context::from_waker(Waker::noop())) else { return };
        self.running = None;
        if result.is_err() {
            self.rest_until = self.files.host.now_ms().saturating_add(REST_MS);
        }
        if matches!(result, Err(Refusal::Unconfirmed(_))) {
            self.stopped.store(true, Ordering::Relaxed);
        }
        self.files.host.done(operation, result);
    }
}

async fn open<H: DiskHost>(files: &Files<H>, options: Options) -> Result<Option<Disk>, Refusal> {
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
    if options.without_image && unfinished(files, Some(&controls)).await? {
        return Err(Refusal::Unfinished);
    }
    // A disk that is to be made has nothing but the image in its first volume.
    if options.install && (controls.current().is_some() || options.require_existing) {
        return Err(Refusal::NoGeneration);
    }
    if let Some(disk) = volumes::open(files, &mut controls, options.base).await? {
        return Ok(Some(disk));
    }
    // An upgrade first records what it starts from, so even one of its files
    // without a record is a loss of evidence.
    if controls.current().is_none() && has_volume_files(files, 2, options.install).await? {
        return Err(Refusal::NoGeneration);
    }
    drop(controls);
    if options.without_image {
        return Err(Refusal::NoGeneration);
    }

    files.load_image().await?;
    // The older journals describe changes to an image in the older format. A
    // computer that has one is upgraded later instead.
    let is_disk = rootfs::mounted_format_version() == Some(3);
    let new = !options.require_existing && !has_earlier_journal(files).await?;
    if !new && is_disk {
        return Err(Refusal::NoGeneration);
    }
    if !new || !(is_disk || options.convert_image) {
        return Ok(None);
    }
    let base = match options.base.filter(|_| options.install) {
        Some(base) => base,
        None => image_digest(&files.host)?,
    };
    volumes::install(files, base, options.install).await.map(Some)
}

/// The SHA-256 of the loaded image, which names what a computer started from.
fn image_digest<H: DiskHost>(host: &H) -> Result<[u8; 32], Errno> {
    if let Some(binding) = rootfs::persistent_image_binding() {
        return Ok(binding.digest);
    }
    let length = rootfs::image_length().ok_or(Errno::ENODEV)?;
    crate::storage_digest::digest(length, |offset, bytes| host.image_read(offset, bytes))
}

async fn unfinished<H: DiskHost>(files: &Files<H>, controls: Option<&Controls<H>>) -> Result<bool, Refusal> {
    let record = controls.and_then(Controls::current);
    // A record that names a generation needs no look at the other files.
    if record.is_some_and(|record| record.slot.is_some()) {
        return Ok(false);
    }
    let installed = has_volume_files(files, 3, true).await?;
    Ok(install_unfinished(record, installed, has_earlier_journal(files).await?))
}

/// Whether there are files of a KIFS disk, except, if `image`, the first
/// volume, which can be an image that was moved in.
async fn has_volume_files<H: DiskHost>(files: &Files<H>, slots: u64, image: bool) -> Result<bool, Refusal> {
    for slot in 0..slots {
        for file in volumes::FILES {
            if image && slot == 0 && file == "volume" { continue; }
            if files.exists(&volume_name(slot, file)).await? { return Ok(true); }
        }
    }
    Ok(false)
}

async fn has_earlier_journal<H: DiskHost>(files: &Files<H>) -> Result<bool, Refusal> {
    if files.exists("journal").await? { return Ok(true); }
    let names = files.list().await?;
    Ok(names.iter().any(|name| {
        let mut parts = name.splitn(2, |byte| *byte == b'.');
        let slot = parts.next().and_then(|slot| slot.strip_prefix(b"g"));
        slot.is_some_and(|number| !number.is_empty() && number.iter().all(u8::is_ascii_digit))
            && matches!(parts.next(), Some(b"journal" | b"index" | b"seal"))
    }))
}

fn volume_name(slot: u64, file: &str) -> String {
    format!("g{slot}.{file}")
}

/// A file of an older journal. `None` is the first one, before generations.
fn legacy_name(slot: Option<u64>, file: &str) -> String {
    match slot {
        Some(slot) => volume_name(slot, file),
        None => String::from(file),
    }
}
