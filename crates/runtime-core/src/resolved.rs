//! Deferred resources the host resolves into bytes, owned by the kernel from
//! the first byte.
//!
//! # Why this exists
//!
//! An image can describe a file or lazy archive whose bytes are not in the
//! image, naming it by a URI and, usually, its SHA-256. The host resolves
//! that reference into bytes however it can (network, cache, a local or
//! bundled file); everything after that is the kernel's business:
//! where the bytes are kept, when they are checked, when they become
//! readable and what happens when they are wrong.
//!
//! The host hands over each resolved piece ([`data`]) and says when the
//! resolution ended ([`end`]). This module writes the pieces into a scratch
//! store the host provides as plain positioned storage, and describes what
//! storage holds to [`check`], which hashes stored bytes in bounded steps of
//! background work ([`step`]). Moving bytes and checking them are separate
//! concerns: nothing here hashes, and checking never sees a resolution or
//! the size of its pieces. Each resource keeps its own [`check::Check`],
//! reset whenever its stored bytes are rewritten, so the two never need
//! to be brought back into agreement. A resource is readable once it is complete and
//! checked, and a read then compares the recorded digest with the one its
//! image declared ([`arrival`]); no read hashes anything.
//!
//! The kernel tells the host when it needs attention through
//! [`ResolutionPorts::wake`]: [`STEP_MORE`] when background work became
//! pending, so the host runs [`step`] on its task queue until a step no
//! longer reports more, and [`STEP_SETTLED`] when something a parked reader
//! waits on settled.
//!
//! Each URI owns one extent of its declared size, reserved when its first
//! byte arrives and reused by a retried or refused resolution. Extents never
//! move, so resolutions may arrive interleaved and no call copies bytes
//! already stored.

pub mod check;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use spin::Mutex;
use wasm_posix_shared::Errno;

pub use check::{Arrival, STEP_BYTES};
use check::{Check, Checker, Stored};

/// Most resources tracked at once, one per distinct URI.
const MAX_RESOURCES: usize = 64 * 1024;

/// [`step`] or wake flag: background work is pending.
pub const STEP_MORE: i32 = 1;
/// [`step`] or wake flag: a resource became ready or failed, so readers
/// waiting on it should retry.
pub const STEP_SETTLED: i32 = 2;

/// What the kernel needs from its host to resolve resources.
pub trait ResolutionPorts {
    /// Start resolving `uri` (at most `size` bytes) as `request`. `reload`
    /// asks the host to bypass caches: an earlier result was refused.
    fn resolve(&mut self, request: u32, uri: &[u8], size: u64, reload: bool) -> Result<(), Errno>;
    /// Stop delivering `request`.
    fn cancel(&mut self, request: u32);
    /// Resolved bytes failed their check; for the operator's diagnostics.
    fn rejected(&mut self, uri: &[u8]);
    /// Positioned reads and writes of the scratch store.
    fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno>;
    fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno>;
    /// The kernel needs the host's attention: [`STEP_MORE`], [`STEP_SETTLED`]
    /// or both. The host only records it; it must not call into the kernel
    /// from here.
    fn wake(&mut self, events: i32);
}

enum State {
    /// Known, with no bytes: never resolved, or its bytes were refused.
    Idle,
    Resolving { request: u32 },
    /// Every byte is stored; readable once [`check`] accepts them.
    Complete,
    Failed(Errno),
}

struct Resource {
    /// The bound the first request declared; a resolution may not exceed it.
    size: u64,
    offset: u64,
    capacity: u64,
    /// Bytes stored from `offset`.
    stored: u64,
    /// The next resolution must bypass host caches.
    reload: bool,
    /// The current resolution was asked to bypass host caches.
    reloading: bool,
    state: State,
    /// The check of the stored bytes.
    check: Check,
}

impl Resource {
    fn new(size: u64, check: Check) -> Self {
        Resource {
            size,
            offset: 0,
            capacity: 0,
            stored: 0,
            reload: false,
            reloading: false,
            state: State::Idle,
            check,
        }
    }

    fn stored(&self) -> Stored {
        Stored { offset: self.offset, length: self.stored, complete: matches!(self.state, State::Complete) }
    }

