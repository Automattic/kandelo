//! Publication policy for a VFS image: the checks an artifact must pass before
//! it ships, expressed where the writer is rather than beside the caller.
//!
//! # Why these live here
//!
//! Three assertions guard a published image, and all three are driven from
//! `images/vfs/scripts/vfs-image-helpers.ts` as the image is serialized: runtime
//! headroom, the encoded growth ceiling, and an ABI check on every Wasm
//! artifact the image carries. They are not format work, but losing them is
//! worse than losing format work -- images are validated by being run, so a
//! product image published without its size guarantee fails somewhere
//! unrelated, days later.
//!
//! Their coverage was measured before they moved here, by disabling each CALL
//! SITE in the serializer rather than each function body: a unit test on the
//! function cannot notice the function being unwired, and unwiring is what a
//! refactor does. Headroom and capacity had exactly ONE detector each. That is
//! the argument for keeping them next to the writer: a new image path should
//! not be able to skip them by forgetting a line.
//!
//! # Why the values are `u64`
//!
//! The TypeScript checks open by validating that each limit "must be a
//! non-negative safe integer", because a JavaScript number can be -3, 1.5, or
//! 2^60. Here the type says it. Those validations have no Rust counterpart on
//! purpose -- they are not missing, they are unrepresentable.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use wasm_posix_shared::Errno;

use crate::image_reader::ImageReader;
use crate::kandelo_image_fs::{file_type, BlockSource, KandeloImageFs};
use crate::kifs_v3::ROOT_INODE;

/// What a product image must still have free when it ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Headroom {
    pub minimum_free_bytes: u64,
    pub minimum_free_inodes: u64,
}

/// A headroom verdict WITH the numbers behind it, whether or not it passed.
///
/// [`PolicyViolation`] carries numbers only on failure, which is right for a
/// gate: a passing check has nothing to report. A caller that wants to PRINT
/// the margin — "3.2 MiB free against 1 MiB required" — needs them either way,
/// and recomputing them on the other side of an ABI boundary would be a second
/// implementation of the same arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PolicyOutcome {
    pub met: bool,
    pub free_bytes: u64,
    pub required_bytes: u64,
    pub free_inodes: u64,
    pub required_inodes: u64,
}

/// A failed publication check, carrying the numbers rather than a message.
///
/// The caller formats. A `no_std` policy module that owned its own prose would
/// force one wording on every host, and the wording a build script wants
/// ("lamp.vfs lacks runtime VFS headroom") is not the one a kernel wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyViolation {
    /// The image ships with less free space than its profile requires.
    Headroom {
        free_bytes: u64,
        required_bytes: u64,
        free_inodes: u64,
        required_inodes: u64,
    },
    /// The image carries Wasm artifacts that fail the publication policy, or
    /// declares a policy for a path it does not contain. One violation lists
    /// every failing path: an image with four stale binaries should not need
    /// four builds to learn that.
    StaleWasmArtifacts { failures: Vec<String> },
    /// The image's encoded growth ceiling is not the one its product profile
    /// declares. Not a range check: an image built to grow LARGER than its
    /// profile is as wrong as one built smaller, because the profile is what
    /// the product was sized and tested against.
    Capacity { actual_bytes: u64, expected_bytes: u64 },
    /// The image states in its own metadata that it was built for a different
    /// kernel ABI than the one about to mount it.
    DeclaredAbi { declared: u32, expected: u32 },
}

impl PolicyViolation {
    /// Which limits were actually breached, so a caller can name them without
    /// re-deriving the comparison.
    pub fn breached(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        match self {
            PolicyViolation::Headroom {
                free_bytes,
                required_bytes,
                free_inodes,
                required_inodes,
            } => {
                if free_bytes < required_bytes {
                    out.push("free bytes");
                }
                if free_inodes < required_inodes {
                    out.push("free inodes");
                }
            }
            PolicyViolation::Capacity { .. } => out.push("growth ceiling"),
            PolicyViolation::StaleWasmArtifacts { .. } => out.push("wasm artifacts"),
            PolicyViolation::DeclaredAbi { .. } => out.push("declared kernel ABI"),
        }
        out
    }
}

/// Require a mounted image to still carry its declared runtime headroom.
///
/// Both limits are evaluated before returning, and both numbers ride in the
/// violation. The TypeScript original collects both failures and joins them,
/// and it is right to: telling a build "you are short on bytes", waiting for a
/// rebuild, then telling it "you are also short on inodes" wastes the slowest
/// loop in the project.
pub fn check_headroom<S: BlockSource>(
    fs: &KandeloImageFs<S>,
    headroom: &Headroom,
) -> Result<(), PolicyViolation> {
    let st = fs.statfs().map_err(|_| PolicyViolation::Headroom {
        // A statfs that cannot be read is not "zero free": it is an image whose
        // own superblock is unreadable, and reporting it as a headroom breach
        // is the truthful outcome for a publication gate. `KandeloImageFs::statfs`
        // already refuses a superblock claiming more free than total, so this
        // arm cannot be reached by a merely-full image.
        free_bytes: 0,
        required_bytes: headroom.minimum_free_bytes,
        free_inodes: 0,
        required_inodes: headroom.minimum_free_inodes,
    })?;

    let free_bytes = st.f_bfree.saturating_mul(st.f_frsize as u64);
    if free_bytes < headroom.minimum_free_bytes || st.f_ffree < headroom.minimum_free_inodes {
        return Err(PolicyViolation::Headroom {
            free_bytes,
            required_bytes: headroom.minimum_free_bytes,
            free_inodes: st.f_ffree,
            required_inodes: headroom.minimum_free_inodes,
        });
    }
    Ok(())
}

