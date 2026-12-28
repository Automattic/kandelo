//! `xtask vfs-image extract` and `xtask vfs-image add`: copy an image's tree
//! to a host directory, and make one ad-hoc edit to an image in place.
//!
//! Both read an image the way the kernel does, through
//! `rootfs::open_image`. That check refuses an image built
//! for another kernel ABI and authenticates every archive cohort seal before
//! it accepts the tree, so neither verb can act on an image whose sealed
//! claims were altered: `extract` writes nothing and `add` saves nothing.
//! `add` then edits the loaded tree with the same calls the builders use and
//! exports it with the capacity and metadata the image already declared.

use super::image_file::{ImageFile, is_compressed, no_source, work_disk};
use super::{export_growing_image, write_resident_file};
use runtime_core::{image_policy, image_reader::ImageReader, rootfs};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use wasm_posix_shared::{Errno, KANDELO_REFERENCE_EPOCH_SECONDS, WasmStat, mode};

const SIDECAR: &str = "image.kandelo-manifest";

const EXTRACT_USAGE: &str = "usage: xtask vfs-image extract <image> <out-dir> [--force] [--manifest]\n\
Writes the image's directories, files and symlinks under <out-dir> with their modes.\n\
Host ownership is not changed; --manifest writes <out-dir>/image.kandelo-manifest\n\
with every entry's mode, UID and GID so `vfs-image build` can rebuild the tree.\n\
<out-dir> must not exist unless --force is given. An image with deferred (lazy)\n\
files is refused: their bytes are not in the image. Hard links are written as\n\
separate copies.";

const ADD_USAGE: &str = "usage: xtask vfs-image add <image> <vfs-path> (--file <src>|--dir|--symlink <target>) \
[--mode <octal>] [--uid <n>] [--gid <n>] [--force]\n\
Adds one entry to an existing image in place. The parent directory must exist.\n\
--force replaces an existing entry of the same type; a directory keeps its\n\
contents and takes the new mode and owner. Defaults: mode 0644 for a file,\n\
0755 for a directory; a symlink's mode is always 0777. UID and GID default to 0.";

/// Mount an image to look into it, and return it decompressed.
///
/// The error names what a person can act on: an image for another kernel ABI
/// is intact and stale, not corrupt, and a seal that does not authenticate
/// means the image changed after it was sealed.
pub(crate) fn load_checked(path: &Path) -> Result<ImageFile, String> {
    let image = ImageFile::open(path)?;
    checked(path, &image, rootfs::open_image(image.storage()))?;
    Ok(image)
}

fn checked(path: &Path, image: &ImageFile, loaded: Result<usize, Errno>) -> Result<(), String> {
    let label = path.display();
    match loaded {
        Ok(_) => Ok(()),
        Err(Errno::EPROTO) => {
            let reader = ImageReader::open(image).ok();
            let metadata = reader.as_ref().and_then(ImageReader::metadata);
            match image_policy::check_declared_abi(metadata, wasm_posix_shared::ABI_VERSION) {
                Err(image_policy::PolicyViolation::DeclaredAbi { declared, expected }) => {
                    Err(format!(
                        "{label} was built for kernel ABI {declared}; this tool reads ABI {expected}. \
                     The image is intact; it is stale. Rebuild it."
                    ))
                }
                _ => Err(format!(
                    "{label} was built for a different kernel ABI than this tool reads. \
                     The image is intact; it is stale. Rebuild it."
                )),
            }
        }
        Err(Errno::EPERM) => Err(format!(
            "{label}: an archive cohort seal does not authenticate (EPERM); \
             the image was changed after it was sealed"
        )),
        Err(error) => Err(format!("not a valid VFS image ({label}): {error:?}")),
    }
}

fn now_seconds() -> Result<i64, String> {
    match std::env::var("SOURCE_DATE_EPOCH") {
        Ok(value) => value
            .parse::<u32>()
            .map(i64::from)
            .map_err(|_| "invalid SOURCE_DATE_EPOCH".into()),
        Err(std::env::VarError::NotPresent) => Ok(KANDELO_REFERENCE_EPOCH_SECONDS as i64),
        Err(error) => Err(error.to_string()),
    }
}

#[derive(Debug)]
enum Kind {
    Directory,
    /// Its size. The bytes stay in the image until they are written.
    File(u64),
    Link(String),
}

#[derive(Debug)]
struct Node {
    path: String,
    mode: u32,
    uid: u32,
    gid: u32,
    kind: Kind,
}

fn stat(path: &str) -> Result<WasmStat, String> {
    rootfs::lstat(path.as_bytes()).map_err(|error| format!("lstat {path}: {error:?}"))
}

/// Read `size` bytes of a resident regular file from the mounted image.
fn read_parts(
    path: &str,
    size: u64,
    mut take: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut buffer = vec![0; size.min(1 << 20) as usize];
    let mut offset = 0;
    while offset < size {
        let wanted = (size - offset).min(buffer.len() as u64) as usize;
        let count =
            rootfs::read_file_at(path.as_bytes(), offset as i64, &mut buffer[..wanted], no_source)
                .map_err(|error| format!("read {path}: {error:?}"))?;
        if count == 0 {
            return Err(format!("read {path}: short read at {offset}"));
        }
        take(&buffer[..count])?;
        offset += count as u64;
    }
    Ok(())
}

