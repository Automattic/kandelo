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

use crate::computer_start::Image;
use crate::overlay_activation::{ActivationRecord, Checksum};
use crate::rootfs;
use controls::Controls;
pub use files::{DiskHost, FileHost};
use files::{Files, Runner};
use volumes::Disk;

/// How long automatic compaction rests after a failure, and how long to wait
/// before asking again whether there is room.
const REST_MS: u64 = 30_000;

/// How long a change may be only in memory, when no program asks for more. After
/// each operation on the disk, the kernel looks at its size as soon.
const WRITE_BACK_MS: u64 = 1_000;

/// What a disk may grow before the host is asked again whether there is room.
const GROWTH: u64 = 16 << 20;

/// What there should be room for beside a copy of the disk.
const SPARE: u64 = 64 << 20;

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

/// What is left of the room that the host has for disks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Storage {
    #[default]
    Enough,
    /// The disk can hardly be copied any more. Compaction, which gives back the
    /// space of old blocks, needs a copy, so from here on it only fills up.
    Low,
    /// Storage refused a write.
    Full,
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
    /// The image cannot be made into a disk.
    Image(Errno),
    /// Making the image into a disk failed.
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

    /// For the person whose computer it is.
    pub fn reason(self) -> String {
        match self {
            Self::NoGeneration => {
                String::from("persistent overlay has no valid journal generation; refusing to reset the computer")
            },
            Self::OlderFormat => String::from(
                "this computer was saved by an earlier version of Kandelo, in a format that this version no longer opens"),
            Self::Unfinished => String::from("this computer's disk was never finished"),
            Self::Unconfirmed(error) => format!(
                "it is not certain that this computer's last changes are on its disk (errno {})", error as u32),
            Self::Mount(Errno::EOPNOTSUPP) => String::from("kernel refused the KIFS v3 root volume \
                (the volume uses the retired SHA-256 format from a development build)"),
            Self::Mount(Errno::EPROTO) => {
                format!("kernel refused the KIFS v3 root volume ({})", crate::computer_start::other_abi())
            }
            Self::Mount(error) => format!("kernel refused the KIFS v3 root volume (errno {})", error as u32),
            Self::Image(error) => format!("kernel refused the `/` VFS image (errno {})", error as u32),
            Self::Install(error) => format!("Filesystem installation failed (errno {})", error as u32),
            Self::Failed(Errno::ENOMEM) => format!(
                "The kernel has too little memory for this computer's disk (errno {})", Errno::ENOMEM as u32),
            Self::Failed(error) => {
                format!("The computer's disk could not be read or written (errno {})", error as u32)
            }
            Self::Stopped => String::from("The computer stopped before its disk was compacted"),
        }
    }
}

impl From<Errno> for Refusal {
    fn from(error: Errno) -> Self {
        Self::Failed(error)
    }
}

/// What the host knows about the computer it wants to open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    /// What a new disk is made of.
    pub image: Option<Image>,
}

pub struct SavedComputer<H: DiskHost> {
    runner: Runner<H, Ended>,
    operation: Operation,
    saved: Arc<Mutex<Option<Disk<H>>>>,
    stopped: Arc<AtomicBool>,
    /// Somebody waits for a compaction, not only for the look at the disk that
    /// is under way.
    wanted: Arc<AtomicBool>,
    rest_until: u64,
    /// When to write back changes that are only in memory.
    write_at: Option<u64>,
    /// When to look at the disk's size though nothing changed.
    look_at: Option<u64>,
    /// Why the last write failed. A person hears of it once.
    write_error: Option<Errno>,
    storage: Storage,
    /// The size of the disk's file when the host was asked about room.
    asked_at: Option<u64>,
}

struct Ended {
    /// `None` when nothing had to be done and nobody asked for it.
    result: Option<Result<Mounted, Refusal>>,
    storage: Option<Storage>,
}

impl From<Result<Mounted, Refusal>> for Ended {
    fn from(result: Result<Mounted, Refusal>) -> Self {
        Self { result: Some(result), storage: None }
    }
}

