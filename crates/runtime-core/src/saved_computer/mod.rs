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
//! A disk is a KIFS volume ([`volumes`]). Computers from before that keep their
//! changes to an image in a journal ([`journals`]) until they are upgraded.

mod controls;
mod files;
mod journals;
mod volumes;

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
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
use journals::{Journal, Limits, Rootfs};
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
    /// The image is loaded and the computer keeps its changes to it in an
    /// older journal.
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
    /// Make a disk of an older journal.
    pub upgrade: Option<Upgrade>,
    /// Keep changes in an older journal that only holds what is in files.
    pub fixed: bool,
    /// The digest of the image the computer started from.
    pub base: Option<[u8; 32]>,
    pub nosuid: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Upgrade {
    /// Give the disk at least the default size.
    pub development: bool,
    /// Give a new computer's disk a redo journal.
    pub journaled: bool,
}

/// What the kernel keeps changes in.
enum Saved<H: DiskHost> {
    Disk(Disk),
    Journal(Journal<H>, Rootfs<H>),
}

impl<H: DiskHost> Saved<H> {
    fn outcome(&self) -> Outcome {
        match self {
            Self::Disk(disk) => Outcome::Mounted { journaled: disk.journaled },
            Self::Journal(..) => Outcome::Journal,
        }
    }

    fn needs_compaction(&self) -> bool {
        match self {
            Self::Disk(_) => rootfs::kifs_compaction_needed() == Ok(true),
            Self::Journal(journal, tree) => journal.needs_compaction(tree, Limits::default().tail) == Ok(true),
        }
    }

    async fn compact(&mut self, files: &Files<H>, stopped: &AtomicBool) -> Result<bool, Refusal> {
        match self {
            Self::Disk(disk) => volumes::compact(files, disk, stopped).await,
            Self::Journal(journal, tree) => journals::compact(files, tree, journal, stopped).await,
        }
    }
}

type Task = Pin<Box<dyn Future<Output = Result<Outcome, Refusal>> + Send>>;

pub struct SavedComputer<H: DiskHost> {
    files: Files<H>,
    running: Option<(Operation, Task)>,
    saved: Arc<Mutex<Option<Saved<H>>>>,
    stopped: Arc<AtomicBool>,
    rest_until: u64,
}

impl<H: DiskHost> SavedComputer<H> {
    pub fn new(host: H) -> Self {
        Self {
            files: Files::new(host),
            running: None,
            saved: Arc::default(),
            stopped: Arc::default(),
            rest_until: 0,
        }
    }

    /// Open the computer. The host hears of the end through
    /// [`DiskHost::done`], perhaps before this returns.
    pub fn open(&mut self, options: Options) -> Result<(), Errno> {
        if self.running.is_some() || self.saved.lock().is_some() {
            return Err(Errno::EBUSY);
        }
        let (files, saved) = (self.files.clone(), self.saved.clone());
        self.start(Operation::Open, async move {
            let opened = open(&files, options).await?;
            rootfs::set_nosuid(options.nosuid);
            // Programs must be able to walk to every host directory.
            rootfs::ensure_foreign_mount_parents();
            rootfs::set_enabled(true);
            let outcome = opened.outcome();
            *saved.lock() = Some(opened);
            Ok(outcome)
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
        let mut saved = self.saved.lock().take().ok_or(Errno::ENODEV)?;
        let (files, place, stopped) = (self.files.clone(), self.saved.clone(), self.stopped.clone());
        self.start(Operation::Compact, async move {
            let result = saved.compact(&files, &stopped).await;
            let outcome = saved.outcome();
            *place.lock() = Some(saved);
            if result? { Ok(outcome) } else { Err(Refusal::Stopped) }
        });
        Ok(())
    }

    /// Compact when the disk has grown enough. The host asks after it wrote
    /// the disk's changes back.
    pub fn compact_if_needed(&mut self) {
        if self.running.is_none()
            && !self.stopped.load(Ordering::Relaxed)
            && self.files.host.now_ms() >= self.rest_until
            && self.saved.lock().as_ref().is_some_and(Saved::needs_compaction)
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

async fn open<H: DiskHost>(files: &Files<H>, options: Options) -> Result<Saved<H>, Refusal> {
    if options.fixed {
        files.load_image().await?;
        return open_journal(files, options).await;
    }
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
        return Ok(Saved::Disk(disk));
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
        return open_journal(files, options).await;
    }
    let base = match options.base.filter(|_| options.install) {
        Some(base) => base,
        None => image_digest(&files.host)?,
    };
    volumes::install(files, base, options.install).await.map(Saved::Disk)
}

async fn open_journal<H: DiskHost>(files: &Files<H>, options: Options) -> Result<Saved<H>, Refusal> {
    let tree = Rootfs { files: files.clone(), base_digest: image_digest(&files.host)?, resizable: !options.fixed };
    let journal = journals::open(files, &tree, Limits::default(), options.require_existing).await?;
    if let Some(Upgrade { development, journaled }) = options.upgrade {
        // 2026-12-02: A computer that exists keeps the kind of disk that its
        // own version knows.
        let journaled = journaled && !options.require_existing;
        if let Some(mut disk) = volumes::upgrade(files, &journal, development, journaled).await? {
            let left = journal.left();
            disk.finish_retirement(files).await;
            left.retire_first(files).await;
            return Ok(Saved::Disk(disk));
        }
    }
    Ok(Saved::Journal(journal, tree))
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
    Ok(files.exists("journal").await? || !journal_slots(files).await?.is_empty())
}

/// The slots that the names of an older journal's files mention.
async fn journal_slots<H: DiskHost>(files: &Files<H>) -> Result<BTreeSet<u64>, Refusal> {
    let mut slots = BTreeSet::new();
    for name in files.list().await? {
        let mut parts = name.splitn(2, |byte| *byte == b'.');
        let slot = parts.next().and_then(|slot| slot.strip_prefix(b"g"));
        let Some(digits) = slot.filter(|digits| !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)) else {
            continue;
        };
        if !matches!(parts.next(), Some(b"journal" | b"index" | b"seal")) { continue; }
        let number = core::str::from_utf8(digits).ok().and_then(|digits| digits.parse().ok());
        let canonical = digits == b"0" || digits[0] != b'0';
        slots.insert(number.filter(|number| canonical && *number < (1 << 53) - 1).ok_or(Errno::EINVAL)?);
    }
    Ok(slots)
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
