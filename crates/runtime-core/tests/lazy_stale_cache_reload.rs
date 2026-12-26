//! A lazy file whose host cache holds an earlier build must still read as
//! the build its image declares.
//!
//! WHY: a deployment can serve lazy files from unversioned URLs with a long
//! cache lifetime. After a redeploy, a returning browser answers a lazy
//! fetch from its HTTP cache with the previous build. That response is
//! larger than the image declares, or its digest is wrong. The kernel
//! refuses it and must resolve the resource once more bypassing host caches
//! (`reload`), with the reader waiting, instead of failing the read. When
//! the uncached source is wrong as well, the read fails and nothing loops.

use runtime_core::resolved::{self, ResolutionPorts, STEP_MORE};
use runtime_core::rootfs::{self, ByteReq};
use sha2::{Digest, Sha256};
use wasm_posix_shared::Errno;

/// A host whose cache answers a resolution that does not ask to reload.
struct Host {
    /// uri → (what the cache holds, what the source serves)
    resources: Vec<(&'static [u8], Vec<u8>, Vec<u8>)>,
    pending: Vec<(u32, Vec<u8>, bool)>,
    resolutions: Vec<bool>,
    rejections: usize,
    store: Vec<u8>,
}

impl Host {
    fn new() -> Self {
        Host {
            resources: Vec::new(),
            pending: Vec::new(),
            resolutions: Vec::new(),
            rejections: 0,
            store: vec![0; 1024 * 1024],
        }
    }

    fn serve(&mut self, uri: &'static [u8], cached: &[u8], source: &[u8]) {
        self.resources.push((uri, cached.to_vec(), source.to_vec()));
    }

    fn read(&mut self, request: ByteReq, buffer: &mut [u8]) -> Result<usize, Errno> {
        match request {
            ByteReq::Deferred { uri, offset, size } => {
                resolved::read(self, &uri, size, offset, buffer)
            }
            ByteReq::DiscardDeferred { uri } => {
                resolved::discard(self, &uri);
                Ok(0)
            }
            _ => Err(Errno::EIO),
        }
    }

    /// Deliver every requested resolution as a host does: stop at the first
    /// piece the kernel refuses, otherwise end it. False when nothing was
    /// requested.
    fn deliver(&mut self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        for (request, uri, reload) in core::mem::take(&mut self.pending) {
            let (_, cached, source) = self
                .resources
                .iter()
                .find(|(name, ..)| *name == uri.as_slice())
                .expect("a registered resource");
            let bytes = if reload {
                source.clone()
            } else {
                cached.clone()
            };
            if bytes
                .chunks(16)
                .all(|piece| resolved::data(self, request, piece).is_ok())
            {
                resolved::end(self, request, 0, None).unwrap();
            }
        }
        while resolved::step(self) & STEP_MORE != 0 {}
        true
    }
}

impl ResolutionPorts for Host {
    fn resolve(&mut self, request: u32, uri: &[u8], _size: u64, reload: bool) -> Result<u32, Errno> {
        self.pending.push((request, uri.to_vec(), reload));
        self.resolutions.push(reload);
        Ok(0)
    }
    fn cancel(&mut self, request: u32) {
        self.pending.retain(|(pending, ..)| *pending != request);
    }
    fn failed(&mut self, _uri: &[u8], error: Option<Errno>) {
        self.rejections += usize::from(error.is_none());
    }
    fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        dst.copy_from_slice(self.store.get(start..start + dst.len()).ok_or(Errno::EIO)?);
        Ok(dst.len())
    }
    fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        self.store
            .get_mut(start..start + src.len())
            .ok_or(Errno::ENOSPC)?
            .copy_from_slice(src);
        Ok(src.len())
    }
    fn wake(&mut self, _events: i32) {}
    // Every resolution ends before the next step: no time passes.
    fn now_ms(&mut self) -> u64 {
        0
    }
    fn alarm(&mut self, _ms: u64) {}
}

fn le16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn le32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

const MEMBER: &[u8] = b"program.wasm";