impl<H: DiskHost> SavedComputer<H> {
    pub fn new(host: H) -> Self {
        Self {
            runner: Runner::new(host),
            operation: Operation::Open,
            saved: Arc::default(),
            stopped: Arc::default(),
            wanted: Arc::default(),
            rest_until: 0,
            write_at: None,
            look_at: None,
            write_error: None,
            storage: Storage::Enough,
            asked_at: None,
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
            let opened = async {
                let opened = open(&files, options).await?;
                rootfs::set_nosuid(options.nosuid);
                // Programs must be able to walk to every host directory.
                rootfs::ensure_foreign_mount_parents();
                rootfs::set_enabled(true);
                let mounted = Mounted { journaled: opened.journaled };
                *saved.lock() = Some(opened);
                Ok(mounted)
            };
            opened.await.into()
        });
        Ok(())
    }

    /// Compact the mounted disk, or join the compaction under way.
    pub fn compact(&mut self) -> Result<(), Errno> {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(Errno::ESHUTDOWN);
        }
        if self.runner.is_running() && self.operation != Operation::Compact {
            return Err(Errno::EBUSY);
        }
        self.wanted.store(true, Ordering::Relaxed);
        if self.runner.is_running() { Ok(()) } else { self.look_after_disk(false) }
    }

    /// How many milliseconds from now [`Self::tend`] has something to do.
    pub fn due_in(&mut self) -> Option<u64> {
        self.due().map(|(due, now)| due.saturating_sub(now))
    }

    /// When there is something to do, and the time now.
    fn due(&mut self) -> Option<(u64, u64)> {
        if !rootfs::has_unwritten_changes() {
            self.write_at = None;
        }
        let changed = self.write_at.is_none() && rootfs::has_unwritten_changes();
        if (!changed && self.write_at.is_none() && self.look_at.is_none()) || !self.is_open() {
            return None;
        }
        let now = self.runner.files.host.now_ms();
        if changed {
            self.write_at = Some(now.saturating_add(WRITE_BACK_MS));
        }
        self.write_at.into_iter().chain(self.look_at).min().map(|due| (due, now))
    }

    /// The disk is mounted. While an operation runs, that has the disk.
    fn is_open(&self) -> bool {
        self.saved.lock().is_some() || (self.runner.is_running() && self.operation == Operation::Compact)
    }

    /// Write the disk's changes back and look after its size, if it is time.
    pub fn tend(&mut self) {
        let Some((due, now)) = self.due() else { return };
        if due > now {
            return;
        }
        (self.write_at, self.look_at) = (None, None);
        // A failed write is tried again, as long as the disk takes changes.
        let failed = rootfs::write_back_volume().err();
        if let Some(error) = failed && self.write_error != failed {
            self.runner.files.host.note(&format!("rootfs writeback failed: errno {}", error as u32));
        }
        self.write_error = failed;
        self.maintain();
    }

    /// Compact when the disk has grown enough, and see that there is room for
    /// it.
    pub fn maintain(&mut self) {
        if self.runner.is_running() || self.stopped.load(Ordering::Relaxed) || self.saved.lock().is_none() {
            return;
        }
        let Ok(size) = rootfs::disk_size() else { return };
        let rested = self.runner.files.host.now_ms() >= self.rest_until;
        let grown = self.asked_at.is_none_or(|before| size.file >= before.saturating_add(GROWTH));
        let ask = grown
            || self.runner.files.has_refused()
            || (rested && self.storage != Storage::Enough);
        let compact = rootfs::kifs_compaction_needed() == Ok(true);
        if ask || (rested && compact) {
            let _ = self.look_after_disk(ask);
        } else if compact || self.storage != Storage::Enough {
            self.look_at = Some(self.rest_until);
        }
    }

    fn look_after_disk(&mut self, ask: bool) -> Result<(), Errno> {
        let mut disk = self.saved.lock().take().ok_or(Errno::ENODEV)?;
        let files = self.runner.files.clone();
        let (place, stopped, wanted) = (self.saved.clone(), self.stopped.clone(), self.wanted.clone());
        if ask {
            self.asked_at = rootfs::disk_size().ok().map(|size| size.file);
        }
        self.start(Operation::Compact, async move {
            let ended = look_after(&files, &mut disk, ask, &stopped, &wanted).await;
            *place.lock() = Some(disk);
            ended
        });
        Ok(())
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

    fn start(&mut self, operation: Operation, task: impl Future<Output = Ended> + Send + 'static) {
        self.operation = operation;
        let ended = self.runner.start(task);
        self.ended(ended);
    }

    fn ended(&mut self, ended: Option<Ended>) {
        let Some(Ended { result, storage }) = ended else { return };
        let host = &self.runner.files.host;
        self.wanted.store(false, Ordering::Relaxed);
        // Storage that refused a write is full until there is room.
        let storage = storage.filter(|&left| (self.storage, left) != (Storage::Full, Storage::Low));
        if let Some(storage) = storage && storage != self.storage {
            self.storage = storage;
            host.storage(storage);
        }
        let now = host.now_ms();
        if matches!(result, Some(Err(_))) || self.storage != Storage::Enough {
            self.rest_until = now.saturating_add(REST_MS);
        }
        self.look_at = Some(self.rest_until.max(now.saturating_add(WRITE_BACK_MS)));
        crate::wakeup::push_timer_deadline_changed();
        let Some(result) = result else { return };
        if matches!(result, Err(Refusal::Unconfirmed(_))) {
            self.stopped.store(true, Ordering::Relaxed);
        }
        host.done(self.operation, result);
    }
}