/// The bytes of the resident regular file `path` in the image
/// [`load_checked`] loaded, refusing a deferred or larger-than-`max` file.
pub(crate) fn read_resident_file(path: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    read_resident_parts(path, max, |part| {
        bytes.extend_from_slice(part);
        Ok(())
    })?;
    Ok(bytes)
}

/// [`read_resident_file`] for a file that need not fit in memory.
pub(super) fn read_resident_parts(
    path: &str,
    max: u64,
    take: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let st = stat(path)?;
    if st.st_mode & mode::S_IFMT != mode::S_IFREG {
        return Err(format!("{path} is not a regular file"));
    }
    let (is_deferred, ..) =
        rootfs::lazy_info(path.as_bytes()).map_err(|error| format!("{path}: {error:?}"))?;
    if is_deferred {
        return Err(format!("{path} is deferred; it must be resident in the image"));
    }
    if st.st_size > max {
        return Err(format!("{path} exceeds {max} bytes"));
    }
    read_parts(path, st.st_size, take)
}

fn read_link(path: &str) -> Result<String, String> {
    let mut buf = vec![0; 4096];
    let count = rootfs::readlink(path.as_bytes(), &mut buf)
        .map_err(|error| format!("readlink {path}: {error:?}"))?;
    String::from_utf8(buf[..count].to_vec())
        .map_err(|_| format!("{path}: symlink target is not UTF-8"))
}

pub(super) fn child_names(path: &str) -> Result<Vec<String>, String> {
    let handle =
        rootfs::opendir(path.as_bytes()).map_err(|error| format!("opendir {path}: {error:?}"))?;
    let mut names = Vec::new();
    let mut buf = vec![0; 1024];
    let result = loop {
        match rootfs::readdir(handle, &mut buf) {
            Ok(None) => break Ok(()),
            Ok(Some((_, _, length))) => {
                let name = &buf[..length];
                if name == b"." || name == b".." {
                    continue;
                }
                // A name is one component. Anything else would let a crafted
                // image write outside the extraction directory.
                let Ok(name) = std::str::from_utf8(name) else {
                    break Err(format!("{path}: entry name is not UTF-8"));
                };
                if name.is_empty() || name.contains(['/', '\0']) {
                    break Err(format!("{path}: invalid entry name {name:?}"));
                }
                names.push(name.to_owned());
            }
            Err(error) => break Err(format!("readdir {path}: {error:?}")),
        }
    };
    let _ = rootfs::closedir(handle);
    result?;
    names.sort();
    Ok(names)
}

/// Every directory, file and symlink, parents first. Deferred files and
/// special files are reported rather than read.
fn collect() -> Result<(Vec<Node>, Vec<String>, Vec<String>), String> {
    let mut nodes = Vec::new();
    let mut deferred = Vec::new();
    let mut special = Vec::new();
    let mut pending = vec!["/".to_owned()];
    while let Some(path) = pending.pop() {
        let st = stat(&path)?;
        let kind = match st.st_mode & mode::S_IFMT {
            mode::S_IFDIR => {
                let prefix = if path == "/" { "" } else { path.as_str() };
                for name in child_names(&path)?.into_iter().rev() {
                    pending.push(format!("{prefix}/{name}"));
                }
                Kind::Directory
            }
            mode::S_IFLNK => Kind::Link(read_link(&path)?),
            mode::S_IFREG => {
                let (is_deferred, ..) = rootfs::lazy_info(path.as_bytes())
                    .map_err(|error| format!("{path}: {error:?}"))?;
                if is_deferred {
                    deferred.push(path);
                    continue;
                }
                Kind::File(st.st_size)
            }
            _ => {
                special.push(path);
                continue;
            }
        };
        nodes.push(Node {
            path,
            mode: st.st_mode & 0o7777,
            uid: st.st_uid,
            gid: st.st_gid,
            kind,
        });
    }
    Ok((nodes, deferred, special))
}

fn host_path(out: &Path, path: &str) -> PathBuf {
    match path.strip_prefix('/') {
        Some("") | None => out.to_owned(),
        Some(relative) => out.join(relative),
    }
}