    /// Drop the stored bytes, and with them their check: they will be
    /// rewritten from the first byte, or not at all.
    fn rewrite(&mut self) {
        self.stored = 0;
        self.check.reset();
    }

    /// A finished check of the complete bytes.
    fn checked(&self) -> Option<Result<Arrival, Errno>> {
        if matches!(self.state, State::Complete) { self.check.outcome() } else { None }
    }
}

/// [`Checker::step`]'s view of a resource.
fn check_parts(resource: &mut Resource) -> (&mut Check, Stored) {
    let stored = resource.stored();
    (&mut resource.check, stored)
}

struct Resolver {
    next_request: u32,
    end: u64,
    resources: BTreeMap<Vec<u8>, Resource>,
    requests: BTreeMap<u32, Vec<u8>>,
    checker: Checker,
}

static RESOLVER: Mutex<Resolver> = Mutex::new(Resolver {
    next_request: 1,
    end: 0,
    resources: BTreeMap::new(),
    requests: BTreeMap::new(),
    checker: Checker::new(),
});

impl Resolver {
    fn start(&mut self, ports: &mut impl ResolutionPorts, uri: &[u8]) -> Result<(), Errno> {
        // Requests are positive `i32`s, so a host can pass one through any
        // JavaScript integer path.
        let request = self.next_request;
        self.next_request = if request >= i32::MAX as u32 { 1 } else { request + 1 };
        let resource = self.resources.get_mut(uri).ok_or(Errno::EIO)?;
        let (size, reload) = (resource.size, resource.reload);
        resource.reload = false;
        resource.reloading = reload;
        resource.rewrite();
        resource.state = State::Resolving { request };
        self.requests.insert(request, owned(uri)?);
        if let Err(error) = ports.resolve(request, uri, size, reload) {
            self.requests.remove(&request);
            if let Some(resource) = self.resources.get_mut(uri) {
                resource.state = State::Failed(error);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Give `uri` its extent, if it has none: its whole declared size, at
    /// the end of the store. Reserving the declared size up front means an
    /// extent never moves, so resolutions can arrive interleaved and no data
    /// call copies earlier bytes. A retry or a refused result reuses it.
    fn reserve(&mut self, uri: &[u8], needed: u64) -> Result<u64, Errno> {
        let end = self.end;
        let resource = self.resources.get_mut(uri).ok_or(Errno::EIO)?;
        if needed > resource.size {
            return Err(Errno::EFBIG);
        }
        if resource.capacity < resource.size {
            resource.offset = end;
            resource.capacity = resource.size;
            self.end = end.checked_add(resource.size).ok_or(Errno::EFBIG)?;
        }
        Ok(resource.offset)
    }
}

/// Tell the checker what storage holds for `uri`, and wake the host when
/// that gave it work.
fn observe(ports: &mut impl ResolutionPorts, resolver: &mut Resolver, uri: &[u8]) -> Result<(), Errno> {
    let resource = resolver.resources.get(uri).ok_or(Errno::EIO)?;
    if resolver.checker.observe(uri, &resource.check, resource.stored())? {
        ports.wake(STEP_MORE);
    }
    Ok(())
}

fn read_exact(ports: &mut impl ResolutionPorts, mut offset: u64, mut dst: &mut [u8]) -> Result<(), Errno> {
    while !dst.is_empty() {
        let count = ports.store_read(offset, dst)?;
        if count == 0 || count > dst.len() {
            return Err(Errno::EIO);
        }
        dst = &mut dst[count..];
        offset += count as u64;
    }
    Ok(())
}

fn write_all(ports: &mut impl ResolutionPorts, mut offset: u64, mut src: &[u8]) -> Result<(), Errno> {
    while !src.is_empty() {
        let count = ports.store_write(offset, src)?;
        if count == 0 || count > src.len() {
            return Err(Errno::EIO);
        }
        src = &src[count..];
        offset += count as u64;
    }
    Ok(())
}

/// Read resolved bytes of `uri` at `offset`. The first read of a resource
/// starts its resolution; until it is complete and checked, reads fail with
/// `EAGAIN` and the caller parks. `size` is the length the image declared.
/// Returns 0 at the end of the resource.
pub fn read(ports: &mut impl ResolutionPorts, uri: &[u8], size: u64, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
    if uri.is_empty() || uri.len() > crate::sdef::MAX_URI_LEN as usize {
        return Err(Errno::EIO);
    }
    let mut resolver = RESOLVER.lock();
    if !resolver.resources.contains_key(uri) {
        if resolver.resources.len() >= MAX_RESOURCES {
            return Err(Errno::ENOMEM);
        }
        let owned = owned(uri)?;
        let check = resolver.checker.check();
        resolver.resources.insert(owned, Resource::new(size, check));
    }
    let resource = resolver.resources.get(uri).ok_or(Errno::EIO)?;
    let (base, arrival) = match &resource.state {
        State::Idle => None,
        State::Resolving { .. } => return Err(Errno::EAGAIN),
        State::Failed(error) => return Err(*error),
        State::Complete => match resource.checked() {
            None => return Err(Errno::EAGAIN),
            Some(Err(error)) => return Err(error),
            Some(Ok(arrival)) => Some((resource.offset, arrival)),
        },
    }
    .map_or_else(|| {
        resolver.start(ports, uri)?;
        Err(Errno::EAGAIN)
    }, Ok)?;
    drop(resolver);
    // A URI can be named by several files: each must declare its length.
    if arrival.length != size {
        return Err(Errno::EIO);
    }
    if offset >= arrival.length {
        return Ok(0);
    }
    let count = dst.len().min((arrival.length - offset) as usize);
    read_exact(ports, base + offset, &mut dst[..count])?;
    Ok(count)
}

/// What the stored, checked bytes of `uri` are, if the kernel holds them.
pub fn arrival(uri: &[u8]) -> Option<Arrival> {
    RESOLVER.lock().resources.get(uri)?.checked()?.ok()
}

/// Whether `uri`'s last resolution bypassed host caches, so that a result
/// refused now is the source's own answer rather than a stale cached copy.
/// A resource this module does not track has nothing to resolve again.
pub fn reloaded(uri: &[u8]) -> bool {
    RESOLVER.lock().resources.get(uri).is_none_or(|resource| resource.reloading)
}

/// `uri`'s bytes were refused: forget them, keep the extent for reuse, and
/// resolve again (bypassing host caches) on the next read. Returns the
/// resolution it stopped, if one was in flight.
pub fn forget(uri: &[u8]) -> Option<u32> {
    let mut resolver = RESOLVER.lock();
    let resource = resolver.resources.get_mut(uri)?;
    let cancelled = match resource.state {
        State::Resolving { request } => Some(request),
        _ => None,
    };
    resource.state = State::Idle;
    resource.reload = true;
    resource.rewrite();
    if let Some(request) = cancelled {
        resolver.requests.remove(&request);
    }
    cancelled
}

/// [`forget`], and tell the host: stop any resolution in flight and report
/// the refusal to the operator.
pub fn discard(ports: &mut impl ResolutionPorts, uri: &[u8]) {
    if let Some(request) = forget(uri) {
        ports.cancel(request);
    }
    ports.rejected(uri);
}

/// The next resolved bytes of `request`, in order. Fails when the
/// resolution would exceed the declared size or the store refuses them; the
/// host then stops this resolution, which has failed.
pub fn data(ports: &mut impl ResolutionPorts, request: u32, bytes: &[u8]) -> Result<(), Errno> {
    let mut guard = RESOLVER.lock();
    let resolver = &mut *guard;
    let uri = resolver.requests.get(&request).ok_or(Errno::ENOENT)?.clone();
    let resource = resolver.resources.get(&uri).ok_or(Errno::EIO)?;
    if !matches!(resource.state, State::Resolving { .. }) {
        return Err(Errno::ENOENT);
    }
    let stored = resource.stored;
    let result = stored.checked_add(bytes.len() as u64).ok_or(Errno::EFBIG).and_then(|needed| {
        let offset = resolver.reserve(&uri, needed)?;
        write_all(ports, offset + stored, bytes)?;
        resolver.resources.get_mut(&uri).ok_or(Errno::EIO)?.stored = needed;
        observe(ports, resolver, &uri)
    });
    if let Err(error) = result {
        resolver.requests.remove(&request);
        fail(ports, resolver, &uri, error);
    }
    result
}

/// `uri`'s resolution failed with `error`: drop its bytes and wake readers.
///
/// A result larger than the declared size is refused once, like a result
/// whose digest is wrong ([`discard`]): readers stay parked and the next
/// resolution bypasses host caches. WHY: a host cache can still hold an
/// earlier build of the resource under the same URI (a deployment that
/// serves unversioned URIs with a long cache lifetime does this), and its
/// length differs from what this image declares. If the resolution that
/// bypassed caches is too large as well, the source itself disagrees with
/// the image and the resource fails with `EFBIG`.
fn fail(ports: &mut impl ResolutionPorts, resolver: &mut Resolver, uri: &[u8], error: Errno) {
    if let Some(resource) = resolver.resources.get_mut(uri) {
        if error == Errno::EFBIG && !resource.reloading {
            resource.state = State::Idle;
            resource.reload = true;
        } else {
            resource.state = State::Failed(error);
        }
        resource.rewrite();
    }
    ports.wake(STEP_SETTLED);
}

/// The host restarts `request` from its first byte (a transient failure).
pub fn restart(request: u32) -> Result<(), Errno> {
    let mut resolver = RESOLVER.lock();
    let uri = resolver.requests.get(&request).ok_or(Errno::ENOENT)?.clone();
    let resource = resolver.resources.get_mut(&uri).ok_or(Errno::ENOENT)?;
    if !matches!(resource.state, State::Resolving { .. }) {
        return Err(Errno::ENOENT);
    }
    resource.rewrite();
    Ok(())
}

/// `request` ended: `status` 0 delivered every byte, a negated errno failed.
pub fn end(ports: &mut impl ResolutionPorts, request: u32, status: i32) -> Result<(), Errno> {
    let mut guard = RESOLVER.lock();
    let resolver = &mut *guard;
    let uri = resolver.requests.remove(&request).ok_or(Errno::ENOENT)?;
    let resource = resolver.resources.get_mut(&uri).ok_or(Errno::EIO)?;
    if !matches!(resource.state, State::Resolving { .. }) {
        return Err(Errno::ENOENT);
    }
    if status < 0 {
        fail(ports, resolver, &uri, Errno::from_u32(status.unsigned_abs()).unwrap_or(Errno::EIO));
        return Ok(());
    }
    resource.state = State::Complete;
    observe(ports, resolver, &uri).inspect_err(|&error| fail(ports, resolver, &uri, error))
}

/// One bounded step of background work: [`Checker::step`]. Returns
/// [`STEP_MORE`] while work remains and [`STEP_SETTLED`] when a resource's
/// check finished.
pub fn step(ports: &mut impl ResolutionPorts) -> i32 {
    let mut guard = RESOLVER.lock();
    let resolver = &mut *guard;
    let result = resolver.checker.step(&mut resolver.resources, check_parts, &mut |offset, dst| read_exact(ports, offset, dst));
    (if result.more { STEP_MORE } else { 0 }) | (if result.settled { STEP_SETTLED } else { 0 })
}

fn owned(uri: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut owned = Vec::new();
    owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
    owned.extend_from_slice(uri);
    Ok(owned)
}

/// Forget every resource, request and check. A kernel instance starts empty
/// and the host installs its store once, so only tests need this.
#[cfg(test)]
pub(crate) fn reset() {
    let mut resolver = RESOLVER.lock();
    resolver.resources.clear();
    resolver.requests.clear();
    resolver.end = 0;
    resolver.checker = Checker::new();
}

/// Record `bytes` as `uri`'s checked resolution without a store, for tests
/// whose fixture hosts serve bytes themselves.
#[cfg(test)]
pub(crate) fn record_for_test(uri: &[u8], bytes: &[u8]) {
    use sha2::{Digest, Sha256};
    record_digest_for_test(uri, Arrival { length: bytes.len() as u64, digest: Sha256::digest(bytes).into() });
}

#[cfg(test)]
pub(crate) fn record_digest_for_test(uri: &[u8], arrival: Arrival) {
    let mut resolver = RESOLVER.lock();
    let mut resource = Resource::new(arrival.length, resolver.checker.check());
    resource.stored = arrival.length;
    // Fixture hosts serve bytes themselves, from no cache: what they served
    // is the source's answer.
    resource.reloading = true;
    resource.state = State::Complete;
    resource.check.record_for_test(arrival);
    resolver.resources.insert(uri.to_vec(), resource);
}

/// Serializes this module's own tests with [`reset_for_test`], which other
/// modules' tests call while these may be running.
#[cfg(test)]
static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn reset_for_test() {
    let _serial = TEST_LOCK.lock();
    reset();
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use sha2::{Digest, Sha256};

    #[derive(Default)]
    struct FakeHost {
        store: Vec<u8>,
        resolves: Vec<(u32, Vec<u8>, u64, bool)>,
        cancels: Vec<u32>,
        rejections: usize,
        refuse: Option<Errno>,
        wakes: Vec<i32>,
        /// The largest single store read, which is what one step hashes.
        largest_read: usize,
    }

    impl ResolutionPorts for FakeHost {
        fn resolve(&mut self, request: u32, uri: &[u8], size: u64, reload: bool) -> Result<(), Errno> {
            if let Some(error) = self.refuse { return Err(error); }
            self.resolves.push((request, uri.to_vec(), size, reload));
            Ok(())
        }
        fn cancel(&mut self, request: u32) { self.cancels.push(request); }
        fn rejected(&mut self, _uri: &[u8]) { self.rejections += 1; }
        fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
            let start = offset as usize;
            let count = dst.len().min(self.store.len().saturating_sub(start));
            dst[..count].copy_from_slice(&self.store[start..start + count]);
            self.largest_read = self.largest_read.max(count);
            Ok(count)
        }
        fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
            let end = offset as usize + src.len();
            if self.store.len() < end { self.store.resize(end, 0); }
            self.store[offset as usize..end].copy_from_slice(src);
            Ok(src.len())
        }
        fn wake(&mut self, events: i32) { self.wakes.push(events); }
    }

    fn uri(name: &str) -> Vec<u8> {
        alloc::format!("test-resolved:{name}").into_bytes()
    }

    /// Run background steps until none remain; returns how many hashed.
    fn drain(host: &mut FakeHost) -> usize {
        let mut steps = 0;
        loop {
            let flags = step(host);
            steps += 1;
            if flags & STEP_MORE == 0 { return steps; }
        }
    }

    #[test]
    fn a_resolution_is_stored_checked_in_steps_and_then_read_without_hashing() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("steps");
        let bytes: Vec<u8> = (0..STEP_BYTES * 2 + 7).map(|i| (i % 251) as u8).collect();
        let size = bytes.len() as u64;
        let mut out = [0u8; 4];
        assert_eq!(read(&mut host, &name, size, 0, &mut out), Err(Errno::EAGAIN), "the first read starts resolution");
        assert_eq!(read(&mut host, &name, size, 0, &mut out), Err(Errno::EAGAIN), "and does not start another");
        assert_eq!(host.resolves.len(), 1);
        let request = host.resolves[0].0;
        // Pieces of any size the host delivers.
        data(&mut host, request, &bytes[..5]).unwrap();
        assert_eq!(host.wakes, [STEP_MORE], "stored bytes give checking work");
        data(&mut host, request, &bytes[5..]).unwrap();
        assert_eq!(host.wakes, [STEP_MORE], "and the host is woken once while it is pending");
        end(&mut host, request, 0).unwrap();
        assert_eq!(read(&mut host, &name, size, 0, &mut out), Err(Errno::EAGAIN), "not readable before it is checked");
        assert_eq!(drain(&mut host), 3, "one step per 64 KiB");
        assert_eq!(arrival(&name), Some(Arrival { length: size, digest: Sha256::digest(&bytes).into() }));
        assert_eq!(read(&mut host, &name, size, STEP_BYTES as u64, &mut out), Ok(4));
        assert_eq!(out, bytes[STEP_BYTES..STEP_BYTES + 4]);
        assert_eq!(read(&mut host, &name, size, size, &mut out), Ok(0));
        assert_eq!(read(&mut host, &name, size + 1, 0, &mut out), Err(Errno::EIO), "a different declared length");
        assert_eq!(step(&mut host), 0, "no work left");
    }