/// Compact the disk if it is worth it, or if somebody wants it. With `ask`,
/// also see how much room there is, and compact earlier when it gets short:
/// once a copy does not fit, nothing can make the disk smaller.
async fn look_after<H: DiskHost>(
    files: &Files<H>,
    disk: &mut Disk<H>,
    ask: bool,
    stopped: &AtomicBool,
    wanted: &AtomicBool,
) -> Ended {
    let (mut result, mut storage) = (None, None);
    let mut due = rootfs::kifs_compaction_needed() == Ok(true);
    if ask {
        let refused = files.take_refused();
        // A host that cannot tell has not said that there is too little.
        let room = async |disk: &Disk<H>, copies: u64| {
            let live = rootfs::disk_size().map_or(0, |size| size.live);
            files.has_room(&disk.volume, live.saturating_add(SPARE).saturating_mul(copies)).await.unwrap_or(true)
        };
        storage = Some(Storage::Enough);
        if !room(disk, 2).await {
            let size = rootfs::disk_size().unwrap_or_default();
            let old = size.file.saturating_sub(size.live);
            due |= old >= GROWTH.max(size.live / 8);
            let mut fits = room(disk, 1).await;
            if fits && due && !stopped.load(Ordering::Relaxed) {
                let compacted = compact(files, disk, stopped).await;
                if compacted.is_err() {
                    return Ended { result: Some(compacted), storage: Some(Storage::Low) };
                }
                result = Some(compacted);
                wanted.store(false, Ordering::Relaxed);
                due = false;
                fits = room(disk, 1).await;
            }
            if !fits {
                storage = Some(if refused { Storage::Full } else { Storage::Low });
                // A copy would only fill what is left.
                due = false;
            }
        }
    }
    // A request that comes while this waits joins it.
    if result.is_none() || wanted.load(Ordering::Relaxed) {
        if stopped.load(Ordering::Relaxed) {
            result = Some(Err(Refusal::Stopped));
        } else if due || wanted.load(Ordering::Relaxed) {
            result = Some(compact(files, disk, stopped).await);
        }
    }
    Ended { result, storage }
}

async fn compact<H: DiskHost>(
    files: &Files<H>,
    disk: &mut Disk<H>,
    stopped: &AtomicBool,
) -> Result<Mounted, Refusal> {
    if volumes::compact(files, disk, stopped).await? {
        Ok(Mounted { journaled: disk.journaled })
    } else {
        Err(Refusal::Stopped)
    }
}

async fn open<H: DiskHost>(files: &Files<H>, options: Options) -> Result<Disk<H>, Refusal> {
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

    let image = options.image.ok_or(Refusal::Failed(Errno::ENODEV))?;
    files.host.check_image(&image).map_err(Refusal::Image)?;
    // Reading a large image again only to name it takes a while.
    let base = match options.base.filter(|_| options.install).or(image.digest) {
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