fn write_tree(out: &Path, nodes: &[Node], force: bool) -> Result<(), String> {
    let fail = |path: &Path, error: io::Error| format!("{}: {error}", path.display());
    let mut directories = Vec::new();
    for node in nodes {
        let dest = host_path(out, &node.path);
        let existing = fs::symlink_metadata(&dest).ok();
        match &node.kind {
            Kind::Directory => {
                match existing {
                    Some(meta) if meta.is_dir() => {}
                    // Never write through something the extraction did not
                    // create as a directory.
                    Some(_) => {
                        return Err(format!("{}: exists and is not a directory", dest.display()));
                    }
                    // The extraction root may need its parents, like `mkdir -p`.
                    None if node.path == "/" => {
                        fs::create_dir_all(&dest).map_err(|error| fail(&dest, error))?
                    }
                    None => fs::create_dir(&dest).map_err(|error| fail(&dest, error))?,
                }
                // Owner-writable while children are written; the image's
                // mode is applied once the directory is complete.
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o700))
                    .map_err(|error| fail(&dest, error))?;
                directories.push((dest, node.mode));
            }
            Kind::File(size) => {
                if let Some(meta) = &existing
                    && (!force || meta.is_dir())
                {
                    return Err(format!("{}: already exists", dest.display()));
                }
                if existing.is_some() {
                    fs::remove_file(&dest).map_err(|error| fail(&dest, error))?;
                }
                let mut file = fs::File::create(&dest).map_err(|error| fail(&dest, error))?;
                read_parts(&node.path, *size, |bytes| {
                    file.write_all(bytes).map_err(|error| fail(&dest, error))
                })?;
                fs::set_permissions(&dest, fs::Permissions::from_mode(node.mode))
                    .map_err(|error| fail(&dest, error))?;
            }
            Kind::Link(target) => {
                if let Some(meta) = existing {
                    if !force || meta.is_dir() {
                        return Err(format!("{}: already exists", dest.display()));
                    }
                    fs::remove_file(&dest).map_err(|error| fail(&dest, error))?;
                }
                symlink(target, &dest).map_err(|error| fail(&dest, error))?;
            }
        }
    }
    for (dest, mode) in directories.into_iter().rev() {
        fs::set_permissions(&dest, fs::Permissions::from_mode(mode))
            .map_err(|error| fail(&dest, error))?;
    }
    Ok(())
}

/// The sidecar manifest: one line per entry in the build grammar.
fn sidecar(nodes: &[Node]) -> Result<String, String> {
    let mut text = String::new();
    for node in nodes {
        let words = std::iter::once(node.path.as_str()).chain(match &node.kind {
            Kind::Link(target) => Some(target.as_str()),
            _ => None,
        });
        for word in words {
            if word.is_empty() || word.chars().any(char::is_whitespace) || word.starts_with('#') {
                return Err(format!(
                    "{}: {word:?} cannot be written in a manifest line; omit --manifest",
                    node.path
                ));
            }
        }
        let kind = match node.kind {
            Kind::Directory => "d",
            Kind::File(_) => "f",
            Kind::Link(_) => "l",
        };
        text.push_str(&format!(
            "{}  {kind}  {:04o}  {}  {}",
            node.path, node.mode, node.uid, node.gid
        ));
        if let Kind::Link(target) = &node.kind {
            text.push_str(&format!("  target={target}"));
        }
        text.push('\n');
    }
    Ok(text)
}

fn sample(paths: &[String]) -> String {
    let shown: Vec<_> = paths.iter().take(5).map(String::as_str).collect();
    let more = paths.len().saturating_sub(shown.len());
    if more == 0 {
        shown.join(", ")
    } else {
        format!("{} and {more} more", shown.join(", "))
    }
}

pub(crate) fn run_extract(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{EXTRACT_USAGE}");
        return Ok(());
    }
    let mut positional = Vec::new();
    let mut flags = BTreeSet::new();
    for arg in args {
        match arg.as_str() {
            "--force" | "--manifest" if flags.insert(arg.as_str()) => {}
            _ if arg.starts_with('-') => {
                return Err(format!("unknown or repeated option {arg}\n{EXTRACT_USAGE}"));
            }
            _ => positional.push(arg.as_str()),
        }
    }
    let [image_path, out] = positional[..] else {
        return Err(EXTRACT_USAGE.into());
    };
    let (force, manifest) = (flags.contains("--force"), flags.contains("--manifest"));
    let _guard = image_state_guard();
    let result = extract(Path::new(image_path), Path::new(out), force, manifest);
    rootfs::reset();
    result
}

