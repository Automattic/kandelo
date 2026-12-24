//! Canonical description of a VFS image, and a diff between two of them.
//!
//! `xtask vfs-image describe|diff|roundtrip`, and the drill-down
//! `xtask check-determinism` uses when a VFS image package differs between two
//! builds.
//!
//! # Why decode rather than compare bytes
//!
//! Two images can differ in their container bytes while holding the same
//! filesystem: deferred-file metadata may be carried in the body's SDEF section
//! or in the trailing KLZY section, and the order a writer lays blocks out in
//! is not part of what a guest observes. A byte comparison says "different"
//! without saying where; a decoded comparison says which path, mode, owner or
//! content moved, which is what a reader diagnosing a non-reproducible build
//! needs.
//!
//! It reads an image the way the kernel does -- through
//! `runtime_core::kandelo_image_fs` -- rather than reimplementing the format,
//! so the description cannot disagree with what the kernel would mount.
//!
//! # What "the same thing" means, concretely
//!
//! The description does not depend on how a format stores something. Deferred
//! files are normalised to `(path, real size, payload digest)`, and a directory
//! has no size.
//!
//! Hardlinks are reported as inode groups rather than per-path, so that two
//! images agree only when the same set of paths shares the same inode -- a
//! per-path report would call a broken hardlink graph equal.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;
use sha2::{Digest, Sha256};

use runtime_core::{image_reader::ImageReader, kandelo_image_fs, kifs_v3::ROOT_INODE};
use wasm_posix_shared::Errno;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

#[derive(Serialize)]
pub struct ImageDescription {
    pub container: Container,
    /// Every path in the image, sorted, with its POSIX metadata.
    pub entries: Vec<Entry>,
    /// Inode -> the sorted paths sharing it, for inodes with more than one.
    pub hardlink_groups: BTreeMap<u64, Vec<String>>,
    /// Deferred files normalised across whichever carrier describes them.
    pub deferred: Vec<Deferred>,
    /// The lazy archives the image declares, as `archive_id -> bytes`. Part of
    /// the description because an archive's length bounds the fetch that
    /// materialises its members: two images whose trees match but whose archive
    /// lengths differ are not interchangeable, and an equivalence bar that
    /// cannot see the difference is answering a different question.
    pub archives: BTreeMap<u32, u64>,
}

#[derive(Serialize)]
pub struct Container {
    /// The KIFS version. An image of version 3 is a volume, and the older ones
    /// are a filesystem inside a container with flags of its own.
    pub format: u32,
    pub flags: u32,
    pub image_bytes: u64,
    /// The encoded growth ceiling. Part of the description because it is a
    /// published property of the artifact -- two images with identical trees
    /// but different ceilings are not interchangeable, and the equivalence bar
    /// must not call them equal.
    pub growth_ceiling_bytes: u64,
    /// The image's metadata section, verbatim when it is UTF-8.
    ///
    /// Part of the description so two images differing only in the metadata
    /// they declare (version, kernel ABI, creator) do not compare equal.
    /// Carried as text rather than a digest because it is small and a reader
    /// diagnosing a mismatch wants to see which field moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<String>,
}

#[derive(Serialize)]
pub struct Entry {
    pub path: String,
    pub kind: &'static str,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// The length a program sees. Zero for a directory.
    pub size: u64,
    pub ino: u64,
    pub nlink: u32,
    /// `None` for anything that is not a symlink.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<String>,
    /// sha256 of the file's bytes. `None` for a deferred file, which has no
    /// bytes in the image by definition -- that is not a missing digest, it is
    /// the deferred contract, and `deferred` below carries its real size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
}

#[derive(Serialize)]
pub struct Deferred {
    pub path: String,
    pub real_size: u64,
    /// sha256 of the opaque fetch description. Digested rather than reproduced
    /// because the kernel never inspects it and neither should this.
    pub payload_sha256: String,
    /// The archive it is a member of, or 0.
    pub archive_id: u32,
    pub source_path: String,
}

