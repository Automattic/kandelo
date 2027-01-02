//! How a computer starts.
//!
//! The host says all it knows in one record
//! ([`kandelo_shared::computer_start_wire`]) before the first program. Which
//! step comes first, what is allowed and what a missing field means is decided
//! here, so that every host starts a computer the same way. If anything is
//! refused, the computer does not start, and the host shows why.
//!
//! The files of a saved computer are on its disk, which is opened last. That goes
//! on after [`start`] ([`crate::saved_computer`]).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering};

use kandelo_shared::Errno;
use kandelo_shared::computer_start_wire::{self as wire, MAX_KERNEL_PAGES};
use kandelo_shared::platform_limits::MAX_KERNEL_IO_BUDGET_BYTES;

use crate::positioned_storage::PositionedStorage;
use crate::process::HostIO;
use crate::process_table::ProcessTable;
use crate::saved_computer::Options;
use crate::{audio, exchange, exec_target, image_build_determinism, memory_group, rootfs, syscall_trace, syscalls, tmpfs};

const WASM_PAGE: u64 = 65536;
/// What is kept in memory of the files' names and attributes.
const MAX_METADATA: u64 = 64 << 20;

/// Why a computer does not start.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub errno: Errno,
    /// Names the field and the reason, for the person who starts it.
    pub reason: String,
}

impl Refusal {
    pub fn second_start() -> Self {
        let reason = String::from("a computer starts only once, before its first program");
        Self { errno: Errno::EBUSY, reason }
    }
}

fn refuse<T>(errno: Errno, reason: String) -> Result<T, Refusal> {
    Err(Refusal { errno, reason })
}

/// Name what was refused.
trait Named<T> {
    fn named(self, what: &str) -> Result<T, Refusal>;
}

impl<T> Named<T> for Result<T, Errno> {
    fn named(self, what: &str) -> Result<T, Refusal> {
        self.map_err(|errno| Refusal { errno, reason: format!("{what} was refused (errno {})", errno as u32) })
    }
}

struct Record<'a>(&'a [u8]);

impl Record<'_> {
    fn value(&self, field: usize) -> u64 {
        u64::from_le_bytes(self.0[8 * field..][..8].try_into().unwrap())
    }

    /// A field that has 32 bits.
    fn number(&self, field: usize, what: &str) -> Result<u32, Refusal> {
        u32::try_from(self.value(field)).or_else(|_| refuse(Errno::EINVAL, format!("{what} is too large")))
    }

    /// 32 bytes in four fields.
    fn digest(&self, field: usize) -> [u8; 32] {
        self.0[8 * field..][..32].try_into().unwrap()
    }

    fn has(&self, flag: u64) -> bool {
        self.value(wire::FLAGS) & flag != 0
    }
}

/// The image of so many bytes that the host gives, as something to read files
/// from while the computer runs.
pub type OpenImage<'a> = &'a dyn Fn(u64) -> Box<dyn PositionedStorage + Send>;

/// The image with a computer's files, which the host gives in pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image {
    pub length: u64,
    /// Its SHA-256, if the host knows what it has to be.
    pub digest: Option<[u8; 32]>,
}

/// The most bytes that files in the exchange have together. They are in the
/// kernel's memory, of which `pages` is the most.
fn exchange_limit(pages: u64) -> u64 {
    (pages * 65536 / 4).min(256 << 20)
}