fn extract(image_path: &Path, out: &Path, force: bool, manifest: bool) -> Result<(), String> {
    load_checked(image_path)?;
    if out.exists() && !force {
        return Err(format!(
            "{} already exists (use --force to extract over it)",
            out.display()
        ));
    }
    let (nodes, deferred, special) = collect()?;
    if !deferred.is_empty() {
        return Err(format!(
            "{}: {} deferred file(s) have no bytes in the image and cannot be extracted: {}",
            image_path.display(),
            deferred.len(),
            sample(&deferred)
        ));
    }
    let sidecar = if manifest {
        if nodes.iter().any(|node| node.path == format!("/{SIDECAR}")) {
            return Err(format!(
                "the image already contains /{SIDECAR}; omit --manifest to extract it"
            ));
        }
        Some(sidecar(&nodes)?)
    } else {
        None
    };
    write_tree(out, &nodes, force)?;
    if let Some(text) = sidecar {
        let path = out.join(SIDECAR);
        fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    if !special.is_empty() {
        eprintln!(
            "vfs-image extract: skipped {} special file(s) a host directory cannot hold: {}",
            special.len(),
            sample(&special)
        );
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum AddKind {
    File,
    Directory,
    Link,
}

impl AddKind {
    fn name(self) -> &'static str {
        match self {
            Self::File => "regular file",
            Self::Directory => "directory",
            Self::Link => "symlink",
        }
    }
}

struct AddRequest<'a> {
    path: &'a str,
    kind: AddKind,
    /// The source file for `--file`, the target for `--symlink`.
    operand: Option<&'a str>,
    mode: Option<u32>,
    uid: u32,
    gid: u32,
    force: bool,
}

fn parse_add<'a>(args: &'a [String]) -> Result<(&'a str, AddRequest<'a>), String> {
    let mut positional = Vec::new();
    let mut operation = None;
    let mut mode = None;
    let mut uid = None;
    let mut gid = None;
    let mut force = false;
    let mut args = args.iter().map(String::as_str);
    let number = |flag: &str, value: &str, radix: u32| {
        if value.is_empty() || !value.chars().all(|c| c.is_digit(radix)) {
            let kind = if radix == 8 { "an octal" } else { "a decimal" };
            return Err(format!("{flag} expects {kind} number, got {value:?}"));
        }
        u32::from_str_radix(value, radix).map_err(|_| format!("{flag} is out of range: {value}"))
    };
    while let Some(arg) = args.next() {
        let mut value = |flag: &str| {
            args.next()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        let set_operation = |current: &mut Option<(AddKind, Option<&'a str>)>, next| {
            if current.replace(next).is_some() {
                return Err("--file, --dir and --symlink are mutually exclusive".to_owned());
            }
            Ok(())
        };
        match arg {
            "--file" => set_operation(&mut operation, (AddKind::File, Some(value(arg)?)))?,
            "--symlink" => set_operation(&mut operation, (AddKind::Link, Some(value(arg)?)))?,
            "--dir" => set_operation(&mut operation, (AddKind::Directory, None))?,
            "--mode" if mode.is_none() => {
                let value = value(arg)?;
                mode = Some(number(arg, value.strip_prefix("0o").unwrap_or(value), 8)?);
            }
            "--uid" if uid.is_none() => uid = Some(number(arg, value(arg)?, 10)?),
            "--gid" if gid.is_none() => gid = Some(number(arg, value(arg)?, 10)?),
            "--force" if !force => force = true,
            _ if arg.starts_with('-') => {
                return Err(format!("unknown or repeated option {arg}\n{ADD_USAGE}"));
            }
            _ => positional.push(arg),
        }
    }
    let [image, path] = positional[..] else {
        return Err(ADD_USAGE.into());
    };
    let (kind, operand) =
        operation.ok_or_else(|| format!("pass one of --file, --dir or --symlink\n{ADD_USAGE}"))?;
    if path == "/" || !super::canonical_path(path) {
        return Err(format!(
            "<vfs-path> must be a canonical absolute path below /, got {path:?}"
        ));
    }
    if let Some(mode) = mode
        && mode > 0o7777
    {
        return Err(format!("--mode {mode:o} has bits outside 07777"));
    }
    if kind == AddKind::Link && mode.is_some_and(|mode| mode != 0o777) {
        return Err("a symlink's mode is always 0777".into());
    }
    Ok((
        image,
        AddRequest {
            path,
            kind,
            operand,
            mode,
            uid: uid.unwrap_or(0),
            gid: gid.unwrap_or(0),
            force,
        },
    ))
}

pub(crate) fn run_add(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{ADD_USAGE}");
        return Ok(());
    }
    let (image, request) = parse_add(args)?;
    let _guard = image_state_guard();
    let result = add(Path::new(image), &request);
    rootfs::reset();
    result
}

fn add(image_path: &Path, request: &AddRequest<'_>) -> Result<(), String> {
    let compressed = fs::File::open(image_path)
        .and_then(|file| is_compressed(&file))
        .map_err(|error| format!("{}: {error}", image_path.display()))?;
    let image = ImageFile::open(image_path)?;
    let work = work_disk(image_path)?;
    checked(image_path, &image, rootfs::build_from_image(work, image.storage()))?;
    let path = request.path;
    let bytes = match (request.kind, request.operand) {
        (AddKind::File, Some(source)) => {
            Some(fs::read(source).map_err(|error| format!("{source}: {error}"))?)
        }
        _ => None,
    };
    let parent = match path.rfind('/') {
        Some(0) => "/",
        Some(index) => &path[..index],
        None => unreachable!("canonical paths are absolute"),
    };
    match rootfs::lstat(parent.as_bytes()) {
        Ok(st) if st.st_mode & mode::S_IFMT == mode::S_IFDIR => {}
        Ok(_) => return Err(format!("parent is not a directory: {parent}")),
        Err(_) => return Err(format!("parent directory does not exist: {parent}")),
    }
    let existing = match rootfs::lstat(path.as_bytes()) {
        Ok(st) => Some(match st.st_mode & mode::S_IFMT {
            mode::S_IFREG => AddKind::File,
            mode::S_IFDIR => AddKind::Directory,
            mode::S_IFLNK => AddKind::Link,
            _ => return Err(format!("{path} exists as a special file")),
        }),
        Err(Errno::ENOENT) => None,
        Err(error) => return Err(format!("lstat {path}: {error:?}")),
    };
    if let Some(existing) = existing {
        if !request.force {
            return Err(format!("{path} already exists (use --force to replace it)"));
        }
        if existing != request.kind {
            return Err(format!(
                "{path} exists as a {}, not a {}; --force replaces only the same type",
                existing.name(),
                request.kind.name()
            ));
        }
    }

    rootfs::set_now(now_seconds()?, 0);
    let check = |result: Result<(), Errno>| result.map_err(|error| format!("{path}: {error:?}"));
    match request.kind {
        AddKind::File => {
            if existing.is_some() {
                check(rootfs::unlink(path.as_bytes()))?;
            }
            let mode = request.mode.unwrap_or(0o644);
            let mut contents = bytes.as_deref().unwrap_or_default();
            write_resident_file(path.as_bytes(), mode, request.uid, request.gid, &mut contents, &mut Vec::new())
                .map_err(|error| format!("{path}: {error}"))?;
            // A chown may clear set-ID bits, so the declared mode goes last.
            check(rootfs::chmod(path.as_bytes(), mode))?;
        }
        AddKind::Directory => {
            let mode = request.mode.unwrap_or(0o755);
            if existing.is_some() {
                check(rootfs::chown(
                    path.as_bytes(),
                    request.uid,
                    request.gid,
                    false,
                ))?;
                check(rootfs::chmod(path.as_bytes(), mode))?;
            } else {
                check(rootfs::mkdir(
                    path.as_bytes(),
                    mode,
                    request.uid,
                    request.gid,
                ))?;
            }
        }
        AddKind::Link => {
            if existing.is_some() {
                check(rootfs::unlink(path.as_bytes()))?;
            }
            let target = request.operand.expect("--symlink carries a target");
            check(rootfs::symlink(
                target.as_bytes(),
                path.as_bytes(),
                request.uid,
                request.gid,
            ))?;
        }
    }

    // Keep what the image declared about itself: its growth ceiling and its
    // metadata. Inodes keep their own timestamps.
    let capacity = rootfs::image_capacity_bytes().unwrap_or(0);
    let metadata = image_metadata()?;
    export_growing_image(capacity, None, &metadata, image_path)?.save(image_path, compressed, |_| Ok(()))
}