fn kind_of(mode: u32) -> &'static str {
    match kandelo_image_fs::file_type(mode) {
        0x8000 => "file",
        0x4000 => "dir",
        0xa000 => "symlink",
        0x1000 => "fifo",
        0x2000 => "chardev",
        0x6000 => "blockdev",
        0xc000 => "socket",
        _ => "unknown",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decompress when the file is zstd-wrapped, otherwise take it as-is. A raw
/// container is accepted so an intermediate can be inspected without a
/// compression round trip.
pub(crate) fn load_container(path: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if raw.len() >= 4 && raw[..4] == ZSTD_MAGIC {
        zstd::decode_all(&raw[..]).map_err(|e| format!("{}: zstd decode: {e}", path.display()))
    } else {
        Ok(raw)
    }
}

pub fn describe(path: &Path) -> Result<ImageDescription, String> {
    let image = load_container(path)?;
    describe_container(&image, &path.display().to_string())
}

/// The whole description, over an already-decompressed container.
///
/// Split from [`describe`] so the sensitivity tests can drive it from bytes
/// built in-process. A gate that is only reachable through the filesystem can
/// only be tested against artifacts that already exist, which is the wrong way
/// round for a gate whose job is to notice a change.
pub fn describe_container(image: &[u8], label: &str) -> Result<ImageDescription, String> {
    let fs = ImageReader::open(&image).map_err(|e| match e {
        // Nothing has written a KLZY section since the TypeScript image writer
        // was deleted, and the kernel refuses an image that carries one.
        Errno::EOPNOTSUPP => {
            format!("{label}: the kernel no longer reads this image; rebuild it")
        }
        e => format!("{label}: not a readable image: {e:?}"),
    })?;

    let mut entries = Vec::new();
    let mut by_ino: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    walk(&fs, ROOT_INODE, "", &mut entries, &mut by_ino)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    let hardlink_groups: BTreeMap<u64, Vec<String>> = by_ino
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(ino, mut paths)| {
            paths.sort();
            (ino, paths)
        })
        .collect();

    let ino_to_path: BTreeMap<u64, &str> =
        entries.iter().map(|e| (e.ino, e.path.as_str())).collect();
    let mut deferred: Vec<Deferred> = fs
        .deferred_files()
        .iter()
        .map(|file| Deferred {
            path: ino_to_path.get(&file.inode).map_or_else(
                || format!("<unreachable ino {}>", file.inode),
                |path| path.to_string(),
            ),
            real_size: file.size,
            payload_sha256: hex(&Sha256::digest(&file.payload)),
            archive_id: file.archive,
            source_path: spell_source_path(&file.path),
        })
        .collect();
    deferred.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(ImageDescription {
        container: Container {
            format: fs.format_version(),
            flags: fs.container_flags(),
            image_bytes: image.len() as u64,
            growth_ceiling_bytes: fs
                .capacity_bytes()
                .map_err(|e| format!("{label}: growth ceiling: {e:?}"))?,
            metadata: fs
                .metadata()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
        },
        entries,
        hardlink_groups,
        deferred,
        archives: fs.archives().iter().map(|archive| (archive.id, archive.size)).collect(),
    })
}

/// A member path for display and comparison. Non-UTF-8 bytes are spelled in hex under a prefix no
/// real path can produce, so two different paths never compare equal here.
fn spell_source_path(bytes: &[u8]) -> String {
    match core::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => format!("\0hex:{}", hex(bytes)),
    }
}

fn walk(
    fs: &ImageReader<'_, &[u8]>,
    ino: u64,
    prefix: &str,
    entries: &mut Vec<Entry>,
    by_ino: &mut BTreeMap<u64, Vec<String>>,
) -> Result<(), String> {
    let dirents = fs
        .read_dir(ino)
        .map_err(|e| format!("readdir {prefix}: {e:?}"))?;
    for dirent in dirents {
        let name = String::from_utf8_lossy(&dirent.name).to_string();
        let path = format!("{prefix}/{name}");
        let st = fs
            .stat(dirent.inode)
            .map_err(|e| format!("stat {path}: {e:?}"))?;
        let kind = kind_of(st.mode);

        let symlink_target = if kind == "symlink" {
            Some(
                String::from_utf8_lossy(
                    &fs.read_link(dirent.inode)
                        .map_err(|e| format!("readlink {path}: {e:?}"))?,
                )
                .to_string(),
            )
        } else {
            None
        };

        let content_sha256 = if kind == "file" && fs.deferred_file(dirent.inode).is_none() {
            Some(digest_file(fs, dirent.inode, st.size, &path)?)
        } else {
            None
        };

        by_ino.entry(dirent.inode).or_default().push(path.clone());
        entries.push(Entry {
            path: path.clone(),
            kind,
            mode: st.mode,
            uid: st.uid,
            gid: st.gid,
            size: st.size,
            ino: dirent.inode,
            nlink: st.links,
            symlink_target,
            content_sha256,
        });

        if kind == "dir" {
            walk(fs, dirent.inode, &path, entries, by_ino)?;
        }
    }
    Ok(())
}

fn digest_file(
    fs: &ImageReader<'_, &[u8]>,
    ino: u64,
    size: u64,
    path: &str,
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    while offset < size {
        let want = ((size - offset) as usize).min(buf.len());
        let got = fs
            .read_at(ino, offset, &mut buf[..want])
            .map_err(|e| format!("read {path} @{offset}: {e:?}"))?;
        if got == 0 {
            return Err(format!("read {path} @{offset}: unexpected short read"));
        }
        hasher.update(&buf[..got]);
        offset += got as u64;
    }
    Ok(hex(&hasher.finalize()))
}

/// Load a whole image into the kernel, the way a host does.
///
/// Shared by both loads in [`roundtrip`] so the re-entry cannot drift into
/// asking an easier question than the first load asked. `what` names which load
/// failed, because "the image will not load" and "the image this kernel just
/// wrote will not load" are different bugs with the same errno.
fn load_into_kernel(bytes: &[u8], what: &str) -> Result<usize, String> {
    runtime_core::rootfs::load_image(bytes.len() as u64, |req, dst| match req {
        runtime_core::rootfs::ByteReq::Image { offset } => {
            let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            if start >= bytes.len() {
                return Ok(0);
            }
            let end = core::cmp::min(start.saturating_add(dst.len()), bytes.len());
            let n = end - start;
            dst[..n].copy_from_slice(&bytes[start..end]);
            Ok(n)
        }
        // A load walks structure, never content. Anything else means the walk
        // reached for bytes it should not need, and saying so is more useful
        // than serving them. No test reaches this arm, because a load requests
        // only `Image`; it stays as the guard that would fire if a load ever
        // did reach for content.
        _ => Err(Errno::ENOSYS),
    })
    .map_err(|e| format!("{what}: {e:?}"))
}

