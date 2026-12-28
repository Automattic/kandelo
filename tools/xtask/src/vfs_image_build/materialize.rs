//! `vfs-image build --base <disk> --materialize-lazy <mirror>`: make every
//! deferred file the base image inherits resident, so the composed image
//! needs no lazy fetch at run time.
//!
//! Each deferred resource is read through runtime-core exactly as a guest
//! read fetches it: the image's own address (`kandelo-lazy:programs/...`)
//! names a member of a program mirror (the published program view,
//! `local-binaries/source-only-v1`, or a deployment's `programs/` tree), and
//! runtime-core checks the size and SHA-256 the image recorded before the
//! bytes become the inode's contents. The bytes then land in the same inode,
//! so its number, owner, mode and links stay. A resource the image gave no
//! SHA-256 is refused: the mirror is only a transport, and the image's digest
//! is what makes its bytes the image's.

use super::lazy_state::LazyState;
use runtime_core::resolved::{self, ResolutionPorts};
use runtime_core::rootfs::{self, ByteReq};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use wasm_posix_shared::{Errno, mode};

/// How many unresolvable addresses or remaining deferred paths an error names.
const SAMPLE: usize = 10;

/// The mirror member an image-owned lazy address names: the same grammar the
/// hosts resolve (`host/src/vfs/vfs-asset-group-reference.ts`), where a
/// member without an architecture directory is a wasm32 member.
pub(super) fn mirror_path(mirror: &Path, uri: &[u8]) -> Result<PathBuf, String> {
    let text = std::str::from_utf8(uri).map_err(|_| "lazy address is not UTF-8".to_owned())?;
    let member = ["kandelo-lazy:programs/", "binaries/programs/"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix))
        .ok_or_else(|| format!("{text:?} is not an image-owned kandelo-lazy:programs/ address"))?;
    if member.contains(['%', '?', '#'])
        || super::artifact::portable(Path::new(member)).is_err()
        || matches!(member, "wasm32" | "wasm64")
    {
        return Err(format!(
            "{text:?} does not name a portable program mirror member"
        ));
    }
    let member = match member.split_once('/') {
        Some(("wasm32" | "wasm64", _)) => member.to_owned(),
        _ => format!("wasm32/{member}"),
    };
    Ok(mirror.join("programs").join(member))
}

fn digest_declared(digest: &[u8]) -> bool {
    digest.len() == runtime_core::sdef::DIGEST_LEN && digest != runtime_core::sdef::DIGEST_NONE
}

/// Check every address before reading anything, so a stale or incomplete
/// mirror is reported in full instead of as the first read's `EIO`.
fn check_sources(lazy: &LazyState, mirror: &Path) -> Result<(), String> {
    let mut resources = Vec::new();
    for (path, _, size, archive, uri, digest) in lazy.files() {
        if archive == 0 {
            let path = String::from_utf8_lossy(path);
            if !digest_declared(digest) {
                return Err(format!("deferred file {path} declares no SHA-256"));
            }
            resources.push((uri, size, path.into_owned()));
        }
    }
    for (id, bytes, uri, digest) in lazy.archives() {
        if !digest_declared(digest) {
            return Err(format!("deferred archive {id} declares no SHA-256"));
        }
        resources.push((uri, bytes, format!("archive {id}")));
    }
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();
    for (uri, size, owner) in resources {
        if !seen.insert((uri, size)) {
            continue;
        }
        let problem = match mirror_path(mirror, uri) {
            Err(error) => Some(format!("{owner}: {error}")),
            Ok(source) => match fs::metadata(&source) {
                Ok(meta) if meta.is_file() && meta.len() == size => None,
                Ok(meta) if meta.is_file() => Some(format!(
                    "{owner}: {} has {} bytes; the image declares {size}",
                    source.display(),
                    meta.len()
                )),
                Ok(_) => Some(format!(
                    "{owner}: {} is not a regular file",
                    source.display()
                )),
                Err(error) => Some(format!("{owner}: {}: {error}", source.display())),
            },
        };
        problems.extend(problem);
    }
    if problems.is_empty() {
        return Ok(());
    }
    let count = problems.len();
    problems.truncate(SAMPLE);
    Err(format!(
        "{count} lazy resources are not in the program mirror {}:\n{}",
        mirror.display(),
        problems.join("\n")
    ))
}

/// The host side of deferred resources, as the Node and browser hosts are:
/// it resolves an address into the mirror member's bytes and keeps the
/// kernel's scratch store. Runtime-core stores each resolution, hashes it
/// and compares the digest with the image's before any read may use it
/// (`runtime_core::resolved`).
struct Transport<'a> {
    mirror: &'a Path,
    store: &'static fs::File,
    pending: Vec<(u32, Vec<u8>)>,
    refused: BTreeSet<String>,
    /// The kernel's clock. A mirror needs no pause before it is asked again,
    /// so time passes only when the kernel waits for it.
    now_ms: u64,
    alarm_ms: Option<u64>,
}