/// Start the computer. `settle_waker` is what a memory group calls when
/// something settles. Returns how to open its disk if it is a saved one.
pub fn start(
    record: &[u8],
    table: &mut ProcessTable,
    host: &mut dyn HostIO,
    open_image: OpenImage<'_>,
    settle_waker: fn(),
) -> Result<Option<Options>, Refusal> {
    if record.len() != wire::RECORD_BYTES {
        return refuse(Errno::EINVAL, format!("the start record has {} bytes, not {}", record.len(), wire::RECORD_BYTES));
    }
    let record = Record(record);
    let unknown = record.value(wire::FLAGS) & !wire::ALL_FLAGS;
    if unknown != 0 {
        return refuse(Errno::EINVAL, format!("the start record has unknown flags {unknown:#x}"));
    }
    // A program could have seen the clock or the files as they were before.
    if table.has_allocated_user_tasks() {
        return Err(Refusal::second_start());
    }

    if record.has(wire::HAS_CONTRACT) {
        exec_target::set_program_contract(record.digest(wire::PROGRAM_CONTRACT));
    }
    // Before anything reads a clock or asks for random bytes: the image that is
    // built would differ each time.
    if record.has(wire::IMAGE_BUILD) {
        image_build_determinism::enable(&record.value(wire::BUILD_SEED).to_le_bytes(), record.value(wire::BUILD_EPOCH))
            .named("the seed and time of an image build")?;
    }
    if record.value(wire::PROCESSORS) != 0 {
        syscalls::set_online_cpus(record.value(wire::PROCESSORS).min(u32::MAX.into()) as u32);
    }
    if record.value(wire::MOST_TASKS) != 0 {
        table.limit_tasks(record.number(wire::MOST_TASKS, "the number of processes and threads")?);
    }
    let width = |flag, bytes| if record.has(flag) { bytes } else { 0 };
    syscall_trace::log_calls(width(wire::LOG_CALLS_32, 4) | width(wire::LOG_CALLS_64, 8));
    set_budgets(&record)?;
    crate::netif::set_way_out(record.has(wire::WAY_OUT), record.has(wire::WAY_OUT_TAKES_UDP));
    if record.has(wire::DEVICES_OPEN) {
        crate::devfs::open_to_everyone();
    }

    // Files without a time of their own get this one.
    match image_build_determinism::epoch_sec() {
        // `enable` has seen that it fits.
        Some(epoch) => rootfs::set_now(epoch as i64, 0),
        None => {
            let (seconds, nanoseconds) =
                host.host_clock_gettime(kandelo_shared::clock::CLOCK_REALTIME).named("reading the clock")?;
            rootfs::set_now(seconds, nanoseconds as u32);
        }
    }
    tmpfs::set_enabled(true);
    let image = (record.value(wire::IMAGE_LENGTH) != 0).then(|| Image {
        length: record.value(wire::IMAGE_LENGTH),
        digest: record.has(wire::HAS_IMAGE_DIGEST).then(|| record.digest(wire::IMAGE_DIGEST)),
    });
    let disk = saved_disk(&record, image)?;
    if disk.is_none() && let Some(image) = image {
        mount_image(&image, record.has(wire::NOSUID), open_image, host)?;
    }

    exchange::batches::init(record.value(wire::EXCHANGE_NONCE));
    tmpfs::set_byte_limit(exchange::MOUNT_PATH, Some(exchange_limit(record.value(wire::KERNEL_PAGES))))
        .named("the limit of the exchange")?;
    exchange::activation::configure(if record.has(wire::EXCHANGE_ON_DEMAND) {
        exchange::activation::Mode::OnDemand
    } else {
        exchange::activation::Mode::Off
    });
    if record.value(wire::GROUP_BYTES) != 0 {
        memory_group::set_settle_waker(settle_waker);
        let platform = if record.has(wire::PROVISION_AT_CONSTRUCTION) {
            memory_group::PLATFORM_PROVISION_AT_CONSTRUCTION
        } else {
            0
        };
        let groups = record.number(wire::GROUPS, "the number of memory groups")?;
        table
            .memory_groups()
            .configure_computer(record.value(wire::GROUP_BYTES), groups, platform)
            .named("the memory for memory groups")?;
    }
    if record.has(wire::DISPLAY) {
        table.kgpu_attach(record.has(wire::GPU_RUNS), record.has(wire::GPU_RENDERS));
    }
    let sound = record.number(wire::SOUND, "the way to play sound")?;
    if sound != kandelo_shared::pcm::PCM_TRANSPORT_UNCLAIMED {
        audio::claim_transport(sound).named("the way to play sound")?;
    }
    Ok(disk)
}

static KERNEL_PAGES: AtomicUsize = AtomicUsize::new(0);

/// How many pages of 64 KiB the kernel's memory can have. 0 before the start.
pub fn kernel_pages() -> usize {
    KERNEL_PAGES.load(Ordering::Relaxed)
}