/// Load a real image into the kernel, export it, load the export back, and
/// check the two decode the same.
///
/// A COMMAND rather than a test: the images worth checking are build outputs
/// (thousands of entries, deep directories, deferred files), absent from a
/// fresh checkout. A test that silently skipped when they were missing would
/// report green without having checked anything.
///
/// The comparison is the decoded description `diff` uses, minus inode numbers
/// (an export assigns its own) and container fields (an export chooses its own
/// capacity and format). It is not byte equality, and must not be.
fn roundtrip(path: &Path, out: Option<&Path>) -> Result<(), String> {
    // `load_container` already handles the `.kandelo-disk` every production image
    // but the rootfs ships as; reusing it rather than writing a second reader
    // keeps one answer to "what is an image file".
    let original = load_container(path)?;
    println!("{}: {} bytes decoded", path.display(), original.len());
    println!("  loading into the kernel");

    // The kernel reads its own image through a positioned byte source; here
    // that source is the file we just read.
    let entries = load_into_kernel(&original, "load failed")
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!("  loaded {entries} entries");

    let exported = drain_container(&original)?;
    println!("  exported {} bytes", exported.len());

    if let Some(out) = out {
        std::fs::write(out, &exported).map_err(|e| format!("{}: {e}", out.display()))?;
        println!("  wrote the exported image to {}", out.display());
    }

    // Re-enter the export through the same loader the original came in by.
    // Comparing descriptions proves the DECODER understands what the export
    // writes; it says nothing about whether the KERNEL can load it back, and
    // those two can disagree. A round-trip check that never re-enters its own
    // output is checking a transform, not a round trip.
    println!("  loading the export back into the kernel");
    let reentered =
        load_into_kernel(&exported, "the export cannot be loaded back").map_err(|e| {
            format!(
                "{}: {e} -- the kernel wrote an image it cannot read",
                path.display()
            )
        })?;
    println!("  loaded the export back: {reentered} entries");
    if reentered != entries {
        return Err(format!(
            "{}: the export loads back as {reentered} entries, not the {entries} \
             that were loaded from the original",
            path.display(),
        ));
    }

    let before = describe_container(&original, "original")?;
    let after = describe_container(&exported, "exported")?;

    println!(
        "  {} entries / {} deferred in, {} entries / {} deferred out",
        before.entries.len(),
        before.deferred.len(),
        after.entries.len(),
        after.deferred.len(),
    );

    if trees_match(&before, &after)? {
        println!("EQUIVALENT: the exported image decodes to the tree that was loaded");
        return Ok(());
    }
    report_difference(&before, &after);
    Err(format!(
        "NOT EQUIVALENT: {} does not survive a load-and-export round trip",
        path.display()
    ))
}

/// Whether two images hold the same tree.
///
/// Inode NUMBERS are not part of that. An export assigns its own, which is
/// exactly why a deferred file's identity cannot be carried by inode across a
/// rewrite. What inodes DO carry is hard-link grouping, compared here as sets
/// of paths: the same files share an inode, whatever each side calls it.
fn trees_match(a: &ImageDescription, b: &ImageDescription) -> Result<bool, String> {
    let entries = |image: &ImageDescription| -> Result<serde_json::Value, String> {
        let mut out = serde_json::to_value(&image.entries).map_err(|e| e.to_string())?;
        for entry in out.as_array_mut().into_iter().flatten() {
            if let Some(map) = entry.as_object_mut() {
                map.remove("ino");
            }
        }
        Ok(out)
    };
    let groups = |image: &ImageDescription| -> std::collections::BTreeSet<Vec<String>> {
        image.hardlink_groups.values().cloned().collect()
    };
    let deferred =
        |image: &ImageDescription| serde_json::to_value(&image.deferred).map_err(|e| e.to_string());
    Ok(entries(a)? == entries(b)? && deferred(a)? == deferred(b)? && groups(a) == groups(b))
}

/// Write an image in the format saved computers use, KIFS v3. The tree,
/// metadata, archives and capacity stay as they are.
fn convert(input: &Path, output: &Path) -> Result<(), String> {
    let compressed = std::fs::read(input)
        .map_err(|e| format!("{}: {e}", input.display()))?
        .starts_with(&ZSTD_MAGIC);
    let volume = crate::vfs_image_build::edit::load_checked(input).and_then(|image| {
        convert_loaded(&image).map_err(|e| format!("{}: convert: {e:?}", input.display()))
    });
    runtime_core::rootfs::reset();
    let mut bytes = volume?;
    if compressed {
        bytes = crate::vfs_image_build::compress_image(&bytes)
            .map_err(|e| format!("{}: {e}", output.display()))?;
    }
    std::fs::write(output, bytes).map_err(|e| format!("{}: {e}", output.display()))
}

/// The loaded image as a KIFS v3 volume. `image` holds the files' bytes.
fn convert_loaded(image: &[u8]) -> Result<Vec<u8>, Errno> {
    let capacity = runtime_core::rootfs::loaded_image_capacity_bytes()
        .ok_or(Errno::EINVAL)?
        .div_ceil(runtime_core::kifs_v3::BLOCK_BYTES as u64);
    let mut volume = MemoryVolume(Vec::new());
    runtime_core::rootfs::stage_kifs_v3(
        &mut volume,
        capacity,
        runtime_core::image_reader::IMAGE_IDENTITY,
        crate::vfs_image_build::compose::image_source(image),
    )?;
    Ok(volume.0)
}

