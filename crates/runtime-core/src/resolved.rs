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
//! resolution ended ([`end`]). The kernel writes the pieces into a scratch
//! store the host provides as plain positioned storage, then checks the
//! whole resource in [`STEP_BYTES`] steps of background work ([`step`]),
//! which the host runs on the kernel Worker's task queue between other
//! work. A resource is readable only once checked, and a read then compares
//! the recorded digest with the one its image declared ([`arrival`]); no
//! read hashes anything. Hashing when a guest read the file used to hold the
//! shared kernel Worker, and with it every process and the audio relay, for
//! 150-412 ms per file.
//!
//! Each URI owns one extent of its declared size, reserved when its first
//! byte arrives and reused by a retried or refused resolution. Extents never
//! move, so resolutions may arrive interleaved and no call copies bytes
//! already stored.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use sha2::{Digest, Sha256};
use spin::Mutex;
use wasm_posix_shared::Errno;

/// The most bytes one background [`step`] hashes: a fraction of a
/// millisecond.
pub const STEP_BYTES: usize = 64 * 1024;

/// Most resources tracked at once, one per distinct URI.
const MAX_RESOURCES: usize = 64 * 1024;

/// [`step`] result: more background work is pending.
pub const STEP_MORE: i32 = 1;
/// [`step`] or [`end`] result: a resource became ready or failed, so
/// readers waiting on it should retry.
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
}

/// What a resolved, checked resource holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Arrival {
    pub length: u64,
    pub digest: [u8; 32],
}

enum State {
    /// Known, with no bytes: never resolved, or its bytes were refused.
    Idle,
    Resolving { request: u32, received: u64 },
    Checking { length: u64, hashed: u64, hasher: Sha256 },
    Ready(Arrival),
    Failed(Errno),
}

struct Resource {
    /// The bound the first request declared; a resolution may not exceed it.
    size: u64,
    offset: u64,
    capacity: u64,
    /// The next resolution must bypass host caches.
    reload: bool,
    state: State,
}

struct Resolver {
    next_request: u32,
    end: u64,
    resources: BTreeMap<Vec<u8>, Resource>,
    requests: BTreeMap<u32, Vec<u8>>,
}