    #[test]
    fn one_giant_piece_is_still_checked_in_bounded_steps() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("giant");
        let bytes: Vec<u8> = (0..STEP_BYTES * 16 + 3).map(|i| (i % 253) as u8).collect();
        let size = bytes.len() as u64;
        assert_eq!(read(&mut host, &name, size, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        data(&mut host, request, &bytes).unwrap();
        end(&mut host, request, 0).unwrap();
        assert_eq!(drain(&mut host), 17);
        assert_eq!(host.largest_read, STEP_BYTES, "no step hashes more than its bound");
        assert_eq!(arrival(&name), Some(Arrival { length: size, digest: Sha256::digest(&bytes).into() }));
    }

    #[test]
    fn a_small_resource_is_checked_while_a_large_one_is_still_hashing() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        // The large resource is older, so it has every other step; the
        // small one gets the next in-order turn after it arrives.
        let (large, small) = (uri("a-large"), uri("b-small"));
        let large_bytes: Vec<u8> = (0..STEP_BYTES * 8).map(|i| (i % 241) as u8).collect();
        let small_bytes = b"small".to_vec();
        assert_eq!(read(&mut host, &large, large_bytes.len() as u64, 0, &mut [0]), Err(Errno::EAGAIN));
        assert_eq!(read(&mut host, &small, small_bytes.len() as u64, 0, &mut [0]), Err(Errno::EAGAIN));
        let (large_request, small_request) = (host.resolves[0].0, host.resolves[1].0);
        data(&mut host, large_request, &large_bytes).unwrap();
        end(&mut host, large_request, 0).unwrap();
        assert_eq!(step(&mut host), STEP_MORE);
        data(&mut host, small_request, &small_bytes).unwrap();
        end(&mut host, small_request, 0).unwrap();
        assert_eq!(step(&mut host), STEP_MORE, "the oldest's turn");
        assert_eq!(step(&mut host), STEP_MORE | STEP_SETTLED, "then the small resource's");
        assert!(arrival(&small).is_some() && arrival(&large).is_none());
        assert_eq!(drain(&mut host), 6);
        assert_eq!(arrival(&large), Some(Arrival { length: large_bytes.len() as u64, digest: Sha256::digest(&large_bytes).into() }));
    }