struct MemoryVolume(Vec<u8>);

impl runtime_core::positioned_storage::PositionedStorage for &mut MemoryVolume {
    fn len(&mut self) -> Result<u64, Errno> {
        Ok(self.0.len() as u64)
    }

    fn read_exact_at(&mut self, offset: u64, bytes: &mut [u8]) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        let end = start.checked_add(bytes.len()).ok_or(Errno::EIO)?;
        bytes.copy_from_slice(self.0.get(start..end).ok_or(Errno::EIO)?);
        Ok(())
    }

    fn write_all_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Errno> {
        let start = usize::try_from(offset).map_err(|_| Errno::EFBIG)?;
        let end = start.checked_add(bytes.len()).ok_or(Errno::EFBIG)?;
        if end > self.0.len() {
            self.0.resize(end, 0);
        }
        self.0[start..end].copy_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Errno> {
        Ok(())
    }

    fn truncate(&mut self, length: u64) -> Result<(), Errno> {
        self.0.resize(usize::try_from(length).map_err(|_| Errno::EFBIG)?, 0);
        Ok(())
    }
}

/// Drain the whole exported container, the way a builder saves one.
///
/// `image` is the source the export reads CONTENT from. A file inherited from
/// the loaded image keeps its bytes there — that is what `BaseSource::Image`
/// means — so the export streams them out through the same positioned read the
/// loader used. Refusing this source does not test anything stricter; it just
/// fails at the first content byte, which is how this was first written.
fn drain_container(image: &[u8]) -> Result<Vec<u8>, String> {
    const CHUNK: usize = 1 << 20;
    // Bounded: an export that stops advancing would otherwise spin here growing
    // a buffer instead of failing.
    const SANE_LIMIT: usize = 2 * 1024 * 1024 * 1024;
    let mut out: Vec<u8> = Vec::new();
    let mut offset = 0i64;
    loop {
        let mut buf = vec![0u8; CHUNK];
        let n = runtime_core::rootfs::export_container_read(offset, &mut buf, &mut |req, dst| {
            match req {
                runtime_core::rootfs::ByteReq::Image { offset } => {
                    let start = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
                    if start >= image.len() {
                        return Ok(0);
                    }
                    let end = core::cmp::min(start.saturating_add(dst.len()), image.len());
                    let n = end - start;
                    dst[..n].copy_from_slice(&image[start..end]);
                    Ok(n)
                }
                // A host blob store or an archive fetch. Neither is available
                // here, and an image that needs one cannot round-trip through
                // this command — which is worth failing on rather than hiding.
                _ => Err(Errno::ENOSYS),
            }
        })
        .map_err(|e| format!("export failed at {offset}: {e:?}"))?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        offset += n as i64;
        if out.len() > SANE_LIMIT {
            return Err("the export is not advancing; some chunk is being served again".into());
        }
    }
    Ok(out)
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("build") => crate::vfs_image_build::run(&args[1..]),
        Some("build-shell") => crate::vfs_image_build::shell::run(&args[1..]),
        Some("prepare-perl-source") => crate::vfs_image_build::perl_source::run(&args[1..]),
        Some("stage-node-archives") => crate::vfs_image_build::node_archives::run(&args[1..]),
        Some("prepare-rootfs") => crate::vfs_image_build::rootfs_packages::run(&args[1..]),
        Some("prepare-shell-demo") => crate::vfs_image_build::shell_demo::run(&args[1..]),
        Some("prepare-shell-sdk") => crate::vfs_image_build::shell_sdk::run(&args[1..]),
        Some("prepare-shell-scummvm") => crate::vfs_image_build::scummvm::run(&args[1..]),
        Some("check-layout") => crate::vfs_image_build::layout::run(&args[1..]),
        Some("check-ci-base-guest") => crate::vfs_image_build::ci_base::run(&args[1..]),
        Some("entries") => crate::vfs_image_build::entries::run(&args[1..]),
        Some("extract") => crate::vfs_image_build::edit::run_extract(&args[1..]),
        Some("add") => crate::vfs_image_build::edit::run_add(&args[1..]),
        Some("describe") => run_describe(&args[1..]),
        Some("diff") => {
            let a = args.get(1).ok_or("usage: xtask vfs-image diff <a> <b>")?;
            let b = args.get(2).ok_or("usage: xtask vfs-image diff <a> <b>")?;
            let da = describe(Path::new(a))?;
            let db = describe(Path::new(b))?;
            let ja = serde_json::to_value(&da).map_err(|e| e.to_string())?;
            let jb = serde_json::to_value(&db).map_err(|e| e.to_string())?;
            if ja == jb {
                println!("EQUIVALENT: {a} and {b} decode identically");
                Ok(())
            } else if da.container.format != db.container.format
                && trees_match(&da, &db)?
                && da.archives == db.archives
                && da.container.metadata == db.container.metadata
                && da.container.growth_ceiling_bytes == db.container.growth_ceiling_bytes
            {
                println!(
                    "EQUIVALENT: {a} and {b} hold the same tree, in KIFS v{} and v{}",
                    da.container.format, db.container.format
                );
                Ok(())
            } else {
                report_difference(&da, &db);
                Err(format!("NOT EQUIVALENT: {a} and {b}"))
            }
        }
        Some("convert") => match &args[1..] {
            [input, output] => convert(Path::new(input), Path::new(output)),
            _ => Err("usage: xtask vfs-image convert <in> <out>".into()),
        },
        Some("roundtrip") => {
            let path = args
                .get(1)
                .ok_or("usage: xtask vfs-image roundtrip <image> [out]")?;
            // An optional output path, because when the two are NOT equivalent
            // the next question is always "how", and that needs the bytes.
            roundtrip(Path::new(path), args.get(2).map(Path::new))
        }
        _ => Err("usage: xtask vfs-image <build|build-shell|prepare-rootfs|prepare-shell-demo|prepare-shell-sdk|prepare-shell-scummvm|prepare-perl-source|stage-node-archives|check-layout|check-ci-base-guest|entries|describe|extract|add|convert|diff|roundtrip> ...".to_string()),
    }
}