fn image_metadata() -> Result<Vec<u8>, String> {
    let length =
        rootfs::copy_image_metadata(None).map_err(|error| format!("image metadata: {error:?}"))?;
    let mut metadata = vec![0; length];
    if length > 0 {
        rootfs::copy_image_metadata(Some(&mut metadata))
            .map_err(|error| format!("image metadata: {error:?}"))?;
    }
    Ok(metadata)
}

/// The process has one kernel image state. Commands own it for their whole
/// run; tests run in parallel and share it, so they take the same lock.
fn image_state_guard() -> Option<std::sync::MutexGuard<'static, ()>> {
    #[cfg(test)]
    {
        Some(super::lock_image_state_for_test())
    }
    #[cfg(not(test))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Metadata, build, compress_image, read_manifest};
    use super::*;
    use runtime_core::seal;

    const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

    /// Build an image the way `vfs-image build` does, from a manifest and a
    /// source tree written into `dir`.
    fn image(dir: &Path, manifest: &str, files: &[(&str, &[u8])], abi: u32) -> PathBuf {
        let tree = dir.join("tree");
        for (path, bytes) in files {
            let host = tree.join(path);
            fs::create_dir_all(host.parent().unwrap()).unwrap();
            fs::write(host, bytes).unwrap();
        }
        let manifest_path = dir.join("image.manifest");
        fs::write(&manifest_path, manifest).unwrap();
        let entries = read_manifest(&[manifest_path.to_str().unwrap()]).unwrap();
        let metadata = serde_json::to_vec(&Metadata {
            version: 1,
            kernel_abi: abi,
            abi_snapshot_sha256: None,
            created_by: "mkrootfs build",
        })
        .unwrap();
        let bytes = {
            let _guard = super::super::lock_image_state_for_test();
            build(
                &entries,
                &tree,
                dir,
                64 << 20,
                KANDELO_REFERENCE_EPOCH_SECONDS * 1000,
                &metadata,
            )
            .unwrap()
        };
        let out = dir.join("image.kandelo-disk");
        fs::write(&out, bytes).unwrap();
        out
    }

    const MANIFEST: &str = "/etc d 0755\n\
        /etc/passwd f 0644\n\
        /usr d 0755\n\
        /usr/bin d 0755\n\
        /usr/bin/tool f 4755\n\
        /home d 0755\n\
        /home/maker d 0700 1000 1000\n\
        /readonly d 0555\n\
        /readonly/data f 0444\n\
        /bin l 0777 target=usr/bin\n\
        /tmp d 1777\n";

    fn sample_image(dir: &Path) -> PathBuf {
        image(
            dir,
            MANIFEST,
            &[
                ("etc/passwd", b"root:x:0:0\n"),
                ("usr/bin/tool", b"\0asm tool"),
                ("readonly/data", b"fixed"),
            ],
            wasm_posix_shared::ABI_VERSION,
        )
    }

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    fn table(path: &Path) -> String {
        let image = {
            let _guard = super::super::lock_image_state_for_test();
            let result = load_checked(path);
            rootfs::reset();
            result.unwrap()
        };
        crate::vfs_image_describe::describe_table_for_test(&image)
    }

    #[test]
    fn describe_table_lists_every_path_with_metadata_first() {
        let dir = tempfile::tempdir().unwrap();
        let image = sample_image(dir.path());
        let text = table(&image);
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(
            lines[0],
            format!(
                "metadata {{\"version\":1,\"kernelAbi\":{},\"createdBy\":\"mkrootfs build\"}}",
                wasm_posix_shared::ABI_VERSION
            )
        );
        assert!(
            lines[1].starts_with("type  mode  uid   gid   size  path"),
            "{}",
            lines[1]
        );
        let rows: Vec<Vec<&str>> = lines[2..]
            .iter()
            .map(|line| line.split_whitespace().collect())
            .collect();
        let paths: Vec<_> = rows.iter().map(|row| row[5]).collect();
        let mut sorted = paths.clone();
        sorted.sort();
        assert_eq!(paths, sorted);
        assert_eq!(rows[0], ["d", "0755", "0", "0", "-", "/"]);
        assert!(rows.contains(&vec!["l", "0777", "0", "0", "-", "/bin", "->", "usr/bin"]));
        assert!(rows.contains(&vec!["f", "4755", "0", "0", "9", "/usr/bin/tool"]));
        assert!(rows.contains(&vec!["d", "0700", "1000", "1000", "-", "/home/maker"]));
        assert!(rows.contains(&vec!["d", "1777", "0", "0", "-", "/tmp"]));
    }

    #[test]
    fn extract_writes_the_tree_and_a_manifest_that_rebuilds_it() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = sample_image(dir.path());
        let out = dir.path().join("out");
        run_extract(&args(&[
            image_path.to_str().unwrap(),
            out.to_str().unwrap(),
            "--manifest",
        ]))
        .unwrap();

        let mode = |path: &str| {
            fs::symlink_metadata(out.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        assert_eq!(fs::read(out.join("etc/passwd")).unwrap(), b"root:x:0:0\n");
        assert_eq!(mode("usr/bin/tool"), 0o4755);
        assert_eq!(mode("home/maker"), 0o700);
        assert_eq!(mode("tmp"), 0o1777);
        // A read-only directory still received its children.
        assert_eq!(mode("readonly"), 0o555);
        assert_eq!(fs::read(out.join("readonly/data")).unwrap(), b"fixed");
        assert_eq!(
            fs::read_link(out.join("bin")).unwrap(),
            Path::new("usr/bin")
        );

        let sidecar = fs::read_to_string(out.join(SIDECAR)).unwrap();
        assert!(
            sidecar.starts_with("/  d  0755  0  0\n/bin  l  0777  0  0  target=usr/bin\n"),
            "{sidecar}"
        );
        assert!(sidecar.contains("/home/maker  d  0700  1000  1000\n"));

        // Rebuilding from the sidecar gives back the same files: the manifest
        // carried what the host directory could not. The bytes differ, because
        // inode numbers follow the order a builder adds files in.
        let rebuilt_dir = tempfile::tempdir().unwrap();
        let manifest = rebuilt_dir.path().join("side.manifest");
        fs::rename(out.join(SIDECAR), &manifest).unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        let original = fs::read(&image_path).unwrap();
        let metadata = crate::vfs_image_describe::describe_container(&original, "original")
            .unwrap()
            .container
            .metadata
            .unwrap()
            .into_bytes();
        let rebuilt = {
            let _guard = super::super::lock_image_state_for_test();
            build(
                &entries,
                &out,
                &out,
                64 << 20,
                KANDELO_REFERENCE_EPOCH_SECONDS * 1000,
                &metadata,
            )
            .unwrap()
        };
        let without_numbers = |image: &[u8]| {
            let mut description =
                crate::vfs_image_describe::describe_container(image, "image").unwrap();
            for entry in &mut description.entries {
                entry.ino = 0;
            }
            let links: Vec<_> =
                std::mem::take(&mut description.hardlink_groups).into_values().collect();
            (serde_json::to_value(description).unwrap(), links)
        };
        assert_eq!(without_numbers(&rebuilt), without_numbers(&original));
    }

    #[test]
    fn extract_refuses_an_existing_directory_unless_forced() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = sample_image(dir.path());
        let out = dir.path().join("out");
        fs::create_dir(&out).unwrap();
        let image_arg = image_path.to_str().unwrap();
        let error = run_extract(&args(&[image_arg, out.to_str().unwrap()])).unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert!(fs::read_dir(&out).unwrap().next().is_none());
        run_extract(&args(&[image_arg, out.to_str().unwrap(), "--force"])).unwrap();
        assert_eq!(fs::read(out.join("etc/passwd")).unwrap(), b"root:x:0:0\n");
        // Forced again over its own output, every file is replaced in place.
        run_extract(&args(&[image_arg, out.to_str().unwrap(), "--force"])).unwrap();
    }

    #[test]
    fn extract_refuses_deferred_files_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = image(
            dir.path(),
            "/usr d 0755\n/usr/bin d 0755\n\
             /usr/bin/bash f 0755 lazy_url=kandelo-lazy:programs/bash/bash.wasm lazy_size=1234\n",
            &[],
            wasm_posix_shared::ABI_VERSION,
        );
        let out = dir.path().join("out");
        let error = run_extract(&args(&[
            image_path.to_str().unwrap(),
            out.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(
            error.contains("deferred") && error.contains("/usr/bin/bash"),
            "{error}"
        );
        assert!(!out.exists());
        // describe still lists the file, with the length it has when read.
        let text = table(&image_path);
        assert!(
            text.lines()
                .any(|line| line.split_whitespace().collect::<Vec<_>>()
                    == ["f", "0755", "0", "0", "1234", "/usr/bin/bash"]),
            "{text}"
        );
    }

    #[test]
    fn extract_refuses_to_overwrite_a_sidecar_from_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = image(
            dir.path(),
            "/image.kandelo-manifest f 0644\n",
            &[("image.kandelo-manifest", b"/x d 0755\n")],
            wasm_posix_shared::ABI_VERSION,
        );
        let out = dir.path().join("out");
        let image_arg = image_path.to_str().unwrap();
        let error =
            run_extract(&args(&[image_arg, out.to_str().unwrap(), "--manifest"])).unwrap_err();
        assert!(error.contains("already contains"), "{error}");
        assert!(!out.exists());
        run_extract(&args(&[image_arg, out.to_str().unwrap()])).unwrap();
        assert_eq!(fs::read(out.join(SIDECAR)).unwrap(), b"/x d 0755\n");
    }

    #[test]
    fn add_edits_in_place_and_keeps_what_the_image_declared() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = sample_image(dir.path());
        let image_arg = image_path.to_str().unwrap();
        let before = fs::read(&image_path).unwrap();
        let source = dir.path().join("motd");
        fs::write(&source, b"hello\n").unwrap();

        run_add(&args(&[
            image_arg,
            "/etc/motd",
            "--file",
            source.to_str().unwrap(),
            "--mode",
            "0640",
            "--gid",
            "5",
        ]))
        .unwrap();
        run_add(&args(&[image_arg, "/opt", "--dir"])).unwrap();
        run_add(&args(&[
            image_arg, "/srv", "--dir", "--mode", "0750", "--uid", "7", "--gid", "8",
        ]))
        .unwrap();
        run_add(&args(&[
            image_arg,
            "/bin",
            "--symlink",
            "/usr/bin",
            "--force",
        ]))
        .unwrap();
        fs::write(&source, b"replaced\n").unwrap();
        run_add(&args(&[
            image_arg,
            "/etc/motd",
            "--file",
            source.to_str().unwrap(),
            "--force",
        ]))
        .unwrap();
        run_add(&args(&[
            image_arg,
            "/home/maker",
            "--dir",
            "--mode",
            "0750",
            "--uid",
            "1000",
            "--gid",
            "1000",
            "--force",
        ]))
        .unwrap();

        let text = table(&image_path);
        for row in [
            "f 0644 0 0 9 /etc/motd",
            "d 0755 0 0 - /opt",
            "d 0750 7 8 - /srv",
            "l 0777 0 0 - /bin -> /usr/bin",
            "d 0750 1000 1000 - /home/maker",
            "f 4755 0 0 9 /usr/bin/tool",
        ] {
            assert!(
                text.lines()
                    .any(|line| line.split_whitespace().collect::<Vec<_>>().join(" ") == row),
                "missing {row:?} in\n{text}"
            );
        }
        let after = fs::read(&image_path).unwrap();
        let kept = |bytes: &[u8]| {
            let container =
                crate::vfs_image_describe::describe_container(bytes, "image").unwrap().container;
            (container.metadata, container.growth_ceiling_bytes)
        };
        assert_eq!(kept(&after), kept(&before));
        let mut out = dir.path().join("out");
        run_extract(&args(&[image_arg, out.to_str().unwrap()])).unwrap();
        out.push("etc/motd");
        assert_eq!(fs::read(out).unwrap(), b"replaced\n");
    }

    #[test]
    fn add_keeps_a_compressed_image_compressed() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = sample_image(dir.path());
        let compressed = compress_image(&fs::read(&image_path).unwrap()).unwrap();
        fs::write(&image_path, compressed).unwrap();
        run_add(&args(&[image_path.to_str().unwrap(), "/opt", "--dir"])).unwrap();
        assert!(fs::read(&image_path).unwrap().starts_with(&ZSTD));
        assert!(
            table(&image_path)
                .lines()
                .any(|line| line.ends_with(" /opt"))
        );
    }

    #[test]
    fn add_refuses_bad_requests_without_touching_the_image() {
        let dir = tempfile::tempdir().unwrap();
        let image_path = sample_image(dir.path());
        let image_arg = image_path.to_str().unwrap();
        let before = fs::read(&image_path).unwrap();
        let source = dir.path().join("src");
        fs::write(&source, b"x").unwrap();
        let source = source.to_str().unwrap();
        for (words, expected) in [
            (vec!["/etc/passwd", "--file", source], "already exists"),
            (
                vec!["/etc", "--file", source, "--force"],
                "exists as a directory, not a regular file",
            ),
            (
                vec!["/missing/x", "--dir"],
                "parent directory does not exist: /missing",
            ),
            (
                vec!["/etc/passwd/x", "--dir"],
                "parent is not a directory: /etc/passwd",
            ),
            (vec!["relative", "--dir"], "canonical absolute path"),
            (vec!["/a//b", "--dir"], "canonical absolute path"),
            (vec!["/", "--dir"], "canonical absolute path"),
            (vec!["/x"], "pass one of --file, --dir or --symlink"),
            (vec!["/x", "--dir", "--symlink", "/y"], "mutually exclusive"),
            (
                vec!["/x", "--symlink", "/y", "--mode", "0644"],
                "always 0777",
            ),
            (vec!["/x", "--dir", "--mode", "0o9"], "octal"),
            (
                vec!["/x", "--dir", "--uid", "-1"],
                "--uid expects a decimal number",
            ),
            (
                vec!["/x", "--file", "/nonexistent/source"],
                "/nonexistent/source",
            ),
            (
                vec!["/x", "--dir", "--bogus"],
                "unknown or repeated option --bogus",
            ),
        ] {
            let mut all = vec![image_arg];
            all.extend(words.iter().copied());
            let error = run_add(&args(&all)).unwrap_err();
            assert!(error.contains(expected), "{words:?}: {error}");
            assert!(
                fs::read(&image_path).unwrap() == before,
                "{words:?} changed the image"
            );
        }
        let missing = dir.path().join("missing.kandelo-disk");
        let error = run_add(&args(&[missing.to_str().unwrap(), "/x", "--dir"])).unwrap_err();
        assert!(error.contains("missing.kandelo-disk"), "{error}");
    }

    #[test]
    fn verbs_name_an_image_for_another_kernel_abi_as_stale() {
        let dir = tempfile::tempdir().unwrap();
        let declared = wasm_posix_shared::ABI_VERSION - 1;
        let image_path = image(dir.path(), "/etc d 0755\n", &[], declared);
        let out = dir.path().join("out");
        let error = run_extract(&args(&[
            image_path.to_str().unwrap(),
            out.to_str().unwrap(),
        ]))
        .unwrap_err();
        assert!(
            error.contains(&format!("kernel ABI {declared}"))
                && error.contains(&format!("reads ABI {}", wasm_posix_shared::ABI_VERSION))
                && error.contains("stale"),
            "{error}"
        );
        assert!(!out.exists());
        let not_image = dir.path().join("not-an-image");
        fs::write(&not_image, b"plain text").unwrap();
        let error =
            run_extract(&args(&[not_image.to_str().unwrap(), out.to_str().unwrap()])).unwrap_err();
        assert!(error.contains("not a valid VFS image"), "{error}");
    }

    /// Two archives in one sealed cohort, as the image module writes them.
    fn sealed_cohort_image(mut edit: impl FnMut(&mut [u8])) -> Vec<u8> {
        let _guard = super::super::lock_image_state_for_test();
        let output = std::env::temp_dir().join("image");
        super::super::begin(&output).unwrap();
        rootfs::mkdir(b"/opt", 0o755, 0, 0).unwrap();
        for (archive_id, name) in [(3u32, "tools"), (4, "docs")] {
            rootfs::declare_archive(archive_id, 8_000_000).unwrap();
            let uri = format!("kandelo-lazy:{name}.zip");
            rootfs::set_archive_source(archive_id, uri.as_bytes(), &[7; 32]).unwrap();
            let descriptor = format!("{{\"url\":\"https://example.invalid/{name}.zip\"}}");
            let payload = seal::encode_ref(&seal::ArchivePayloadRef {
                descriptor: descriptor.as_bytes(),
                seal: seal::SealStateRef::Pending {
                    id: b"shell",
                    member: name.as_bytes(),
                    expected_count: 2,
                },
            })
            .unwrap();
            rootfs::set_archive_payload(archive_id, &payload).unwrap();
            rootfs::insert_lazy_file(
                format!("/opt/{name}").as_bytes(),
                archive_id,
                format!("members/{name}").as_bytes(),
                10,
                0o644,
                0,
                0,
                0,
                b"",
                b"",
                b"",
            )
            .unwrap();
        }
        let declared = rootfs::archive_payloads().unwrap();
        for (archive_id, mut payload) in seal::seal_cohorts(&declared).unwrap() {
            edit(&mut payload);
            rootfs::set_archive_payload(archive_id, &payload).unwrap();
        }
        let image = super::super::export_image(64 << 20, None, b"", &output).unwrap().bytes();
        rootfs::reset();
        image
    }

    #[test]
    fn verbs_refuse_a_tampered_cohort_seal_before_acting() {
        let dir = tempfile::tempdir().unwrap();
        let intact = sealed_cohort_image(|_| {});
        // One byte inside the sealed descriptor, changed before the image is
        // written: every checksum in the image is right, and only the sealed
        // claim is false.
        let mut edited = 0;
        let tampered = sealed_cohort_image(|payload| {
            let host = b"https://example.invalid/tools.zip";
            if let Some(at) = payload.windows(host.len()).position(|window| window == host) {
                payload[at + "https://example.".len()] = b'x';
                edited += 1;
            }
        });
        assert_eq!(edited, 1, "the descriptor is in one archive's record");
        let image_path = dir.path().join("tampered.kandelo-disk");
        fs::write(&image_path, &tampered).unwrap();
        let image_arg = image_path.to_str().unwrap();

        let error = {
            let _guard = super::super::lock_image_state_for_test();
            let result = load_checked(&image_path);
            rootfs::reset();
            result.unwrap_err()
        };
        assert!(error.contains("EPERM"), "{error}");
        let out = dir.path().join("out");
        let error = run_extract(&args(&[image_arg, out.to_str().unwrap()])).unwrap_err();
        assert!(error.contains("EPERM"), "{error}");
        assert!(!out.exists());
        let error = run_add(&args(&[image_arg, "/etc", "--dir"])).unwrap_err();
        assert!(error.contains("EPERM"), "{error}");
        assert!(fs::read(&image_path).unwrap() == tampered);

        // The negative control: the same cohort, untampered, is described.
        // Without it, refusing every image with an archive would look the same.
        let intact_path = dir.path().join("intact.kandelo-disk");
        fs::write(&intact_path, &intact).unwrap();
        let text = table(&intact_path);
        assert!(text.contains("/opt/tools"), "{text}");
    }
}