/// How to open the disk of a saved computer.
fn saved_disk(record: &Record, image: Option<Image>) -> Result<Option<Options>, Refusal> {
    let [install, without_image, require_existing] =
        [wire::NEW_DISK, wire::DISK_ONLY, wire::DISK_MUST_EXIST].map(|flag| record.has(flag));
    if !record.has(wire::SAVED_COMPUTER) {
        return if install || without_image || require_existing {
            refuse(Errno::EINVAL, String::from("only a saved computer has a disk"))
        } else {
            Ok(None)
        };
    }
    if without_image == image.is_some() {
        return refuse(Errno::EINVAL, String::from("a saved computer needs an image, or a disk that is there"));
    }
    let base = image.and_then(|image| image.digest).filter(|_| install);
    if install && base.is_none() {
        return refuse(Errno::EINVAL, String::from("a new disk needs the digest of its image"));
    }
    // The bytes on a new disk were checked when they were written there.
    let image = image.map(|image| Image { digest: image.digest.filter(|_| !install), ..image });
    let nosuid = record.has(wire::NOSUID);
    Ok(Some(Options { install, without_image, require_existing, base, nosuid, image }))
}

/// Bound what the kernel keeps.
fn set_budgets(record: &Record) -> Result<(), Refusal> {
    let [io, metadata] = budgets(record.value(wire::KERNEL_PAGES), record.value(wire::METADATA_BYTES))?;
    KERNEL_PAGES.store(record.value(wire::KERNEL_PAGES) as usize, Ordering::Relaxed);
    rootfs::set_io_budget_bytes(io as usize).named(&format!("a budget of {io} bytes for reading and writing"))?;
    rootfs::set_metadata_budget_bytes(metadata as usize)
        .named(&format!("a budget of {metadata} bytes for the names of files"))
}

/// How many bytes a kernel with so many `pages` may use for reading and
/// writing, and for files' names and attributes, for which the host asked for
/// `metadata` or for nothing. Neither takes memory now. The first also bounds
/// what is kept for mappings and for children after a fork.
fn budgets(pages: u64, metadata: u64) -> Result<[u64; 2], Refusal> {
    if !(1..=MAX_KERNEL_PAGES).contains(&pages) {
        return refuse(Errno::EINVAL, format!("the kernel's memory must have 1 to {MAX_KERNEL_PAGES} pages, not {pages}"));
    }
    let share = |most: u64| (pages * WASM_PAGE / 8).min(most);
    let most = share(MAX_METADATA);
    if metadata > most {
        return refuse(Errno::EINVAL, format!("rootfsMetadataBytes must be no greater than {most}, not {metadata}"));
    }
    Ok([share(MAX_KERNEL_IO_BUDGET_BYTES as u64), if metadata == 0 { most } else { metadata }])
}

/// Check the image and mount it where it is. The kernel reads it as programs
/// need it, and keeps their changes in memory.
fn mount_image(
    image: &Image,
    nosuid: bool,
    open_image: OpenImage<'_>,
    host: &mut dyn HostIO,
) -> Result<(), Refusal> {
    // Mounting forgets what the check found, which the kernel log tells.
    check_image(image, host)?;
    rootfs::mount_image_in_memory(open_image(image.length)).or_else(|errno| {
        rootfs::reset();
        refuse_image(errno)
    })?;
    // The guest must be able to walk to every host directory.
    rootfs::ensure_foreign_mount_parents();
    // Mounting the image forgets this, and a program could get its owner's rights.
    rootfs::set_nosuid(nosuid);
    rootfs::set_enabled(true);
    Ok(())
}

type Source<'a> = dyn FnMut(rootfs::ByteReq, &mut [u8]) -> Result<usize, Errno> + 'a;

/// See that `image` can be mounted or become the disk of a saved computer, which
/// comes next, and write to the kernel log what it is.
pub fn check_image(image: &Image, host: &mut dyn HostIO) -> Result<(), Refusal> {
    if let Some(expected) = image.digest {
        let digest = crate::storage_digest::digest(image.length, |offset, bytes| host.image_read(bytes, offset))
            .named("reading the image to verify it")?;
        if digest != expected {
            return refuse(Errno::EIO, String::from("rootfs image is damaged; refusing to boot"));
        }
    }
    let count = read_image(image.length, host, |length, source| rootfs::check_image(length, source)).or_else(refuse_image)?;
    rootfs::record_root_image_loaded(host, count);
    Ok(())
}

fn refuse_image<T>(errno: Errno) -> Result<T, Refusal> {
    // An image that must be built again gets a hint: a bare errno is none.
    let hint = match errno {
        Errno::ENOMEM => format!("; rootfs metadata budget is {} bytes", rootfs::metadata_budget_usage().1),
        Errno::EOPNOTSUPP => String::from("; it is in a format from before KIFS v3 and must be rebuilt"),
        Errno::EPROTO => format!("; {}", other_abi()),
        _ => String::new(),
    };
    refuse(errno, format!("kernel refused the `/` VFS image (errno {}){hint}", errno as u32))
}