const DESCRIBE_USAGE: &str = "usage: xtask vfs-image describe <image> [--format json|table]\n\
Loads the image as the kernel does, refusing one built for another kernel ABI\n\
or whose archive seals do not authenticate, and describes it.\n\
json (the default) is the canonical description `vfs-image diff` compares.\n\
table prints the image metadata, then one row per path: type, mode, UID, GID,\n\
size of a regular file, and path (with `-> target` for a symlink).";

fn run_describe(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{DESCRIBE_USAGE}");
        return Ok(());
    }
    let mut path = None;
    let mut table = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--format" if table.is_none() => {
                table = Some(match args.next() {
                    Some("json") => false,
                    Some("table") => true,
                    other => return Err(format!("--format expects json or table, got {other:?}")),
                });
            }
            _ if arg.starts_with('-') => {
                return Err(format!(
                    "unknown or repeated option {arg}\n{DESCRIBE_USAGE}"
                ));
            }
            _ if path.is_none() => path = Some(arg),
            _ => return Err(DESCRIBE_USAGE.into()),
        }
    }
    let path = Path::new(path.ok_or(DESCRIBE_USAGE)?);
    // Authenticate before printing anything: a description of an image whose
    // sealed claims were altered would repeat those claims as fact.
    let image = {
        let result = crate::vfs_image_build::edit::load_checked(path);
        runtime_core::rootfs::reset();
        result?
    };
    let label = path.display().to_string();
    let output = if table.unwrap_or(false) {
        describe_table(&image, &label)?
    } else {
        let desc = describe_container(&image, &label)?;
        format!(
            "{}\n",
            serde_json::to_string_pretty(&desc).map_err(|e| e.to_string())?
        )
    };
    print_stdout(&output)
}

/// Write to stdout, treating a closed pipe as a reader that has seen enough
/// (`describe ... | head`) rather than an error.
pub(crate) fn print_stdout(text: &str) -> Result<(), String> {
    use std::io::Write;
    match std::io::stdout().lock().write_all(text.as_bytes()) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            Err(format!("stdout: {error}"))
        }
        _ => Ok(()),
    }
}