/// One scratch store per process. The kernel's resolver is process-wide and
/// keeps each checked resource's extent in it, so every composition in this
/// process must see the same store.
fn store() -> Result<&'static fs::File, String> {
    static STORE: std::sync::OnceLock<Result<fs::File, String>> = std::sync::OnceLock::new();
    STORE
        .get_or_init(|| {
            tempfile::tempfile().map_err(|error| format!("create lazy resource store: {error}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

impl Transport<'_> {
    fn bytes(&mut self, request: ByteReq, out: &mut [u8]) -> Result<usize, Errno> {
        match request {
            ByteReq::Image { .. } => Err(Errno::EIO),
            ByteReq::Deferred { uri, offset, size } => {
                resolved::read(self, &uri, size, offset, out)
            }
            ByteReq::DiscardDeferred { uri } => {
                resolved::discard(self, &uri);
                Ok(0)
            }
        }
    }

    /// Deliver every requested resolution from the mirror, then run the
    /// kernel's checks until none is left. If nothing is requested yet, let the
    /// time pass that the kernel waits for. False when nothing is requested
    /// then, either.
    fn deliver(&mut self) -> bool {
        if self.pending.is_empty() {
            let Some(ms) = self.alarm_ms.take() else {
                return false;
            };
            self.now_ms += ms;
            resolved::step(self);
            return !self.pending.is_empty();
        }
        for (request, uri) in std::mem::take(&mut self.pending) {
            let file = mirror_path(self.mirror, &uri)
                .ok()
                .and_then(|path| fs::File::open(path).ok());
            let Some(mut file) = file else {
                let _ = resolved::end(self, request, -(Errno::EIO as i32), None);
                continue;
            };
            let mut chunk = vec![0; 1 << 20];
            let status = loop {
                match file.read(&mut chunk) {
                    Ok(0) => break Some(0),
                    // The kernel refused the bytes and stopped this resolution.
                    Ok(count) => {
                        if resolved::data(self, request, &chunk[..count]).is_err() {
                            break None;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break Some(-(Errno::EIO as i32)),
                }
            };
            if let Some(status) = status {
                let _ = resolved::end(self, request, status, None);
            }
        }
        while resolved::step(self) & resolved::STEP_MORE != 0 {}
        true
    }

    /// Read `path` whole through the kernel, delivering what it waits for.
    fn read_whole(&mut self, path: &[u8], size: u64) -> Result<Vec<u8>, Errno> {
        let mut bytes = vec![0; usize::try_from(size).map_err(|_| Errno::EFBIG)?];
        let handle = rootfs::open(path, 0, 0, 0, 0)?;
        // An earlier composition in this process may have had wrong bytes for
        // it, from another mirror or before the mirror was repaired.
        rootfs::renew_download(handle);
        let mut filled = 0;
        let result = loop {
            if filled == bytes.len() {
                break Ok(());
            }
            let read = rootfs::read(
                handle,
                filled as i64,
                &mut bytes[filled..],
                |request, out| self.bytes(request, out),
            );
            match read {
                Ok(0) => break Err(Errno::EIO),
                Ok(count) => filled += count,
                Err(Errno::EAGAIN) if self.deliver() => {}
                Err(error) => break Err(error),
            }
        };
        rootfs::release_handle(handle);
        result.map(|()| bytes)
    }
}

impl ResolutionPorts for Transport<'_> {
    fn resolve(
        &mut self,
        request: u32,
        uri: &[u8],
        _size: u64,
        _reload: bool,
    ) -> Result<u32, Errno> {
        // The mirror has no cache to bypass; a reload reads it again.
        self.pending.push((request, uri.to_vec()));
        Ok(0)
    }
    fn cancel(&mut self, request: u32) {
        self.pending.retain(|(pending, _)| *pending != request);
    }
    fn failed(&mut self, uri: &[u8], error: Option<Errno>) {
        if error.is_none() {
            self.refused
                .insert(String::from_utf8_lossy(uri).into_owned());
        }
    }
    fn store_read(&mut self, offset: u64, dst: &mut [u8]) -> Result<usize, Errno> {
        self.store
            .read_exact_at(dst, offset)
            .map_err(|_| Errno::EIO)?;
        Ok(dst.len())
    }
    fn store_write(&mut self, offset: u64, src: &[u8]) -> Result<usize, Errno> {
        self.store
            .write_all_at(src, offset)
            .map_err(|_| Errno::ENOSPC)?;
        Ok(src.len())
    }
    fn wake(&mut self, _events: i32) {}
    fn now_ms(&mut self) -> u64 {
        self.now_ms
    }
    fn alarm(&mut self, ms: u64) {
        self.alarm_ms = Some(ms);
    }
}

/// Make every deferred file of the loaded base resident in its own inode.
/// Returns the number of inodes and bytes made resident.
pub(super) fn run(mirror: &Path) -> Result<(usize, u64), String> {
    let lazy = LazyState::capture()?;
    check_sources(&lazy, mirror)?;
    let mut transport = Transport {
        mirror,
        store: store()?,
        pending: Vec::new(),
        refused: BTreeSet::new(),
        now_ms: 0,
        alarm_ms: None,
    };
    let mut done = BTreeSet::new();
    let mut bytes_written = 0;
    for (path, _, size, _, _, _) in lazy.files() {
        let label = String::from_utf8_lossy(path);
        let error = |error| format!("materialize {label}: {error:?}");
        let before = rootfs::lstat(path).map_err(error)?;
        if before.st_mode & mode::S_IFMT != mode::S_IFREG || before.st_size != size {
            return Err(format!(
                "materialize {label}: not a deferred regular file of {size} bytes"
            ));
        }
        // Another name of an inode already made resident.
        if !done.insert(before.st_ino) {
            continue;
        }
        let bytes = transport.read_whole(path, size).map_err(|cause| {
            let refused: Vec<_> = transport.refused.iter().cloned().collect();
            if refused.is_empty() {
                error(cause)
            } else {
                format!(
                    "materialize {label}: {cause:?}; the mirror's bytes for {} do not match the image's size and SHA-256",
                    refused.join(", ")
                )
            }
        })?;
        let permissions = before.st_mode & 0o7777;
        if rootfs::lazy_info(path).map_err(error)?.0 {
            let written =
                rootfs::write_file_at(path, 0, &bytes, permissions, true, |_, _| Err(Errno::EIO))
                    .map_err(error)?;
            if written != bytes.len() {
                return Err(format!("materialize {label}: short write"));
            }
        }
        let after = rootfs::lstat(path).map_err(error)?;
        let identity = |stat: &wasm_posix_shared::WasmStat| {
            (
                stat.st_ino,
                stat.st_nlink,
                stat.st_mode,
                stat.st_uid,
                stat.st_gid,
                stat.st_size,
            )
        };
        if rootfs::lazy_info(path).map_err(error)?.0 || identity(&after) != identity(&before) {
            return Err(format!(
                "materialize {label} changed it or left it deferred: {:?} became {:?}",
                identity(&before),
                identity(&after)
            ));
        }
        bytes_written += size;
    }
    let left: Vec<String> = LazyState::capture()?
        .files()
        .map(|(path, ..)| String::from_utf8_lossy(path).into_owned())
        .collect();
    if !left.is_empty() {
        return Err(format!(
            "{} deferred files remain after materialization: {}",
            left.len(),
            left.iter()
                .take(SAMPLE)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((done.len(), bytes_written))
}

/// Refuse an exported image, loaded for composition, that still defers any
/// file or archive.
pub(super) fn check_resident() -> Result<(), String> {
    let lazy = LazyState::capture()?;
    if lazy.is_empty() {
        return Ok(());
    }
    let files: Vec<String> = lazy
        .files()
        .take(SAMPLE)
        .map(|(path, ..)| String::from_utf8_lossy(path).into_owned())
        .collect();
    Err(format!(
        "--materialize-lazy output still defers {} files and {} archives: {}",
        lazy.files().count(),
        lazy.archives().count(),
        files.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_image_owned_addresses_to_mirror_members() {
        let mirror = Path::new("/mirror");
        let path = |uri: &str| mirror_path(mirror, uri.as_bytes());
        assert_eq!(
            path("kandelo-lazy:programs/wasm32/git/git.wasm").unwrap(),
            Path::new("/mirror/programs/wasm32/git/git.wasm")
        );
        assert_eq!(
            path("binaries/programs/wasm64/php.zip").unwrap(),
            Path::new("/mirror/programs/wasm64/php.zip")
        );
        assert_eq!(
            path("kandelo-lazy:programs/vim.zip").unwrap(),
            Path::new("/mirror/programs/wasm32/vim.zip")
        );
        for refused in [
            "kandelo-lazy:game.zip",
            "https://example.com/programs/x.wasm",
            "kandelo-lazy:programs/../kernel.wasm",
            "kandelo-lazy:programs/wasm32//x.wasm",
            "kandelo-lazy:programs/x%2Fy.wasm",
            "kandelo-lazy:programs/wasm32",
        ] {
            assert!(path(refused).is_err(), "{refused}");
        }
    }
}