/// What is wrong with an image for another kernel.
pub fn other_abi() -> String {
    format!(
        "the image was built for a different kernel ABI than this build runs (ABI {}); rebuild the image",
        kandelo_shared::ABI_VERSION,
    )
}

/// Have `read` read the root image, which the host gives in pieces.
fn read_image(
    length: u64,
    host: &mut dyn HostIO,
    read: impl FnOnce(u64, &mut Source) -> Result<usize, Errno>,
) -> Result<usize, Errno> {
    let mut ahead = crate::page_cache::ReadAhead::new(length);
    read(length, &mut |request, bytes| match request {
        rootfs::ByteReq::Deferred { uri, offset, size } => host.fetch_deferred(&uri, bytes, offset, size),
        rootfs::ByteReq::DiscardDeferred { uri } => {
            host.discard_deferred(&uri);
            Ok(0)
        }
        rootfs::ByteReq::Image { offset } => ahead.read(offset, bytes, |at, bytes| host.image_read(bytes, at)),
    })
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::syscalls::tests::MockHostIO;
    use crate::test_fixtures::tiny_image;
    use alloc::vec::Vec;

    /// An image as the host gives it.
    struct ReadOnly(Vec<u8>);

    impl PositionedStorage for ReadOnly {
        fn len(&mut self) -> Result<u64, Errno> {
            Ok(self.0.len() as u64)
        }
        fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
            let from = usize::try_from(offset).map_err(|_| Errno::EIO)?;
            let source = from.checked_add(bytes.len()).and_then(|end| self.0.get(from..end));
            bytes.copy_from_slice(source.ok_or(Errno::EIO)?);
            Ok(())
        }
        fn write_all_at(&mut self, _: u64, _: &[u8]) -> Result<(), Errno> {
            Err(Errno::EROFS)
        }
        fn flush(&mut self) -> Result<(), Errno> {
            Ok(())
        }
        fn truncate(&mut self, _: u64) -> Result<(), Errno> {
            Err(Errno::EROFS)
        }
    }

    /// Has the fields that every computer needs, and `more`.
    fn record(more: &[(usize, u64)]) -> Vec<u8> {
        let mut fields = [0; wire::FIELDS];
        fields[wire::KERNEL_PAGES] = MAX_KERNEL_PAGES;
        for (field, value) in more {
            fields[*field] = *value;
        }
        fields.iter().flat_map(|field: &u64| field.to_le_bytes()).collect()
    }

    fn begin(record: &[u8]) -> Result<Option<Options>, Refusal> {
        begin_on(&mut MockHostIO::new(), record, || ()).map(|(started, ())| started)
    }

    /// Start a computer on `host`, and `look` at it before it is gone.
    fn begin_on<T>(host: &mut MockHostIO, record: &[u8], look: impl FnOnce() -> T) -> Result<(Option<Options>, T), Refusal> {
        let before = [rootfs::set_enabled(false), tmpfs::set_enabled(false)];
        // The other tests of this process have the same budgets.
        let budgets = [rootfs::io_budget_usage().1, rootfs::metadata_budget_usage().1];
        let pages = KERNEL_PAGES.load(Ordering::Relaxed);
        rootfs::reset();
        let mut table = ProcessTable::new();
        table.ensure_init().unwrap();
        let image = host.image.clone();
        let open_image = |_| Box::new(ReadOnly(image.clone())) as Box<dyn PositionedStorage + Send>;
        let result = start(record, &mut table, host, &open_image, || {}).map(|started| (started, look()));
        rootfs::set_enabled(before[0]);
        tmpfs::set_enabled(before[1]);
        rootfs::reset();
        KERNEL_PAGES.store(pages, Ordering::Relaxed);
        rootfs::set_io_budget_bytes(budgets[0]).unwrap();
        rootfs::set_metadata_budget_bytes(budgets[1]).unwrap();
        result
    }

    #[test]
    fn a_computer_without_an_image_starts() {
        assert_eq!(begin(&record(&[])), Ok(None));
        assert_eq!(begin(&record(&[(wire::GROUP_BYTES, 1 << 30), (wire::GROUPS, 4)])), Ok(None));
    }

    #[test]
    fn a_computer_can_start_with_its_devices_open_to_everyone() {
        use crate::devfs::{access, reset_access};
        use crate::syscalls::VirtualDevice::*;
        let modes = || [Dsp, Mice, Kmsg, Null].map(|device| access(device).mode);
        reset_access();
        begin(&record(&[])).unwrap();
        assert_eq!(modes(), [0o660, 0o660, 0o444, 0o666]);
        begin(&record(&[(wire::FLAGS, wire::DEVICES_OPEN)])).unwrap();
        assert_eq!(modes(), [0o666, 0o666, 0o444, 0o666]);
        assert_eq!(access(Dsp).gid, kandelo_shared::device_groups::AUDIO);
        reset_access();
    }

    #[test]
    fn a_saved_computer_goes_on_with_its_disk() {
        let there = Options { without_image: true, require_existing: true, ..Options::default() };
        let flags = wire::SAVED_COMPUTER | wire::DISK_ONLY | wire::DISK_MUST_EXIST;
        assert_eq!(begin(&record(&[(wire::FLAGS, flags)])), Ok(Some(there)));

        // The image is only looked at if there is no disk.
        let image = Image { length: 4096, digest: None };
        let first = Options { image: Some(image), nosuid: true, ..Options::default() };
        let flags = wire::SAVED_COMPUTER | wire::NOSUID;
        assert_eq!(begin(&record(&[(wire::FLAGS, flags), (wire::IMAGE_LENGTH, 4096)])), Ok(Some(first)));

        let digest = [(wire::IMAGE_LENGTH, 4096), (wire::IMAGE_DIGEST, 7)];
        let flags = wire::SAVED_COMPUTER | wire::HAS_IMAGE_DIGEST;
        let expected = {
            let mut expected = [0; 32];
            expected[0] = 7;
            expected
        };
        let checked = Options { image: Some(Image { digest: Some(expected), ..image }), ..Options::default() };
        assert_eq!(begin(&record(&[&digest[..], &[(wire::FLAGS, flags)]].concat())), Ok(Some(checked)));
        let new = Options { install: true, base: Some(expected), image: Some(image), ..Options::default() };
        let made = begin(&record(&[&digest[..], &[(wire::FLAGS, flags | wire::NEW_DISK)]].concat()));
        assert_eq!(made, Ok(Some(new)), "its bytes were checked before");
    }

    #[test]
    fn an_image_can_be_kept_from_giving_programs_its_owners_rights() {
        let mut host = MockHostIO::new();
        host.image = tiny_image().to_vec();
        for (flags, ignored) in [(0, false), (wire::NOSUID, true)] {
            let record = record(&[(wire::FLAGS, flags), (wire::IMAGE_LENGTH, host.image.len() as u64)]);
            let (_, found) = begin_on(&mut host, &record, || (rootfs::is_enabled(), rootfs::is_nosuid())).unwrap();
            assert_eq!(found, (true, ignored));
        }
    }

    #[test]
    fn the_kernel_log_begins_with_the_kernel_and_the_image() {
        let mut host = MockHostIO::new();
        host.image = tiny_image().to_vec();
        let length = host.image.len();
        crate::kmsg::reset_test_ring();
        let record = record(&[(wire::IMAGE_LENGTH, length as u64)]);
        let (_, log) = begin_on(&mut host, &record, || {
            crate::kmsg::with_ring(|ring| {
                (ring.oldest_seq()..ring.head_seq())
                    .map(|seq| String::from_utf8_lossy(ring.read_at(seq).unwrap().text).into_owned())
                    .collect::<Vec<_>>()
            })
        })
        .unwrap();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].starts_with(&format!("kernel ABI {}", kandelo_shared::ABI_VERSION)), "{log:?}");
        assert!(log[1].starts_with(&format!("rootfs: mounted VFS image of {length} bytes")), "{log:?}");
    }

    #[test]
    fn the_calls_of_either_kind_of_program_can_be_logged() {
        for (flags, logged) in [
            (0, [false, false]),
            (wire::LOG_CALLS_32, [true, false]),
            (wire::LOG_CALLS_64, [false, true]),
            (wire::LOG_CALLS_32 | wire::LOG_CALLS_64, [true, true]),
            (0, [false, false]),
        ] {
            assert_eq!(begin(&record(&[(wire::FLAGS, flags)])), Ok(None));
            assert_eq!([4, 8].map(syscall_trace::logs_calls_of), logged);
        }
    }

    #[test]
    fn the_exchange_takes_no_more_than_a_quarter_of_the_kernels_memory() {
        let limit = |more: &[(usize, u64)]| {
            begin_on(&mut MockHostIO::new(), &record(more), || tmpfs::byte_usage(exchange::MOUNT_PATH).unwrap().1).unwrap().1
        };
        assert_eq!(limit(&[]), Some(256 << 20));
        assert_eq!(limit(&[(wire::KERNEL_PAGES, 2048)]), Some(32 << 20));
    }

    #[test]
    fn a_refusal_names_the_field_and_the_reason() {
        let good = record(&[]);
        for length in [0, 1, good.len() - 1] {
            let refusal = begin(&good[..length]).unwrap_err();
            assert_eq!((refusal.errno, refusal.reason.contains("160")), (Errno::EINVAL, true), "{}", refusal.reason);
        }
        for (more, errno, reason) in [
            (&[(wire::FLAGS, 1 << 40)][..], Errno::EINVAL, "unknown flags 0x10000000000"),
            (&[(wire::KERNEL_PAGES, 0)], Errno::EINVAL, "1 to 16384 pages, not 0"),
            (&[(wire::KERNEL_PAGES, u64::MAX)], Errno::EINVAL, "pages"),
            (&[(wire::METADATA_BYTES, (64 << 20) + 1)], Errno::EINVAL, "rootfsMetadataBytes must be no greater than 67108864"),
            (&[(wire::GROUP_BYTES, 1 << 30)], Errno::EINVAL, "memory for memory groups"),
            (&[(wire::GROUP_BYTES, u64::MAX), (wire::GROUPS, 1)], Errno::EINVAL, "memory for memory groups"),
            (&[(wire::GROUP_BYTES, 1 << 30), (wire::GROUPS, 1 << 32)], Errno::EINVAL, "number of memory groups"),
            (&[(wire::MOST_TASKS, 1 << 32)], Errno::EINVAL, "number of processes and threads"),
            (&[(wire::SOUND, 9)], Errno::EINVAL, "way to play sound"),
            (&[(wire::FLAGS, wire::DISK_MUST_EXIST)], Errno::EINVAL, "only a saved computer has a disk"),
            (&[(wire::FLAGS, wire::SAVED_COMPUTER)], Errno::EINVAL, "needs an image, or a disk"),
            (&[(wire::FLAGS, wire::SAVED_COMPUTER | wire::DISK_ONLY), (wire::IMAGE_LENGTH, 1)], Errno::EINVAL, "needs an image, or a disk"),
            (&[(wire::FLAGS, wire::SAVED_COMPUTER | wire::NEW_DISK), (wire::IMAGE_LENGTH, 1)], Errno::EINVAL, "digest of its image"),
        ] {
            let refusal = begin(&record(more)).expect_err(reason);
            assert_eq!(refusal.errno, errno, "{}", refusal.reason);
            assert!(refusal.reason.contains(reason), "{} does not say {reason}", refusal.reason);
        }
        // What the host gives as an image is none.
        let refusal = begin(&record(&[(wire::IMAGE_LENGTH, 4096)])).unwrap_err();
        assert!(refusal.reason.contains("kernel refused the `/` VFS image"), "{}", refusal.reason);
        // Whatever the bytes are, there is an answer.
        for at in 0..good.len() {
            for byte in [1, 0x7f, 0xff] {
                let field = at / 8;
                // These count for the whole test process.
                if [wire::FLAGS, wire::PROCESSORS, wire::KERNEL_PAGES, wire::METADATA_BYTES, wire::SOUND].contains(&field) {
                    continue;
                }
                let mut damaged = good.clone();
                damaged[at] = byte;
                let _ = begin(&damaged);
            }
        }
    }

    #[test]
    fn the_budgets_follow_from_the_kernels_memory() {
        assert_eq!(budgets(MAX_KERNEL_PAGES, 0), Ok([128 << 20, 64 << 20]));
        assert_eq!(budgets(1024, 0), Ok([8 << 20, 8 << 20]));
        assert_eq!(budgets(1024, 1 << 20), Ok([8 << 20, 1 << 20]));
        assert!(budgets(1024, (8 << 20) + 1).is_err());
    }
}