    #[test]
    fn a_stream_of_small_resources_cannot_hold_up_older_ones() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        // The older resources sort last, and the small ones arrive in
        // rising order, as a reader walking a tree in path order would
        // request them: a rotation by URI would serve each new one first.
        let (large, medium) = (uri("z-large"), uri("y-medium"));
        let large_bytes: Vec<u8> = (0..STEP_BYTES * 8).map(|i| (i % 239) as u8).collect();
        let medium_bytes: Vec<u8> = (0..STEP_BYTES * 2).map(|i| (i % 233) as u8).collect();
        let resolve_whole = |host: &mut FakeHost, name: &[u8], bytes: &[u8]| {
            assert_eq!(read(host, name, bytes.len() as u64, 0, &mut [0]), Err(Errno::EAGAIN));
            let request = host.resolves.last().unwrap().0;
            data(host, request, bytes).unwrap();
            end(host, request, 0).unwrap();
        };
        resolve_whole(&mut host, &large, &large_bytes);
        resolve_whole(&mut host, &medium, &medium_bytes);
        for index in 0..16 {
            resolve_whole(&mut host, &uri(&alloc::format!("a-{index:03}")), b"small");
            assert_ne!(step(&mut host) & STEP_MORE, 0, "new small resources keep arriving");
        }
        // The oldest had every other step; the next oldest had turns in
        // the rotation ahead of everything that arrived after it.
        assert_eq!(arrival(&large), Some(Arrival { length: large_bytes.len() as u64, digest: Sha256::digest(&large_bytes).into() }));
        assert_eq!(arrival(&medium), Some(Arrival { length: medium_bytes.len() as u64, digest: Sha256::digest(&medium_bytes).into() }));
        assert_eq!(drain(&mut host), 10, "the small resources are each checked in one step");
        assert!((0..16).all(|index| arrival(&uri(&alloc::format!("a-{index:03}"))).is_some()));
    }

    #[test]
    fn stored_bytes_are_checked_while_more_arrive() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("overlap");
        let bytes: Vec<u8> = (0..STEP_BYTES * 3).map(|i| (i % 249) as u8).collect();
        let size = bytes.len() as u64;
        assert_eq!(read(&mut host, &name, size, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        data(&mut host, request, &bytes[..STEP_BYTES * 2]).unwrap();
        assert_eq!(step(&mut host), STEP_MORE, "the first stored piece is hashed before the rest arrives");
        assert_eq!(step(&mut host), 0, "and checking idles once it has caught up");
        data(&mut host, request, &bytes[STEP_BYTES * 2..]).unwrap();
        assert_eq!(host.wakes, [STEP_MORE, STEP_MORE], "new stored bytes wake the host again");
        end(&mut host, request, 0).unwrap();
        assert_eq!(drain(&mut host), 1, "only the tail is left after the last byte");
        assert_eq!(arrival(&name), Some(Arrival { length: size, digest: Sha256::digest(&bytes).into() }));
    }

    #[test]
    fn a_retried_resolution_restarts_and_a_refused_one_resolves_again_with_reload() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("retry");
        let first: Vec<u8> = vec![b'x'; STEP_BYTES + 2];
        let size = first.len() as u64;
        assert_eq!(read(&mut host, &name, size, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        data(&mut host, request, &first).unwrap();
        assert_eq!(step(&mut host), STEP_MORE, "part of the first attempt is hashed");
        restart(request).unwrap();
        let second: Vec<u8> = vec![b'y'; STEP_BYTES + 2];
        data(&mut host, request, &second).unwrap();
        end(&mut host, request, 0).unwrap();
        drain(&mut host);
        assert_eq!(arrival(&name).unwrap().digest, <[u8; 32]>::from(Sha256::digest(&second)),
            "hashing of rewritten bytes starts over");
        discard(&mut host, &name);
        assert_eq!(host.rejections, 1);
        assert_eq!(arrival(&name), None);
        assert_eq!(read(&mut host, &name, size, 0, &mut [0]), Err(Errno::EAGAIN));
        let (again, _, _, reload) = host.resolves[1].clone();
        assert!(reload, "a refused result is resolved again bypassing caches");
        let third: Vec<u8> = vec![b'z'; STEP_BYTES + 2];
        data(&mut host, again, &third).unwrap();
        end(&mut host, again, 0).unwrap();
        drain(&mut host);
        let mut out = [0u8; 3];
        assert_eq!(read(&mut host, &name, size, 0, &mut out), Ok(3));
        assert_eq!(&out, b"zzz");
    }

    #[test]
    fn oversized_failed_and_unresolvable_resources_fail_and_stay_failed() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let (big, failed, refused) = (uri("big"), uri("failed"), uri("refused"));
        assert_eq!(read(&mut host, &big, 2, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        assert_eq!(data(&mut host, request, b"abc"), Err(Errno::EFBIG));
        assert_eq!(host.wakes, [STEP_SETTLED], "readers retry the refused resource");
        assert_eq!(read(&mut host, &big, 2, 0, &mut [0]), Err(Errno::EAGAIN));
        let (request, _, _, reload) = host.resolves[1].clone();
        assert!(reload, "an oversized result is resolved again bypassing caches");
        assert_eq!(data(&mut host, request, b"abc"), Err(Errno::EFBIG));
        assert_eq!(host.wakes, [STEP_SETTLED, STEP_SETTLED], "readers learn the resource failed");
        assert_eq!(read(&mut host, &big, 2, 0, &mut [0]), Err(Errno::EFBIG));
        assert_eq!(read(&mut host, &failed, 2, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[2].0;
        assert_eq!(end(&mut host, request, -(Errno::ETIMEDOUT as i32)), Ok(()));
        assert_eq!(host.wakes, [STEP_SETTLED; 3]);
        assert_eq!(read(&mut host, &failed, 2, 0, &mut [0]), Err(Errno::ETIMEDOUT), "a failure is retained");
        assert_eq!(host.resolves.len(), 3, "and does not start an unbounded new resolution");
        host.refuse = Some(Errno::EIO);
        assert_eq!(read(&mut host, &refused, 2, 0, &mut [0]), Err(Errno::EIO));
    }

    #[test]
    fn a_host_reported_oversize_is_resolved_again_once_bypassing_caches() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let (stale, wrong) = (uri("stale"), uri("wrong"));
        let efbig = -(Errno::EFBIG as i32);
        assert_eq!(read(&mut host, &stale, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let (request, _, _, reload) = host.resolves[0].clone();
        assert!(!reload);
        assert_eq!(end(&mut host, request, efbig), Ok(()), "a cached earlier build was too large");
        assert_eq!(read(&mut host, &stale, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let (request, _, _, reload) = host.resolves[1].clone();
        assert!(reload, "the next resolution bypasses host caches");
        data(&mut host, request, b"abc").unwrap();
        end(&mut host, request, 0).unwrap();
        drain(&mut host);
        let mut out = [0u8; 3];
        assert_eq!(read(&mut host, &stale, 3, 0, &mut out), Ok(3));
        assert_eq!(&out, b"abc");
        assert_eq!(read(&mut host, &wrong, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[2].0;
        assert_eq!(end(&mut host, request, efbig), Ok(()));
        assert_eq!(read(&mut host, &wrong, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[3].0;
        assert_eq!(end(&mut host, request, efbig), Ok(()), "the source itself is too large");
        assert_eq!(read(&mut host, &wrong, 3, 0, &mut [0]), Err(Errno::EFBIG));
        assert_eq!(host.resolves.len(), 4, "only one reload is attempted");
        assert_eq!(host.rejections, 0, "the host reported its own bound failure");
    }

    #[test]
    fn an_empty_resource_is_checked() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("empty");
        assert_eq!(read(&mut host, &name, 0, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        end(&mut host, request, 0).unwrap();
        assert_eq!(host.wakes, [STEP_MORE]);
        assert_eq!(step(&mut host), STEP_SETTLED);
        assert_eq!(arrival(&name), Some(Arrival { length: 0, digest: Sha256::digest(b"").into() }));
        assert_eq!(read(&mut host, &name, 0, 0, &mut [0]), Ok(0));
    }

    #[test]
    fn interleaved_resolutions_keep_fixed_extents_of_their_declared_size() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let (first, second) = (uri("first"), uri("second"));
        let size = 2 * STEP_BYTES as u64 + 13;
        assert_eq!(read(&mut host, &first, size, 0, &mut [0]), Err(Errno::EAGAIN));
        assert_eq!(read(&mut host, &second, 8, 0, &mut [0]), Err(Errno::EAGAIN));
        let (a, b) = (host.resolves[0].0, host.resolves[1].0);
        let head = vec![1u8; STEP_BYTES + 3];
        let tail = vec![2u8; STEP_BYTES + 10];
        data(&mut host, a, &head).unwrap();
        data(&mut host, b, b"1234").unwrap();
        data(&mut host, a, &tail).unwrap();
        data(&mut host, b, b"5678").unwrap();
        assert_eq!(host.store.len() as u64, size + 8, "each extent is its declared size; nothing moved");
        end(&mut host, a, 0).unwrap();
        end(&mut host, b, 0).unwrap();
        drain(&mut host);
        let mut out = [0u8; 8];
        assert_eq!(read(&mut host, &second, 8, 0, &mut out), Ok(8));
        assert_eq!(&out, b"12345678");
        let mut expected = head.clone();
        expected.extend_from_slice(&tail);
        assert_eq!(arrival(&first), Some(Arrival { length: size, digest: Sha256::digest(&expected).into() }));
        let mut back = vec![0u8; expected.len()];
        assert_eq!(read(&mut host, &first, size, 0, &mut back), Ok(expected.len()));
        assert_eq!(back, expected);
        // A refused resource resolves again into the same extent.
        discard(&mut host, &first);
        assert_eq!(read(&mut host, &first, size, 0, &mut [0]), Err(Errno::EAGAIN));
        let again = host.resolves[2].0;
        data(&mut host, again, &expected).unwrap();
        assert_eq!(host.store.len() as u64, size + 8, "the extent is reused");
    }
}