static RESOLVER: Mutex<Resolver> = Mutex::new(Resolver {
    next_request: 1,
    end: 0,
    resources: BTreeMap::new(),
    requests: BTreeMap::new(),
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
        resource.state = State::Resolving { request, received: 0 };
        let mut owned = Vec::new();
        owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
        owned.extend_from_slice(uri);
        self.requests.insert(request, owned);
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
/// starts its resolution; until it is resolved and checked, reads fail with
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
        let mut owned = Vec::new();
        owned.try_reserve_exact(uri.len()).map_err(|_| Errno::ENOMEM)?;
        owned.extend_from_slice(uri);
        resolver.resources.insert(owned, Resource { size, offset: 0, capacity: 0, reload: false, state: State::Idle });
    }
    let resource = resolver.resources.get(uri).ok_or(Errno::EIO)?;
    let (base, arrival) = match &resource.state {
        State::Idle => None,
        State::Resolving { .. } | State::Checking { .. } => return Err(Errno::EAGAIN),
        State::Failed(error) => return Err(*error),
        State::Ready(arrival) => Some((resource.offset, *arrival)),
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

/// What the last checked resolution of `uri` delivered, if the kernel holds
/// its bytes.
pub fn arrival(uri: &[u8]) -> Option<Arrival> {
    match RESOLVER.lock().resources.get(uri)?.state {
        State::Ready(arrival) => Some(arrival),
        _ => None,
    }
}

/// `uri`'s bytes were refused: forget them, keep the extent for reuse, and
/// resolve again (bypassing host caches) on the next read. Returns the
/// resolution it stopped, if one was in flight.
pub fn forget(uri: &[u8]) -> Option<u32> {
    let mut resolver = RESOLVER.lock();
    let resource = resolver.resources.get_mut(uri)?;
    let cancelled = match resource.state {
        State::Resolving { request, .. } => Some(request),
        _ => None,
    };
    resource.state = State::Idle;
    resource.reload = true;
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
    let mut resolver = RESOLVER.lock();
    let uri = resolver.requests.get(&request).ok_or(Errno::ENOENT)?.clone();
    let resource = resolver.resources.get(&uri).ok_or(Errno::EIO)?;
    let State::Resolving { received, .. } = resource.state else { return Err(Errno::ENOENT) };
    let needed = received.checked_add(bytes.len() as u64).ok_or(Errno::EFBIG)?;
    let result = resolver.reserve(&uri, needed)
        .and_then(|offset| write_all(ports, offset + received, bytes));
    match result {
        Ok(()) => {
            if let Some(Resource { state: State::Resolving { received, .. }, .. }) = resolver.resources.get_mut(&uri) {
                *received = needed;
            }
            Ok(())
        }
        Err(error) => {
            resolver.requests.remove(&request);
            if let Some(resource) = resolver.resources.get_mut(&uri) {
                resource.state = State::Failed(error);
            }
            Err(error)
        }
    }
}

/// The host restarts `request` from its first byte (a transient failure).
pub fn restart(request: u32) -> Result<(), Errno> {
    let mut resolver = RESOLVER.lock();
    let uri = resolver.requests.get(&request).ok_or(Errno::ENOENT)?.clone();
    match resolver.resources.get_mut(&uri).map(|resource| &mut resource.state) {
        Some(State::Resolving { received, .. }) => { *received = 0; Ok(()) }
        _ => Err(Errno::ENOENT),
    }
}

/// `request` ended: `status` 0 delivered every byte, a negated errno failed.
/// Returns [`STEP_MORE`] when checking is queued, [`STEP_SETTLED`] when the
/// resource failed.
pub fn end(request: u32, status: i32) -> Result<i32, Errno> {
    let mut resolver = RESOLVER.lock();
    let uri = resolver.requests.remove(&request).ok_or(Errno::ENOENT)?;
    let resource = resolver.resources.get_mut(&uri).ok_or(Errno::EIO)?;
    let State::Resolving { received, .. } = resource.state else { return Err(Errno::ENOENT) };
    if status < 0 {
        resource.state = State::Failed(Errno::from_u32(status.unsigned_abs()).unwrap_or(Errno::EIO));
        return Ok(STEP_SETTLED);
    }
    resource.state = State::Checking { length: received, hashed: 0, hasher: Sha256::new() };
    Ok(STEP_MORE)
}

/// One bounded step of background work: hash at most [`STEP_BYTES`] of a
/// resolved resource. Returns [`STEP_MORE`] while work remains and
/// [`STEP_SETTLED`] when a resource became ready.
pub fn step(ports: &mut impl ResolutionPorts) -> i32 {
    let mut resolver = RESOLVER.lock();
    let Some((uri, base, length, hashed)) = resolver.resources.iter().find_map(|(uri, resource)| match &resource.state {
        State::Checking { length, hashed, .. } => Some((uri.clone(), resource.offset, *length, *hashed)),
        _ => None,
    }) else {
        return 0;
    };
    let count = (length - hashed).min(STEP_BYTES as u64) as usize;
    let mut piece = Vec::new();
    let mut settled = 0;
    let read = piece.try_reserve_exact(count).map_err(|_| Errno::ENOMEM).and_then(|()| {
        piece.resize(count, 0);
        read_exact(ports, base + hashed, &mut piece)
    });
    let resource = resolver.resources.get_mut(&uri).expect("found above");
    match (read, &mut resource.state) {
        (Ok(()), State::Checking { hashed, hasher, .. }) => {
            hasher.update(&piece);
            *hashed += count as u64;
            if *hashed == length {
                let State::Checking { hasher, .. } = core::mem::replace(&mut resource.state, State::Idle) else { unreachable!() };
                resource.state = State::Ready(Arrival { length, digest: hasher.finalize().into() });
                settled = STEP_SETTLED;
            }
        }
        (Err(error), state) => {
            *state = State::Failed(error);
            settled = STEP_SETTLED;
        }
        _ => {}
    }
    let more = resolver.resources.values().any(|resource| matches!(resource.state, State::Checking { .. }));
    settled | if more { STEP_MORE } else { 0 }
}

/// Forget every resource and request. A kernel instance starts empty and the
/// host installs its store once, so only tests need this.
#[cfg(test)]
pub(crate) fn reset() {
    let mut resolver = RESOLVER.lock();
    resolver.resources.clear();
    resolver.requests.clear();
    resolver.end = 0;
}

/// Record `bytes` as `uri`'s checked resolution without a store, for tests
/// whose fixture hosts serve bytes themselves.
#[cfg(test)]
pub(crate) fn record_for_test(uri: &[u8], bytes: &[u8]) {
    record_digest_for_test(uri, Arrival { length: bytes.len() as u64, digest: Sha256::digest(bytes).into() });
}

#[cfg(test)]
pub(crate) fn record_digest_for_test(uri: &[u8], arrival: Arrival) {
    RESOLVER.lock().resources.insert(uri.to_vec(), Resource {
        size: arrival.length, offset: 0, capacity: 0, reload: false, state: State::Ready(arrival),
    });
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

    #[derive(Default)]
    struct FakeHost {
        store: Vec<u8>,
        resolves: Vec<(u32, Vec<u8>, u64, bool)>,
        cancels: Vec<u32>,
        rejections: usize,
        refuse: Option<Errno>,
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
            Ok(count)
        }
        fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
            let end = offset as usize + src.len();
            if self.store.len() < end { self.store.resize(end, 0); }
            self.store[offset as usize..end].copy_from_slice(src);
            Ok(src.len())
        }
    }

    fn uri(name: &str) -> Vec<u8> {
        alloc::format!("test-resolved:{name}").into_bytes()
    }

    /// Run background steps until none remain; returns how many ran.
    fn drain(host: &mut FakeHost) -> usize {
        let mut steps = 0;
        while step(host) & STEP_MORE != 0 { steps += 1; }
        steps + 1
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
        data(&mut host, request, &bytes[5..]).unwrap();
        assert_eq!(end(request, 0), Ok(STEP_MORE));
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
    fn a_retried_resolution_restarts_and_a_refused_one_resolves_again_with_reload() {
        let _serial = TEST_LOCK.lock();
        reset();
        let mut host = FakeHost::default();
        let name = uri("retry");
        assert_eq!(read(&mut host, &name, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[0].0;
        data(&mut host, request, b"xy").unwrap();
        restart(request).unwrap();
        data(&mut host, request, b"abc").unwrap();
        end(request, 0).unwrap();
        drain(&mut host);
        assert_eq!(arrival(&name).unwrap().digest, <[u8; 32]>::from(Sha256::digest(b"abc")));
        discard(&mut host, &name);
        assert_eq!(host.rejections, 1);
        assert_eq!(arrival(&name), None);
        assert_eq!(read(&mut host, &name, 3, 0, &mut [0]), Err(Errno::EAGAIN));
        let (again, _, _, reload) = host.resolves[1].clone();
        assert!(reload, "a refused result is resolved again bypassing caches");
        data(&mut host, again, b"abd").unwrap();
        end(again, 0).unwrap();
        drain(&mut host);
        let mut out = [0u8; 3];
        assert_eq!(read(&mut host, &name, 3, 0, &mut out), Ok(3));
        assert_eq!(&out, b"abd");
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
        assert_eq!(read(&mut host, &big, 2, 0, &mut [0]), Err(Errno::EFBIG));
        assert_eq!(read(&mut host, &failed, 2, 0, &mut [0]), Err(Errno::EAGAIN));
        let request = host.resolves[1].0;
        assert_eq!(end(request, -(Errno::ETIMEDOUT as i32)), Ok(STEP_SETTLED));
        assert_eq!(read(&mut host, &failed, 2, 0, &mut [0]), Err(Errno::ETIMEDOUT), "a failure is retained");
        assert_eq!(host.resolves.len(), 2, "and does not start an unbounded new resolution");
        host.refuse = Some(Errno::EIO);
        assert_eq!(read(&mut host, &refused, 2, 0, &mut [0]), Err(Errno::EIO));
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
        end(a, 0).unwrap();
        end(b, 0).unwrap();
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