/// The human-readable form: a metadata line, then aligned rows sorted by path.
fn describe_table(image: &[u8], label: &str) -> Result<String, String> {
    let desc = describe_container(image, label)?;
    let root = ImageReader::open(&image)
        .and_then(|fs| fs.stat(ROOT_INODE))
        .map_err(|e| format!("{label}: stat /: {e:?}"))?;
    let letter = |kind: &str| match kind {
        "file" => "f",
        "dir" => "d",
        "symlink" => "l",
        "fifo" => "p",
        "chardev" => "c",
        "blockdev" => "b",
        "socket" => "s",
        _ => "?",
    };
    let mut rows = vec![[
        "type".to_owned(),
        "mode".to_owned(),
        "uid".to_owned(),
        "gid".to_owned(),
        "size".to_owned(),
        "path".to_owned(),
    ]];
    rows.push([
        "d".into(),
        format!("{:04o}", root.mode & 0o7777),
        root.uid.to_string(),
        root.gid.to_string(),
        "-".into(),
        "/".into(),
    ]);
    for entry in &desc.entries {
        let path = match &entry.symlink_target {
            Some(target) => format!("{} -> {target}", entry.path),
            None => entry.path.clone(),
        };
        rows.push([
            letter(entry.kind).into(),
            format!("{:04o}", entry.mode & 0o7777),
            entry.uid.to_string(),
            entry.gid.to_string(),
            if entry.kind == "file" {
                entry.size.to_string()
            } else {
                "-".into()
            },
            path,
        ]);
    }
    let mut widths = [0; 5];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    let mut out = format!(
        "metadata {}\n",
        desc.container.metadata.as_deref().unwrap_or("null")
    );
    for row in rows {
        for (width, cell) in widths.iter().zip(&row) {
            out.push_str(&format!("{cell:<width$}  "));
        }
        out.push_str(&row[5]);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) fn describe_table_for_test(image: &[u8]) -> String {
    describe_table(image, "test image").unwrap()
}

/// Say which files INSIDE two images differ, for a caller that already knows
/// the image files' bytes differ and needs the reason.
///
/// The determinism check (`xtask check-determinism`) compares build outputs
/// as opaque files, so a non-reproducible VFS image shows up there as one
/// differing `.kandelo-disk` -- which names the package but not the producer step
/// at fault. Reporting the differing paths inside it (an opcache `.bin`, a
/// database file) is what points at that step. Returns the differing entry
/// paths; the full report goes to stderr like the `vfs-image diff` command.
pub fn explain_image_difference(a: &Path, b: &Path) -> Result<Vec<String>, String> {
    let da = describe(a)?;
    let db = describe(b)?;
    let ja = serde_json::to_value(&da).map_err(|e| e.to_string())?;
    let jb = serde_json::to_value(&db).map_err(|e| e.to_string())?;
    if ja == jb {
        eprintln!(
            "the two images decode identically: the difference is in the \
             container encoding, not in any file, mode, or owner"
        );
        return Ok(Vec::new());
    }
    report_difference(&da, &db);
    Ok(differing_entry_paths(&da, &db))
}

/// Paths whose entry (kind, mode, owner, size, link target or content digest)
/// differs, or that exist in only one image. Sorted.
fn differing_entry_paths(a: &ImageDescription, b: &ImageDescription) -> Vec<String> {
    let pa: BTreeMap<_, _> = a.entries.iter().map(|e| (&e.path, e)).collect();
    let pb: BTreeMap<_, _> = b.entries.iter().map(|e| (&e.path, e)).collect();
    let mut out = Vec::new();
    for (path, ea) in &pa {
        match pb.get(path) {
            Some(eb) if serde_json::to_value(ea).ok() == serde_json::to_value(eb).ok() => {}
            _ => out.push((*path).clone()),
        }
    }
    for path in pb.keys() {
        if !pa.contains_key(path) {
            out.push((*path).clone());
        }
    }
    out.sort();
    out
}

/// Report the first differences in each dimension rather than a whole-document
/// dump. A diff of two 30,000-entry images that prints everything is not a
/// diagnosis.
fn report_difference(a: &ImageDescription, b: &ImageDescription) {
    if a.container.growth_ceiling_bytes != b.container.growth_ceiling_bytes {
        eprintln!(
            "growth ceiling: {} vs {} bytes",
            a.container.growth_ceiling_bytes, b.container.growth_ceiling_bytes
        );
    }
    if a.container.metadata != b.container.metadata {
        eprintln!(
            "image metadata differs:\n  A: {}\n  B: {}",
            a.container.metadata.as_deref().unwrap_or("<none>"),
            b.container.metadata.as_deref().unwrap_or("<none>")
        );
    }
    if a.container.flags != b.container.flags {
        eprintln!(
            "container flags: {:#x} vs {:#x}",
            a.container.flags, b.container.flags
        );
    }
    if a.container.format != b.container.format {
        eprintln!("format: KIFS v{} vs v{}", a.container.format, b.container.format);
    }
    let pa: BTreeMap<_, _> = a.entries.iter().map(|e| (&e.path, e)).collect();
    let pb: BTreeMap<_, _> = b.entries.iter().map(|e| (&e.path, e)).collect();
    let mut shown = 0;
    for (path, ea) in &pa {
        match pb.get(path) {
            None => eprintln!("only in A: {path}"),
            Some(eb) => {
                if serde_json::to_value(ea).ok() != serde_json::to_value(eb).ok() {
                    eprintln!("differs: {path}");
                    shown += 1;
                }
            }
        }
        if shown >= 20 {
            eprintln!("... further entry differences suppressed");
            break;
        }
    }
    for path in pb.keys() {
        if !pa.contains_key(path) {
            eprintln!("only in B: {path}");
        }
    }
    if a.archives != b.archives {
        for (id, bytes) in &a.archives {
            match b.archives.get(id) {
                None => eprintln!("archive {id}: only in A ({bytes} bytes)"),
                Some(other) if other != bytes => {
                    eprintln!("archive {id}: {bytes} vs {other} bytes")
                }
                Some(_) => {}
            }
        }
        for id in b.archives.keys() {
            if !a.archives.contains_key(id) {
                eprintln!("archive {id}: only in B");
            }
        }
    }
    if a.deferred.len() != b.deferred.len() {
        eprintln!(
            "deferred count: {} vs {}",
            a.deferred.len(),
            b.deferred.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime_core::kandelo_image_write::{
        Content, KandeloImageConfig, KandeloImageWriter, NoContent,
    };

    /// Wrap a raw KIFS body in the minimal VFS image container.
    ///
    /// This exists only for the tests. It is deliberately NOT a general
    /// container writer: writing containers belongs with the image writer in
    /// runtime-core, and a helper that grew into one would be a second
    /// implementation of the layout.
    fn wrap_vfsi(body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(body.len() + 20);
        out.extend_from_slice(&0x5646_5349u32.to_le_bytes()); // "VFSI"
        out.extend_from_slice(&1u32.to_le_bytes()); // version
        out.extend_from_slice(&0u32.to_le_bytes()); // flags: no lazy sections
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(&0u32.to_le_bytes()); // empty lazy section
        out
    }

    /// One small tree, with the two knobs the sensitivity tests turn.
    fn build(hello_mode: u32, hello_body: &[u8]) -> Vec<u8> {
        let mut w = KandeloImageWriter::mkfs(KandeloImageConfig {
            size_bytes: 128 * 1024,
            max_size_bytes: None,
            growable_to_bytes: 128 * 1024,
            now_ms: 0,
        })
        .expect("mkfs");
        let root = w.root();
        let hello = w
            .create_file(root, b"hello.txt", hello_mode, Content::Bytes(hello_body))
            .expect("create");
        w.set_mode(hello, hello_mode).expect("chmod");
        let dir = w.mkdir(root, b"dir", 0o755).expect("mkdir");
        w.symlink(dir, b"link", b"../hello.txt").expect("symlink");
        let image = w.finish().expect("finish");
        wrap_vfsi(&image.to_vec(&NoContent).expect("to_vec"))
    }

    fn describe_ok(bytes: &[u8]) -> ImageDescription {
        describe_container(bytes, "test").expect("describe")
    }

    #[test]
    fn a_converted_image_holds_the_same_tree() {
        let _image_state = crate::vfs_image_build::lock_image_state_for_test();
        let mut w = KandeloImageWriter::mkfs(KandeloImageConfig::fixed(256 * 1024)).unwrap();
        let root = w.root();
        let file = w.create_file(root, b"file", 0o640, Content::Bytes(&[7; 9000])).unwrap();
        let dir = w.mkdir(root, b"dir", 0o1777).unwrap();
        w.link(dir, b"alias", file).unwrap();
        w.symlink(dir, b"link", b"../file").unwrap();
        w.declare_lazy_archive(3, 8_000, b"https://example.invalid/a.zip", &[1; 32], b"")
            .unwrap();
        w.create_deferred_file(dir, b"member", 0o755, 42, 3, b"bin/x", b"", &[2; 32], b"")
            .unwrap();
        let metadata = format!(r#"{{"kernelAbi":{}}}"#, wasm_posix_shared::ABI_VERSION);
        let older = runtime_core::vfsi_container::wrap(
            &w.finish().unwrap().to_vec(&NoContent).unwrap(),
            &runtime_core::vfsi_container::ContainerSections {
                lazy_json: b"",
                archive_json: None,
                metadata_json: Some(metadata.as_bytes()),
                kernel_lazy: None,
            },
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        std::fs::write(path("older"), &older).unwrap();
        run(&["convert".into(), path("older"), path("newer")]).unwrap();

        let (before, after) = (describe_ok(&older), describe(Path::new(&path("newer"))).unwrap());
        assert_eq!((before.container.format, after.container.format), (1, 3));
        assert!(trees_match(&before, &after).unwrap());
        assert_eq!(after.hardlink_groups.len(), 1);
        assert_eq!(after.deferred[0].real_size, 42);
        run(&["diff".into(), path("older"), path("newer")]).unwrap();
        assert!(!trees_match(&before, &describe_ok(&build(0o644, b"other"))).unwrap());

        // Compressed in, compressed out.
        let zipped = crate::vfs_image_build::compress_image(&older).unwrap();
        std::fs::write(path("zipped"), zipped).unwrap();
        run(&["convert".into(), path("zipped"), path("newer.zst")]).unwrap();
        assert!(std::fs::read(path("newer.zst")).unwrap().starts_with(&ZSTD_MAGIC));
        run(&["diff".into(), path("newer"), path("newer.zst")]).unwrap();
    }

    fn as_json(d: &ImageDescription) -> serde_json::Value {
        serde_json::to_value(d).expect("serialize")
    }

    #[test]
    fn identical_trees_describe_identically() {
        let a = describe_ok(&build(0o644, b"hello image\n"));
        let b = describe_ok(&build(0o644, b"hello image\n"));
        assert_eq!(as_json(&a), as_json(&b));
    }

    /// The determinism check's drill-down names the file inside the image
    /// whose bytes moved, and nothing else.
    #[test]
    fn differing_entry_paths_names_only_the_changed_file() {
        let a = describe_ok(&build(0o644, b"hello image\n"));
        let b = describe_ok(&build(0o644, b"hello IMAGE\n"));
        assert_eq!(
            differing_entry_paths(&a, &b),
            vec!["/hello.txt".to_string()]
        );
        assert!(differing_entry_paths(&a, &a).is_empty());
    }

    /// The growth ceiling is part of the description.
    ///
    /// Two images with identical trees but different ceilings must not compare
    /// equal -- they are not interchangeable artifacts -- so the value must be
    /// read from the image rather than defaulted.
    #[test]
    fn the_description_carries_the_growth_ceiling() {
        let d = describe_ok(&build(0o644, b"hello image\n"));
        // `build` asks for no explicit maximum, and mkfs then uses the
        // vendor's default of four times the initial size: 128 KiB -> 512 KiB.
        assert_eq!(
            d.container.growth_ceiling_bytes,
            512 * 1024,
            "the ceiling must be read from the image, not defaulted",
        );
    }

    #[test]
    fn reads_the_namespace_it_was_given() {
        let d = describe_ok(&build(0o644, b"hello image\n"));
        let paths: Vec<&str> = d.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, vec!["/dir", "/dir/link", "/hello.txt"]);
        let link = d.entries.iter().find(|e| e.path == "/dir/link").unwrap();
        assert_eq!(link.kind, "symlink");
        assert_eq!(link.symlink_target.as_deref(), Some("../hello.txt"));
    }

    /// The comparison must be shown to FAIL, and on the smallest change it is
    /// supposed to catch. A single mode bit is the cheapest thing a writer can
    /// silently get wrong -- and one a byte comparison would also catch, so
    /// this shows the decoded comparison is not weaker where it matters.
    #[test]
    fn one_changed_mode_bit_is_caught() {
        let a = describe_ok(&build(0o644, b"hello image\n"));
        let b = describe_ok(&build(0o645, b"hello image\n"));
        assert_ne!(
            as_json(&a),
            as_json(&b),
            "a mode bit change must be visible"
        );
        let ma = a
            .entries
            .iter()
            .find(|e| e.path == "/hello.txt")
            .unwrap()
            .mode;
        let mb = b
            .entries
            .iter()
            .find(|e| e.path == "/hello.txt")
            .unwrap()
            .mode;
        assert_ne!(ma, mb);
    }

    /// The other half: same metadata, different bytes. Catching this is what
    /// makes `content_sha256` load-bearing rather than decorative.
    #[test]
    fn one_changed_content_byte_is_caught() {
        let a = describe_ok(&build(0o644, b"hello image\n"));
        let b = describe_ok(&build(0o644, b"hello IMAGE\n"));
        let da = a.entries.iter().find(|e| e.path == "/hello.txt").unwrap();
        let db = b.entries.iter().find(|e| e.path == "/hello.txt").unwrap();
        assert_eq!(
            da.size, db.size,
            "sizes equal, so only the digest can differ"
        );
        assert_ne!(
            da.content_sha256, db.content_sha256,
            "a content change with an unchanged size must still be visible"
        );
    }

    /// The refusal the round trip's second load exists to hear.
    ///
    /// The loader refuses an image that describes its deferred files nowhere
    /// (neither SDEF nor KLZY) as a stale artifact. If it accepted one, the
    /// round trip's re-entry would stop being able to fail on that shape.
    #[test]
    fn an_image_describing_its_deferred_files_nowhere_is_refused() {
        let _image_state = crate::vfs_image_build::lock_image_state_for_test();
        // `build` writes a small tree and never calls `declare_deferred_section`,
        // which is the shape the loader must refuse.
        let image = wrap_vfsi(&build(0o644, b"hello"));

        let err = load_into_kernel(&image, "refused")
            .expect_err("an image that describes its deferred files nowhere must be refused");
        assert!(
            err.contains("EINVAL"),
            "refused for the stale-artifact reason, got {err}",
        );
    }
}

#[cfg(test)]
mod corpus_tests {
    use super::*;
    use std::path::PathBuf;

    /// The shipped image corpus, if this worktree has been provisioned.
    ///
    /// Skipped rather than failed when absent: a fresh checkout has no built
    /// images, and a test that fails there would be reporting provisioning
    /// rather than a defect.
    fn corpus() -> Vec<PathBuf> {
        let dir = Path::new("../../local-binaries/source-only-v1/programs/wasm32");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.to_string_lossy().ends_with(".kandelo-disk"))
            .collect();
        out.sort();
        out
    }

    /// Every shipped image describes IDENTICALLY twice, and differently from
    /// its neighbour.
    ///
    /// # Why run this against the real corpus
    ///
    /// The differ's own tests build four-entry trees. Shipped images carry
    /// thousands of entries and deferred files, and a describer that is merely
    /// self-consistent on a toy tree tells you nothing about those. This
    /// exercises it at the size it is actually used at.
    ///
    /// Reflexivity is not a trivial property here: the description walks a
    /// directory tree, hashes resident content, groups hardlinks by inode and
    /// decodes a deferred section. Any ordering that depended on hash-map
    /// iteration rather than a sort would show up as two different
    /// descriptions of one file.
    #[test]
    fn every_shipped_image_describes_deterministically() {
        let images = corpus();
        if images.is_empty() {
            eprintln!("skip: no built images in local-binaries");
            return;
        }
        let mut descriptions = Vec::new();
        for path in &images {
            let a = describe(path).expect("describe");
            let b = describe(path).expect("describe again");
            assert_eq!(
                serde_json::to_value(&a).unwrap(),
                serde_json::to_value(&b).unwrap(),
                "{} must describe identically twice",
                path.display(),
            );
            assert!(!a.entries.is_empty(), "{} has entries", path.display());
            descriptions.push((path.clone(), serde_json::to_value(&a).unwrap()));
        }

        // And distinct images must not compare equal, or the bar would pass
        // anything.
        for window in descriptions.windows(2) {
            let (pa, a) = &window[0];
            let (pb, b) = &window[1];
            assert_ne!(
                a,
                b,
                "{} and {} must not describe alike",
                pa.display(),
                pb.display()
            );
        }
        eprintln!(
            "described {} shipped images deterministically",
            images.len()
        );
    }

    /// The deferred set is decoded, not skipped, on images that carry
    /// thousands of entries.
    ///
    /// A describer that silently reported zero deferred files would compare
    /// equal across images whose deferred content differed.
    #[test]
    fn the_corpus_deferred_sets_are_read() {
        let images = corpus();
        if images.is_empty() {
            eprintln!("skip: no built images in local-binaries");
            return;
        }
        let mut with_deferred = 0;
        for path in &images {
            let d = describe(path).expect("describe");
            if !d.deferred.is_empty() {
                with_deferred += 1;
                assert!(
                    d.deferred
                        .iter()
                        .all(|e| !e.path.starts_with("<unreachable")),
                    "{}: every deferred record must resolve to a path in the tree",
                    path.display(),
                );
            }
        }
        assert!(
            with_deferred > 0,
            "the shipped corpus carries deferred content; reading none means the decoder is not running",
        );
        eprintln!(
            "{with_deferred} of {} images carry deferred entries",
            images.len()
        );
    }
}