/// Require an image's encoded growth ceiling to be exactly the one its product
/// profile declares.
///
/// Equality, not a minimum. An image built to grow larger than its profile is
/// as wrong as one built smaller: the profile is the size the product was
/// tested against, and a quietly roomier image is a difference nobody reviewed.
pub fn check_capacity<S: BlockSource>(
    fs: &ImageReader<'_, S>,
    expected_bytes: u64,
) -> Result<(), PolicyViolation> {
    let actual_bytes = fs
        .capacity_bytes()
        .map_err(|_| PolicyViolation::Capacity { actual_bytes: 0, expected_bytes })?;
    if actual_bytes != expected_bytes {
        return Err(PolicyViolation::Capacity { actual_bytes, expected_bytes });
    }
    Ok(())
}

/// A per-path exception to the default artifact policy, mirroring the
/// `VfsWasmArtifactPolicy` declarations the builders already pass.
pub struct WasmArtifactDeclaration<'a> {
    pub path: &'a [u8],
    /// The artifact must be free of fork instrumentation rather than carry it.
    pub fork_instrumentation_disabled: bool,
}

/// The four bytes that open every WebAssembly module.
const WASM_MAGIC: [u8; 4] = [0x00, 0x61, 0x73, 0x6d];

/// Require every Wasm artifact in the image to match the kernel it ships with.
///
/// # Why an image-wide walk rather than a check at each write
///
/// An artifact can be written correctly and go stale afterwards -- the kernel
/// ABI moves, or a later step overwrites a file. The question this answers is
/// about the finished image, so it is asked of the finished image.
///
/// # Deferred files are skipped, and that is not a hole
///
/// A deferred entry deliberately has no bytes in the image; its identity is
/// validated at registration and materialization instead. Reading one here
/// would either fail or, worse, inspect a zero-length stub and pronounce it
/// fine. The TypeScript original skips them for the same reason.
pub fn check_wasm_artifacts<S: BlockSource>(
    fs: &ImageReader<'_, S>,
    kernel_abi: u32,
    declarations: &[WasmArtifactDeclaration<'_>],
) -> Result<(), PolicyViolation> {
    let mut failures: Vec<String> = Vec::new();

    let mut unused: Vec<usize> = (0..declarations.len()).collect();
    // Explicit stack rather than recursion: image trees are deep and this runs
    // in the kernel's Wasm stack, where a recursive walk is a crash waiting for
    // a sufficiently nested image.
    let mut stack = alloc::vec![(ROOT_INODE, Vec::<u8>::new())];
    while let Some((dir_ino, prefix)) = stack.pop() {
        let entries = match fs.read_dir(dir_ino) {
            Ok(entries) => entries,
            Err(_) => {
                failures.push(format!(
                    "{}: directory cannot be read while inspecting artifacts",
                    String::from_utf8_lossy(&prefix)
                ));
                continue;
            }
        };
        for entry in entries {
            let mut path = prefix.clone();
            path.push(b'/');
            path.extend_from_slice(&entry.name);

            let st = match fs.stat(entry.inode) {
                Ok(st) => st,
                Err(_) => {
                    failures.push(format!(
                        "{}: cannot stat while inspecting artifacts",
                        String::from_utf8_lossy(&path)
                    ));
                    continue;
                }
            };
            if file_type(st.mode) == 0x4000 {
                stack.push((entry.inode, path));
                continue;
            }
            if file_type(st.mode) != 0x8000 {
                continue;
            }

            let declared = declarations.iter().position(|d| d.path == path.as_slice());
            if let Some(index) = declared {
                unused.retain(|&i| i != index);
            }
            if fs.deferred_file(entry.inode).is_some() {
                continue;
            }

            let mut bytes = Vec::new();
            if bytes.try_reserve(st.size as usize).is_err() {
                failures.push(format!(
                    "{}: artifact too large to inspect",
                    String::from_utf8_lossy(&path)
                ));
                continue;
            }
            bytes.resize(st.size as usize, 0u8);
            if fs.read_at(entry.inode, 0, &mut bytes).is_err() {
                failures.push(format!(
                    "{}: cannot read while inspecting artifacts",
                    String::from_utf8_lossy(&path)
                ));
                continue;
            }

            if bytes.len() < 4 || bytes[..4] != WASM_MAGIC {
                if declared.is_some() {
                    failures.push(format!(
                        "{}: declared Wasm artifact policy names a non-Wasm file",
                        String::from_utf8_lossy(&path)
                    ));
                }
                continue;
            }

            let disabled = declared
                .map(|i| declarations[i].fork_instrumentation_disabled)
                .unwrap_or(false);
            let policy = wasm_artifact::ArtifactPolicy {
                expected_abi: Some(kernel_abi),
                expected_abi_contract_digest: None,
                required_exports: &[],
                forbidden_exports: &[],
                forbid_fork_instrumentation: disabled,
                fork_contract: wasm_artifact::policy::ForkContractCheck::Skip,
            };
            let report = wasm_artifact::describe_artifact_policy_failures(&bytes, &policy);
            for failure in report.failures {
                failures.push(format!("{}: {failure}", String::from_utf8_lossy(&path)));
            }
        }
    }

    for index in unused {
        failures.push(format!(
            "{}: declared Wasm artifact policy did not match a materialized regular file",
            String::from_utf8_lossy(declarations[index].path)
        ));
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(PolicyViolation::StaleWasmArtifacts { failures })
    }
}

/// The kernel ABI an image DECLARES about itself, or `None` when it declares
/// none.
///
/// # Why this scans instead of parsing
///
/// `kandelo_image_fs::metadata_span` hands back the metadata section as opaque
/// bytes, and says why: the section is JSON with a deliberately OPEN shape, so
/// a reader that parsed it into a struct and re-serialized would silently drop
/// every field it did not know about. That argument is about a PARSER. It is
/// not an argument against reading one number.
///
/// The same comment's second reason — "teaching the kernel crate to parse JSON
/// to read three fields it does not act on would buy a parser's attack surface
/// for nothing" — turns on *does not act on*, and that is what changes here.
/// The kernel now acts on exactly one of those fields, so it reads exactly one
/// of them, with a bounded scan that allocates nothing, recurses nowhere, and
/// cannot consume more than the section it was handed.
///
/// # What it deliberately does NOT do
///
/// It does not validate that the section is well-formed JSON, and it does not
/// care what else the section contains. A malformed section simply declares no
/// ABI, and "declares no ABI" is already a state the caller must handle,
/// because images predating the field exist. Refusing to load an image because
/// its metadata had a stray comma would fail the machine for something no part
/// of the system reads.
///
/// # Why it tracks depth, which a substring search would not
///
/// A shipped image's metadata carries the field TWICE. `lamp.kandelo-disk` and its
/// siblings are:
///
/// ```json
/// {"version":1,"kernelAbi":44,"createdBy":"…","baseImage":{…,"kernelAbi":44}}
/// ```
///
/// The second one is the BASE image this product was derived from, and it is
/// not the claim this check is about. A first-match substring scan reads the
/// right one today only because the writer happens to emit the top-level key
/// first — so a refactor that reordered an object literal would silently point
/// the kernel's ABI gate at a different image's declaration, and nothing would
/// look wrong: a plausible wrong answer, the most dangerous kind.
///
/// So this knows enough structure to tell depth 1 from deeper: it tracks
/// braces, and it tracks strings and their escapes, because a `}` inside
/// `"createdBy"` is not a closing brace. **It still is not a parser.** It
/// validates nothing, allocates nothing, recurses nowhere, interprets no other
/// value, and a section it cannot follow simply declares no ABI.
pub fn declared_kernel_abi(metadata: &[u8]) -> Option<u32> {
    const KEY: &[u8] = b"\"kernelAbi\"";
    let mut at = 0usize;
    let mut depth: i32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    while at < metadata.len() {
        let byte = metadata[at];
        // Inside a string nothing is structural. The `continue` matters: an
        // earlier version fell through after clearing the flag, so every
        // CLOSING quote was immediately read as an opening one and the whole
        // scan ran inverted. Two tests caught it; reading the code did not.
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            at += 1;
            continue;
        }
        match byte {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            b'"' => {
                if depth == 1 && metadata[at..].starts_with(KEY) {
                    if let Some(value) = read_number_after_key(metadata, at + KEY.len()) {
                        return Some(value);
                    }
                }
                in_string = true;
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// The integer a `"key":` is followed by, or `None` when it is followed by
/// anything else — a string, a null, an object, or nothing at all.
fn read_number_after_key(metadata: &[u8], from: usize) -> Option<u32> {
    let skip_space = |cursor: &mut usize| {
        while matches!(metadata.get(*cursor), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            *cursor += 1;
        }
    };
    let mut cursor = from;
    skip_space(&mut cursor);
    if metadata.get(cursor) != Some(&b':') {
        return None;
    }
    cursor += 1;
    skip_space(&mut cursor);
    let start = cursor;
    let mut value: u32 = 0;
    while let Some(&byte) = metadata.get(cursor) {
        if !byte.is_ascii_digit() {
            break;
        }
        // A version that does not fit a u32 is not a version this kernel could
        // ever match, and saturating would turn it into one.
        value = value.checked_mul(10)?.checked_add(u32::from(byte - b'0'))?;
        cursor += 1;
    }
    if cursor == start {
        return None;
    }
    Some(value)
}

/// Refuse an image that states it was built for a different kernel ABI.
///
/// An image is a product artifact with a long life: it is built once, written
/// to `local-binaries/`, and survives every `ABI_VERSION` bump after it. So
/// "the image and the kernel disagree" is not a transport or a packaging
/// accident, it is the ordinary consequence of not rebuilding, and the ABI
/// contract says it must fail loudly rather than boot.
///
/// An image that declares NOTHING is accepted. That is not a hole: declaring
/// an ABI is what a builder does to make this check possible, and an image
/// predating the field makes no claim this could contradict. Refusing it would
/// be refusing the absence of evidence.
pub fn check_declared_abi(metadata: Option<&[u8]>, expected: u32) -> Result<(), PolicyViolation> {
    let Some(declared) = metadata.and_then(declared_kernel_abi) else {
        return Ok(());
    };
    if declared == expected {
        return Ok(());
    }
    Err(PolicyViolation::DeclaredAbi { declared, expected })
}

/// The guest paths a Kandelo-provided image must not use
/// (docs/filesystem-layout.md). Each predates the FHS layout and has a
/// documented home now.
const RETIRED_ROOTS: [&str; 7] = [
    "/data",
    "/sqlite",
    "/php-src",
    "/mysql-test",
    "/var/www",
    "/usr/etc",
    "/usr/wasm32posix",
];

const REQUIRED_DIRECTORIES: &[&str] = &[
    "/bin", "/boot", "/etc", "/etc/opt", "/lib", "/media", "/mnt", "/opt",
    "/run", "/sbin", "/srv", "/tmp",
    "/usr", "/usr/bin", "/usr/lib", "/usr/local", "/usr/sbin", "/usr/share",
    "/usr/local/bin", "/usr/local/etc", "/usr/local/games", "/usr/local/include",
    "/usr/local/lib", "/usr/local/man", "/usr/local/sbin", "/usr/local/share",
    "/usr/local/share/man", "/usr/local/share/misc", "/usr/local/src",
    "/usr/share/man", "/usr/share/misc",
    "/var", "/var/cache", "/var/lib", "/var/lib/misc", "/var/local", "/var/lock",
    "/var/log", "/var/opt", "/var/run", "/var/spool", "/var/tmp",
];

// /dev is mounted at boot. See docs/filesystem-layout.md for command gaps.
const ESSENTIAL_COMMANDS: &[&str] = &[
    "cat", "chgrp", "chmod", "chown", "cp", "date", "dd", "df", "dmesg", "echo", "false",
    "hostname", "kill", "ln", "login", "ls", "mkdir", "mknod", "more", "mv", "ps", "pwd",
    "rm", "rmdir", "sed", "sh", "stty", "sync", "true", "uname",
];

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LayoutScope {
    Product,
    GeneralPurpose,
}

pub struct LayoutMetadata {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

/// The names and metadata a layout audit reads. It never reads file
/// contents, so a deferred file is judged without being fetched.
///
/// Two trees implement it: an [`ImageReader`] (the build tools
/// auditing a finished image) and the image module's working tree (Node and
/// browser code auditing an image they composed). One rule serves both.
pub trait LayoutTree {
    /// Metadata at `path`, or `None` when it does not exist.
    fn metadata(&self, path: &[u8], follow: bool) -> Result<Option<LayoutMetadata>, Errno>;
    /// The entry names of the directory `path` names, following a final
    /// symlink as `opendir` does. `.` and `..` may be included.
    fn names(&self, path: &[u8]) -> Result<Vec<Vec<u8>>, Errno>;
}

impl<S: BlockSource> LayoutTree for ImageReader<'_, S> {
    fn metadata(&self, path: &[u8], follow: bool) -> Result<Option<LayoutMetadata>, Errno> {
        match self.resolve(path, follow).and_then(|inode| self.stat(inode)) {
            Ok(stat) => Ok(Some(LayoutMetadata { mode: stat.mode, uid: stat.uid, gid: stat.gid })),
            Err(Errno::ENOENT) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn names(&self, path: &[u8]) -> Result<Vec<Vec<u8>>, Errno> {
        let inode = self.resolve(path, true)?;
        Ok(self.read_dir(inode)?.into_iter().map(|entry| entry.name).collect())
    }
}

/// A layout audit that could not read the tree. It is never reported as a
/// missing path: an unreadable directory is not an empty one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutInspectError {
    pub path: String,
    pub errno: Errno,
}

/// Check an image against the Kandelo filesystem layout rules that names and
/// metadata can show (docs/filesystem-layout.md):
///
/// * `/usr/local` belongs to the administrator: shipped images may create
///   empty directories there but no files.
/// * `/usr` is static: no directory under it is world-writable.
/// * A command lives in `/bin` or `/usr/bin` (`/sbin` or `/usr/sbin`), not
///   both.
/// * The retired nonstandard roots are absent.
/// * Dinit has a root-owned private socket directory.
/// * An image that people start has the home directories they start in.
/// * General-purpose images contain the directory skeleton and essential commands.
///
/// Every violation is collected and returned, so one build reports them all.
pub fn layout_violations(
    tree: &impl LayoutTree,
    scope: LayoutScope,
) -> Result<Vec<String>, LayoutInspectError> {
    let mut violations = Vec::new();
    administrator_tree(tree, "/usr/local", &mut violations)?;
    static_tree(tree, "/usr", &mut violations)?;
    for (essential, ordinary) in [("/bin", "/usr/bin"), ("/sbin", "/usr/sbin")] {
        for name in entries(tree, essential)? {
            if lstat_mode(tree, &format!("{ordinary}/{name}"))?.is_some() {
                violations.push(format!("{essential}/{name} duplicates {ordinary}/{name}"));
            }
        }
    }
    for path in RETIRED_ROOTS {
        if lstat_mode(tree, path)?.is_some() {
            violations.push(format!("{path}: use the documented FHS location"));
        }
    }
    if lstat_mode(tree, "/sbin/dinit")?.is_some() {
        let directory = "/run/kandelo-services";
        match metadata(tree, directory, false)? {
            None => violations.push(format!("{directory}: Dinit needs a private runtime directory")),
            Some(stat) if stat.mode == (S_IFDIR | 0o700) && stat.uid == 0 && stat.gid == 0 => {}
            Some(_) => violations.push(format!("{directory}: expected a root-owned directory with mode 0700")),
        }
    }
    // The demo configuration is what makes the browser app start an image.
    if lstat_mode(tree, "/etc/kandelo/demo.json")?.is_some() {
        for (path, mode, owner) in [("/home", 0o755, 0), ("/home/maker", 0o755, 1000), ("/root", 0o700, 0)] {
            if !metadata(tree, path, false)?.is_some_and(|stat| {
                (stat.mode, stat.uid, stat.gid) == (S_IFDIR | mode, owner, owner)
            }) {
                violations.push(format!(
                    "{path}: expected a directory with mode {mode:04o} and owner {owner}:{owner}"
                ));
            }
        }
    }
    if scope == LayoutScope::GeneralPurpose {
        for path in REQUIRED_DIRECTORIES {
            if !metadata(tree, path, true)?.is_some_and(|stat| stat.mode & S_IFMT == S_IFDIR) {
                violations.push(format!("{path}: expected a directory"));
            }
        }
        for name in ESSENTIAL_COMMANDS {
            let path = format!("/bin/{name}");
            if !metadata(tree, &path, true)?
                .is_some_and(|stat| stat.mode & S_IFMT == S_IFREG && stat.mode & 0o111 != 0)
            {
                violations.push(format!("{path}: expected an executable essential command"));
            }
        }
    }
    Ok(violations)
}

fn metadata(
    tree: &impl LayoutTree,
    path: &str,
    follow: bool,
) -> Result<Option<LayoutMetadata>, LayoutInspectError> {
    tree.metadata(path.as_bytes(), follow)
        .map_err(|errno| LayoutInspectError { path: path.into(), errno })
}

fn lstat_mode(tree: &impl LayoutTree, path: &str) -> Result<Option<u32>, LayoutInspectError> {
    Ok(metadata(tree, path, false)?.map(|stat| stat.mode))
}

fn existing_mode(tree: &impl LayoutTree, path: &str) -> Result<u32, LayoutInspectError> {
    lstat_mode(tree, path)?.ok_or_else(|| LayoutInspectError { path: path.into(), errno: Errno::ENOENT })
}

/// The names in `path`, or none when `path` does not exist.
fn entries(tree: &impl LayoutTree, path: &str) -> Result<Vec<String>, LayoutInspectError> {
    if lstat_mode(tree, path)?.is_none() {
        return Ok(Vec::new());
    }
    let names = tree
        .names(path.as_bytes())
        .map_err(|errno| LayoutInspectError { path: path.into(), errno })?;
    Ok(names
        .into_iter()
        .filter(|name| name != b"." && name != b"..")
        .map(|name| String::from_utf8_lossy(&name).into_owned())
        .collect())
}

fn administrator_tree(
    tree: &impl LayoutTree,
    path: &str,
    violations: &mut Vec<String>,
) -> Result<(), LayoutInspectError> {
    for name in entries(tree, path)? {
        let child = format!("{path}/{name}");
        if existing_mode(tree, &child)? & S_IFMT == S_IFDIR {
            administrator_tree(tree, &child, violations)?;
        } else {
            violations.push(format!("{child}: /usr/local is reserved for the administrator"));
        }
    }
    Ok(())
}

fn static_tree(
    tree: &impl LayoutTree,
    path: &str,
    violations: &mut Vec<String>,
) -> Result<(), LayoutInspectError> {
    for name in entries(tree, path)? {
        let child = format!("{path}/{name}");
        let mode = existing_mode(tree, &child)?;
        if mode & S_IFMT == S_IFDIR {
            if mode & 0o002 != 0 {
                violations.push(format!(
                    "{child}: mutable data must not use a world-writable directory in /usr"
                ));
            }
            static_tree(tree, &child, violations)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kandelo_image_fs::unwrap_vfsi;

    /// A small `/` image built at test time by the Rust image writer; see
    /// `crate::test_fixtures::tiny_vfs` for its tree.
    fn tiny_vfs() -> &'static [u8] {
        crate::test_fixtures::tiny_vfs()
    }

    /// A finished image around a filesystem body.
    fn open_body(body: &[u8]) -> ImageReader<'static, &'static [u8]> {
        let sections = crate::vfsi_container::ContainerSections {
            lazy_json: b"",
            archive_json: None,
            metadata_json: None,
            kernel_lazy: None,
        };
        let image: &'static [u8] =
            crate::vfsi_container::wrap(body, &sections).expect("wrap").leak();
        ImageReader::open(alloc::boxed::Box::leak(alloc::boxed::Box::new(image))).expect("open")
    }

    fn mount() -> KandeloImageFs<Vec<u8>> {
        KandeloImageFs::mount(unwrap_vfsi(tiny_vfs()).expect("unwrap").to_vec()).expect("mount")
    }

    #[test]
    fn a_zero_requirement_always_passes() {
        let fs = mount();
        assert_eq!(
            check_headroom(
                &fs,
                &Headroom { minimum_free_bytes: 0, minimum_free_inodes: 0 }
            ),
            Ok(())
        );
    }

    #[test]
    fn the_fixtures_real_headroom_is_accepted() {
        let fs = mount();
        let st = fs.statfs().expect("statfs");
        let free_bytes = st.f_bfree * st.f_frsize as u64;
        // Ask for exactly what it has: the boundary must pass, not fail.
        assert_eq!(
            check_headroom(
                &fs,
                &Headroom {
                    minimum_free_bytes: free_bytes,
                    minimum_free_inodes: st.f_ffree,
                }
            ),
            Ok(()),
            "requiring exactly the free space present must pass",
        );
    }

    #[test]
    fn one_byte_beyond_the_free_space_is_refused() {
        let fs = mount();
        let st = fs.statfs().expect("statfs");
        let free_bytes = st.f_bfree * st.f_frsize as u64;
        let err = check_headroom(
            &fs,
            &Headroom { minimum_free_bytes: free_bytes + 1, minimum_free_inodes: 0 },
        )
        .expect_err("one byte too many must fail");
        assert_eq!(err.breached(), alloc::vec!["free bytes"]);
    }

    /// Both limits are reported together. A gate that surfaces one breach per
    /// rebuild costs a full image build to learn the second.
    #[test]
    fn both_breaches_are_reported_from_one_run() {
        let fs = mount();
        let st = fs.statfs().expect("statfs");
        let free_bytes = st.f_bfree * st.f_frsize as u64;
        let err = check_headroom(
            &fs,
            &Headroom {
                minimum_free_bytes: free_bytes + 1,
                minimum_free_inodes: st.f_ffree + 1,
            },
        )
        .expect_err("both limits breached");
        assert_eq!(err.breached(), alloc::vec!["free bytes", "free inodes"]);
    }

    #[test]
    fn the_encoded_growth_ceiling_is_accepted_when_it_matches() {
        let fs = open_body(unwrap_vfsi(tiny_vfs()).expect("unwrap"));
        let ceiling = fs.capacity_bytes().expect("ceiling");
        assert_eq!(check_capacity(&fs, ceiling), Ok(()));
    }

    /// Both directions, because the check is equality and a range check would
    /// pass the roomier image silently.
    #[test]
    fn a_ceiling_that_differs_either_way_is_refused() {
        let fs = open_body(unwrap_vfsi(tiny_vfs()).expect("unwrap"));
        let ceiling = fs.capacity_bytes().expect("ceiling");
        for wrong in [ceiling - 1, ceiling + 1] {
            let err = check_capacity(&fs, wrong).expect_err("mismatch must fail");
            assert_eq!(err.breached(), alloc::vec!["growth ceiling"]);
            assert_eq!(
                err,
                PolicyViolation::Capacity { actual_bytes: ceiling, expected_bytes: wrong },
                "the violation must carry both numbers so a caller can name them",
            );
        }
    }

    // The ceiling's own VALUE is pinned in `image.rs` against literals, not
    // here: a test in this module that derives its expectation from
    // `capacity_bytes` can only show the function equals itself, which
    // is exactly how two mutants of it survived the first time round.

    /// Build a small image containing the given (path, bytes) regular files.
    fn image_with(files: &[(&[u8], &[u8])]) -> ImageReader<'static, &'static [u8]> {
        use crate::kandelo_image_write::{Content, NoContent, KandeloImageConfig, KandeloImageWriter};
        let mut w = KandeloImageWriter::mkfs(KandeloImageConfig {
            size_bytes: 256 * 1024,
            max_size_bytes: None,
            growable_to_bytes: 256 * 1024,
            now_ms: 0,
        })
        .expect("mkfs");
        let root = w.root();
        for (name, bytes) in files {
            let leaf = &name[1..]; // these fixtures are all top-level
            w.create_file(root, leaf, 0o644, Content::Bytes(bytes)).expect("create");
        }
        let body = w.finish().expect("finish").to_vec(&NoContent).expect("to_vec");
        open_body(&body)
    }

    fn failures_of(err: &PolicyViolation) -> &[String] {
        match err {
            PolicyViolation::StaleWasmArtifacts { failures } => failures,
            other => panic!("expected StaleWasmArtifacts, got {other:?}"),
        }
    }

    #[test]
    fn an_image_with_no_wasm_and_no_declarations_passes() {
        let fs = image_with(&[(b"/readme", b"not a module")]);
        assert_eq!(check_wasm_artifacts(&fs, 44, &[]), Ok(()));
    }

    /// A declaration naming a path the image does not contain is a failure,
    /// not a no-op. A policy that silently matches nothing is a policy the
    /// author believes is protecting them.
    #[test]
    fn a_declaration_matching_nothing_is_refused() {
        let fs = image_with(&[(b"/readme", b"not a module")]);
        let decls = [WasmArtifactDeclaration {
            path: b"/usr/bin/absent",
            fork_instrumentation_disabled: true,
        }];
        let err = check_wasm_artifacts(&fs, 44, &decls).expect_err("must fail");
        assert_eq!(err.breached(), alloc::vec!["wasm artifacts"]);
        assert_eq!(failures_of(&err).len(), 1);
        assert!(
            failures_of(&err)[0].contains("did not match a materialized regular file"),
            "got {:?}",
            failures_of(&err)[0]
        );
    }

    #[test]
    fn a_declaration_naming_a_non_wasm_file_is_refused() {
        let fs = image_with(&[(b"/readme", b"not a module")]);
        let decls = [WasmArtifactDeclaration {
            path: b"/readme",
            fork_instrumentation_disabled: false,
        }];
        let err = check_wasm_artifacts(&fs, 44, &decls).expect_err("must fail");
        assert!(
            failures_of(&err)[0].contains("names a non-Wasm file"),
            "got {:?}",
            failures_of(&err)[0]
        );
    }

    /// Something carrying the Wasm magic but no readable structure must be
    /// reported, not skipped. This is the stale-artifact case the check exists
    /// for: a file that looks like a module to a four-byte sniff.
    #[test]
    fn a_malformed_wasm_artifact_is_reported_against_its_path() {
        let fs = image_with(&[(b"/bin-prog.wasm", b"\0asm\x01\x00\x00\x00garbage")]);
        let err = check_wasm_artifacts(&fs, 44, &[]).expect_err("must fail");
        assert!(
            failures_of(&err)[0].starts_with("/bin-prog.wasm:"),
            "the failure must name the path it came from, got {:?}",
            failures_of(&err)[0]
        );
    }

    /// The walk descends. Every fixture above puts its files at the root, and
    /// mutation testing showed that a version of this check which never
    /// recursed passed all of them -- while inspecting nothing at all in a
    /// real image, where every binary lives under /usr/bin or /bin.
    ///
    /// So the artifact here is deliberately two levels down, and the assertion
    /// is on its full path.
    #[test]
    fn a_stale_artifact_in_a_subdirectory_is_found() {
        use crate::kandelo_image_write::{Content, NoContent, KandeloImageConfig, KandeloImageWriter};
        let mut w = KandeloImageWriter::mkfs(KandeloImageConfig {
            size_bytes: 256 * 1024,
            max_size_bytes: None,
            growable_to_bytes: 256 * 1024,
            now_ms: 0,
        })
        .expect("mkfs");
        let root = w.root();
        let usr = w.mkdir(root, b"usr", 0o755).expect("mkdir /usr");
        let bin = w.mkdir(usr, b"bin", 0o755).expect("mkdir /usr/bin");
        w.create_file(bin, b"prog.wasm", 0o755, Content::Bytes(b"\0asm\x01\x00\x00\x00garbage"))
            .expect("create");
        let body = w.finish().expect("finish").to_vec(&NoContent).expect("to_vec");
        let fs = open_body(&body);

        let err = check_wasm_artifacts(&fs, 44, &[]).expect_err("a stale nested artifact must fail");
        assert!(
            failures_of(&err)[0].starts_with("/usr/bin/prog.wasm:"),
            "the walk must reach nested paths and name them in full, got {:?}",
            failures_of(&err)[0]
        );
    }

    /// Every failing path is reported from ONE run. An image with several
    /// stale binaries should not cost several image builds to diagnose.
    #[test]
    fn every_failure_is_collected_from_one_run() {
        let fs = image_with(&[
            (b"/a.wasm", b"\0asm\x01\x00\x00\x00garbage"),
            (b"/b.wasm", b"\0asm\x01\x00\x00\x00garbage"),
        ]);
        let decls = [WasmArtifactDeclaration {
            path: b"/absent",
            fork_instrumentation_disabled: false,
        }];
        let err = check_wasm_artifacts(&fs, 44, &decls).expect_err("must fail");
        assert_eq!(
            failures_of(&err).len(),
            3,
            "two bad artifacts plus one unmatched declaration, got {:?}",
            failures_of(&err)
        );
    }

    #[test]
    fn an_inode_breach_alone_is_refused() {
        let fs = mount();
        let st = fs.statfs().expect("statfs");
        let err = check_headroom(
            &fs,
            &Headroom { minimum_free_bytes: 0, minimum_free_inodes: st.f_ffree + 1 },
        )
        .expect_err("inode shortfall must fail");
        assert_eq!(err.breached(), alloc::vec!["free inodes"]);
    }
    #[test]
    fn reads_the_abi_an_image_declares() {
        assert_eq!(
            declared_kernel_abi(br#"{"version":1,"kernelAbi":44,"createdBy":"a test"}"#),
            Some(44)
        );
    }

    #[test]
    fn tolerates_the_whitespace_a_pretty_printer_leaves() {
        assert_eq!(
            declared_kernel_abi(b"{\n  \"kernelAbi\" :  44 ,\n  \"version\": 1\n}"),
            Some(44)
        );
    }

    #[test]
    fn an_image_that_declares_nothing_declares_nothing() {
        assert_eq!(declared_kernel_abi(br#"{"version":1}"#), None);
        assert_eq!(declared_kernel_abi(b""), None);
        // The key present with a non-numeric value is the same answer: this
        // reads a number or it reads nothing, and it never guesses one.
        assert_eq!(declared_kernel_abi(br#"{"kernelAbi":"44"}"#), None);
        assert_eq!(declared_kernel_abi(br#"{"kernelAbi":null}"#), None);
    }

    #[test]
    fn a_derived_product_declares_the_field_twice_and_only_one_is_its_own() {
        // The real shape of lamp/wordpress/nginx: the image's own claim, and
        // the base image it was derived from. Nine shipped images carry this.
        let real = br#"{"version":1,"kernelAbi":44,"createdBy":"x","baseImage":{"sha256":"ab","bytes":7,"kernelAbi":43}}"#;
        assert_eq!(declared_kernel_abi(real), Some(44));
    }

    #[test]
    fn the_nested_declaration_does_not_win_by_coming_first() {
        // THE REASON THIS SCANS WITH DEPTH. A first-match substring search
        // reads the right key in the shape above only because the writer emits
        // it first. Reorder the object literal -- a refactor, not a format
        // change -- and the gate would silently compare the kernel against a
        // DIFFERENT image's declaration, with nothing looking wrong.
        let reordered = br#"{"baseImage":{"sha256":"ab","kernelAbi":43},"version":1,"kernelAbi":44}"#;
        assert_eq!(declared_kernel_abi(reordered), Some(44));
    }

    #[test]
    fn a_brace_inside_a_string_is_not_a_brace() {
        // `createdBy` is free text written by a build script. Counting depth
        // without knowing where strings are would put this key at depth 2.
        let braced = br#"{"createdBy":"images/vfs/scripts/{save}","kernelAbi":44}"#;
        assert_eq!(declared_kernel_abi(braced), Some(44));
        // And the same with an escaped quote, so the string does not "end"
        // early and unbalance everything after it.
        let escaped = br#"{"createdBy":"a\"}b","kernelAbi":44}"#;
        assert_eq!(declared_kernel_abi(escaped), Some(44));
    }

    #[test]
    fn an_image_that_only_names_its_bases_abi_declares_none_of_its_own() {
        // Not the same as declaring 43. The image makes no claim about itself,
        // and inheriting its base's would be inventing one.
        let nested_only = br#"{"version":1,"baseImage":{"kernelAbi":43}}"#;
        assert_eq!(declared_kernel_abi(nested_only), None);
        assert_eq!(check_declared_abi(Some(nested_only), 44), Ok(()));
    }

    #[test]
    fn a_similarly_named_key_is_not_this_key() {
        // Scanning for a substring would match `notKernelAbi` and
        // `kernelAbiExpected`; the quotes are what make the key a key.
        assert_eq!(declared_kernel_abi(br#"{"notkernelAbi":9}"#), None);
        assert_eq!(declared_kernel_abi(br#"{"kernelAbiExpected":9}"#), None);
    }

    #[test]
    fn a_version_too_large_for_a_u32_is_not_silently_clamped() {
        // Saturating would turn an impossible declaration into u32::MAX, which
        // is a number a kernel could in principle equal.
        assert_eq!(declared_kernel_abi(br#"{"kernelAbi":99999999999}"#), None);
    }

    #[test]
    fn an_agreeing_declaration_passes_and_a_disagreeing_one_does_not() {
        assert_eq!(check_declared_abi(Some(br#"{"kernelAbi":44}"#), 44), Ok(()));
        assert_eq!(
            check_declared_abi(Some(br#"{"kernelAbi":43}"#), 44),
            Err(PolicyViolation::DeclaredAbi { declared: 43, expected: 44 })
        );
    }

    #[test]
    fn absence_of_a_declaration_is_not_a_violation() {
        // An image predating the field makes no claim this can contradict.
        assert_eq!(check_declared_abi(None, 44), Ok(()));
        assert_eq!(check_declared_abi(Some(br#"{"version":1}"#), 44), Ok(()));
    }

    #[test]
    fn the_violation_names_the_limit_it_breached() {
        let err = check_declared_abi(Some(br#"{"kernelAbi":1}"#), 44).expect_err("mismatch");
        assert_eq!(err.breached(), alloc::vec!["declared kernel ABI"]);
    }

    /// Build an image from directories (mode given) and regular files.
    fn layout_image(dirs: &[(&str, u32)], files: &[&str], links: &[(&str, &str)]) -> ImageReader<'static, &'static [u8]> {
        use crate::kandelo_image_write::{Content, NoContent, KandeloImageConfig, KandeloImageWriter};
        let mut w = KandeloImageWriter::mkfs(KandeloImageConfig {
            size_bytes: 512 * 1024,
            max_size_bytes: None,
            growable_to_bytes: 512 * 1024,
            now_ms: 0,
        })
        .expect("mkfs");
        let mut inos: alloc::collections::BTreeMap<String, u32> = alloc::collections::BTreeMap::new();
        inos.insert(String::new(), w.root());
        let split = |path: &str| {
            let (parent, leaf) = path.rsplit_once('/').unwrap();
            (String::from(parent), String::from(leaf))
        };
        for (path, mode) in dirs {
            let (parent, leaf) = split(path);
            let ino = w.mkdir(inos[&parent], leaf.as_bytes(), *mode).expect("mkdir");
            inos.insert(String::from(*path), ino);
        }
        for path in files {
            let (parent, leaf) = split(path);
            w.create_file(inos[&parent], leaf.as_bytes(), 0o755, Content::Bytes(b"x")).expect("create");
        }
        for (path, target) in links {
            let (parent, leaf) = split(path);
            w.symlink(inos[&parent], leaf.as_bytes(), target.as_bytes()).expect("symlink");
        }
        let body = w.finish().expect("finish").to_vec(&NoContent).expect("to_vec");
        open_body(&body)
    }

    const STANDARD_DIRS: &[(&str, u32)] = &[
        ("/bin", 0o755),
        ("/sbin", 0o755),
        ("/usr", 0o755),
        ("/usr/bin", 0o755),
        ("/usr/sbin", 0o755),
        ("/usr/local", 0o755),
        ("/usr/local/bin", 0o755),
        ("/var", 0o755),
        ("/var/games", 0o755),
        ("/var/games/quake", 0o777),
        ("/tmp", 0o1777),
    ];

    #[test]
    fn a_standard_tree_with_empty_administrator_directories_passes() {
        let fs = layout_image(STANDARD_DIRS, &["/bin/sh", "/usr/bin/vim"], &[("/usr/bin/vi", "vim")]);
        assert_eq!(layout_violations(&fs, LayoutScope::Product), Ok(Vec::new()));
    }

    #[test]
    fn every_violation_is_reported_from_one_run() {
        let mut dirs = STANDARD_DIRS.to_vec();
        dirs.extend([("/usr/share", 0o755), ("/usr/share/quake", 0o777), ("/var/www", 0o755)]);
        let fs = layout_image(
            &dirs,
            &["/bin/cat", "/usr/bin/cat", "/usr/local/bin/editor", "/sbin/init"],
            &[("/usr/sbin/init", "/sbin/init")],
        );
        assert_eq!(
            layout_violations(&fs, LayoutScope::Product),
            Ok(alloc::vec![
                String::from("/usr/local/bin/editor: /usr/local is reserved for the administrator"),
                String::from("/usr/share/quake: mutable data must not use a world-writable directory in /usr"),
                String::from("/bin/cat duplicates /usr/bin/cat"),
                String::from("/sbin/init duplicates /usr/sbin/init"),
                String::from("/var/www: use the documented FHS location"),
            ]),
        );
    }

    #[test]
    fn every_retired_root_is_refused() {
        for root in RETIRED_ROOTS {
            // Create the root and its parents as ordinary directories.
            let mut dirs = Vec::new();
            for (at, _) in root.match_indices('/').skip(1) {
                dirs.push((&root[..at], 0o755));
            }
            dirs.push((root, 0o755));
            let fs = layout_image(&dirs, &[], &[]);
            assert_eq!(
                layout_violations(&fs, LayoutScope::Product),
                Ok(alloc::vec![alloc::format!("{root}: use the documented FHS location")]),
            );
        }
    }

    /// A tree that fails to answer is an error, never "absent".
    struct Unreadable;
    impl LayoutTree for Unreadable {
        fn metadata(&self, _path: &[u8], _follow: bool) -> Result<Option<LayoutMetadata>, Errno> {
            Err(Errno::EIO)
        }
        fn names(&self, _path: &[u8]) -> Result<Vec<Vec<u8>>, Errno> {
            Err(Errno::EIO)
        }
    }

    #[test]
    fn an_unreadable_tree_is_an_error_not_an_empty_one() {
        assert_eq!(
            layout_violations(&Unreadable, LayoutScope::Product),
            Err(LayoutInspectError { path: String::from("/usr/local"), errno: Errno::EIO }),
        );
    }
}