/// A one-member STORE ZIP. The reader checks no CRC, so the field stays zero.
fn zip(member: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    le32(&mut out, 0x0403_4b50);
    for value in [20, 0, 0, 0, 0] {
        le16(&mut out, value);
    }
    for value in [0, member.len() as u32, member.len() as u32] {
        le32(&mut out, value);
    }
    le16(&mut out, MEMBER.len() as u16);
    le16(&mut out, 0);
    out.extend_from_slice(MEMBER);
    out.extend_from_slice(member);
    let directory = out.len() as u32;
    le32(&mut out, 0x0201_4b50);
    for value in [20, 20, 0, 0, 0, 0] {
        le16(&mut out, value);
    }
    for value in [0, member.len() as u32, member.len() as u32] {
        le32(&mut out, value);
    }
    for value in [MEMBER.len() as u16, 0, 0, 0, 0] {
        le16(&mut out, value);
    }
    le32(&mut out, 0o100755 << 16);
    le32(&mut out, 0);
    out.extend_from_slice(MEMBER);
    let directory_len = out.len() as u32 - directory;
    le32(&mut out, 0x0605_4b50);
    for value in [0, 0, 1, 1] {
        le16(&mut out, value);
    }
    le32(&mut out, directory_len);
    le32(&mut out, directory);
    le16(&mut out, 0);
    out
}

/// A fresh `/` holding `/file`: the member of the archive at `uri`, or (with
/// no archive) a standalone deferred file at `uri`. Digests are declared.
fn image(uri: &[u8], archive: Option<&[u8]>, member: &[u8]) {
    rootfs::reset();
    rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
    let digest = Sha256::digest(member).to_vec();
    match archive {
        Some(archive) => {
            rootfs::declare_archive(1, archive.len() as u64).unwrap();
            rootfs::set_archive_source(1, uri, &Sha256::digest(archive)).unwrap();
            rootfs::insert_lazy_file(
                b"/file",
                1,
                MEMBER,
                member.len() as u64,
                0o755,
                0,
                0,
                2,
                b"",
                &digest,
                b"",
            )
            .unwrap();
        }
        None => {
            rootfs::insert_base_file(b"/file", 7, member.len() as u64, 0o755, 0, 0, 2).unwrap();
            rootfs::set_deferred_source(b"/file", uri, &digest).unwrap();
        }
    }
}

/// Read `/file` whole, delivering resolutions while the read waits.
fn read(host: &mut Host) -> Result<Vec<u8>, Errno> {
    let mut window = vec![0u8; 4096];
    let handle = rootfs::open(b"/file", 0, 0, 0, 0).unwrap();
    let result = loop {
        let mut source = |request: ByteReq, buffer: &mut [u8]| host.read(request, buffer);
        let result = rootfs::read(handle, 0, &mut window, &mut source);
        if result != Err(Errno::EAGAIN) {
            break result;
        }
        assert!(host.deliver(), "EAGAIN with no resolution requested");
    };
    rootfs::release_handle(handle);
    result.map(|count| window[..count].to_vec())
}

#[test]
fn a_stale_cached_build_is_resolved_again_bypassing_caches() {
    let current: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
    let same_size: Vec<u8> = current.iter().map(|byte| byte ^ 0x5a).collect();
    let larger: Vec<u8> = (0..1500u32).map(|i| (i * 3) as u8).collect();

    // The cached earlier build is larger than the image declares.
    let mut host = Host::new();
    host.serve(b"test:larger", &larger, &current);
    image(b"test:larger", None, &current);
    assert_eq!(read(&mut host).as_deref(), Ok(&current[..]));
    assert_eq!(
        host.resolutions,
        [false, true],
        "one resolution bypasses caches"
    );

    // The cached earlier build has the declared size but not its digest.
    let mut host = Host::new();
    host.serve(b"test:same-size", &same_size, &current);
    image(b"test:same-size", None, &current);
    assert_eq!(read(&mut host).as_deref(), Ok(&current[..]));
    assert_eq!(host.resolutions, [false, true]);
    assert_eq!(
        host.rejections, 1,
        "the refusal stays visible to the operator"
    );

    // A lazy archive whose cached earlier build differs.
    let archive = zip(&current);
    let mut host = Host::new();
    host.serve(b"test:archive", &zip(&same_size), &archive);
    image(b"test:archive", Some(&archive), &current);
    assert_eq!(read(&mut host).as_deref(), Ok(&current[..]));
    assert_eq!(host.resolutions, [false, true]);

    // The source itself disagrees with the image: the read fails once both
    // answers are refused, and nothing resolves again on its own.
    let mut host = Host::new();
    host.serve(b"test:wrong", &same_size, &same_size);
    image(b"test:wrong", None, &current);
    assert_eq!(read(&mut host), Err(Errno::EIO));
    assert_eq!(host.resolutions, [false, true]);
    let mut host = Host::new();
    host.serve(b"test:too-large", &larger, &larger);
    image(b"test:too-large", None, &current);
    assert_eq!(read(&mut host), Err(Errno::EFBIG));
    assert_eq!(host.resolutions, [false, true]);

    rootfs::reset();
}
