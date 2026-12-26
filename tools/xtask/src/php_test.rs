//! `xtask php-test`: prepare PHP's PHPT suite for Kandelo.
//!
//! - `prepare-fixtures <php-src> <fixture-root>` applies Kandelo's test-fixture
//!   maintenance ([`fixtures::prepare`]) to a php-src tree. The upstream PHPT
//!   harness runs it on its own copy of the source.
//! - `stage <stage-dir> --runtime <runtime.json> [--print-fingerprint]` stages
//!   the inputs `images/vfs/scripts/build-php-test-vfs-image.sh` composes into
//!   `php-test.kandelo-disk`: the PHP extensions under `extensions/`, the PHPT
//!   directories and their support files under `phpt/`, one file per scalar
//!   input (`base-path`, `php-path`, `xtask-path`, `maximum-bytes`, and
//!   `fpm-path` and `icu-path` when present) and `metadata.json` with the
//!   input fingerprint. `--print-fingerprint` prints only the fingerprint.
//!
//! `runtime.json` names the PHP artifacts and the base rootfs image. The
//! TypeScript binary resolver produces it (`scripts/php-test-runtime-json.ts`).
//!
//! The PHPT tree is staged from a private copy of php-src with the fixtures
//! prepared, so neither a local checkout nor the shared source cache is ever
//! modified.

mod fixtures;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: xtask php-test prepare-fixtures <php-src> <fixture-root>\n       \
                     xtask php-test stage <stage-dir> --runtime <runtime.json> [--print-fingerprint]";
const DEFAULT_FS_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const SKIPPED_NAMES: [&str; 3] = [".git", ".deps", ".libs"];

pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("prepare-fixtures") => {
            let rest: Vec<String> = args.collect();
            let [source, fixtures] = rest.as_slice() else { return Err(USAGE.into()) };
            fixtures::prepare(Path::new(source), Path::new(fixtures))
        }
        Some("stage") => run_stage(args.collect()),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

/// The PHP artifacts and base image the stage composes, as resolved by the
/// TypeScript binary resolver.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Runtime {
    php_path: PathBuf,
    php_fpm_path: Option<PathBuf>,
    extensions: BTreeMap<String, PathBuf>,
    icu_data: Option<IcuData>,
    rootfs_path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IcuData {
    artifact: String,
    guest_path: String,
    host_path: PathBuf,
    mode: u32,
}

fn run_stage(args: Vec<String>) -> Result<(), String> {
    let mut stage = None;
    let mut runtime = None;
    let mut print_fingerprint = false;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--runtime" => runtime = Some(PathBuf::from(it.next().ok_or(USAGE)?)),
            "--print-fingerprint" => print_fingerprint = true,
            _ if arg.starts_with('-') => return Err(format!("unknown option {arg}\n{USAGE}")),
            _ if stage.is_none() => stage = Some(PathBuf::from(arg)),
            _ => return Err(USAGE.into()),
        }
    }
    let runtime_path = runtime.ok_or(USAGE)?;
    let raw = fs::read_to_string(&runtime_path)
        .map_err(|e| format!("read {}: {e}", runtime_path.display()))?;
    let runtime: Runtime =
        serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", runtime_path.display()))?;

    let repo = crate::repo_root();
    let fixture_root = repo.join("tests/php-fixtures");
    let source_root = match std::env::var_os("PHP_SOURCE_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => crate::package_source::tree("php", Some(&repo.join("packages/registry/php/php-src")))?,
    };
    let maximum_bytes = match std::env::var("PHP_TEST_VFS_MAX_BYTES") {
        Ok(value) => parse_maximum_bytes(&value)?,
        Err(std::env::VarError::NotPresent) => DEFAULT_FS_MAX_BYTES,
        Err(error) => return Err(format!("PHP_TEST_VFS_MAX_BYTES: {error}")),
    };
    let fingerprint = fingerprint(&repo, &source_root, &fixture_root, &runtime, maximum_bytes)?;
    if print_fingerprint {
        println!("{fingerprint}");
        return Ok(());
    }
    let stage = stage.ok_or(USAGE)?;

    let extension_tree = stage.join("extensions");
    fs::create_dir(&extension_tree).map_err(|e| format!("create {}: {e}", extension_tree.display()))?;
    for (name, path) in &runtime.extensions {
        let valid_name = !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'));
        if !valid_name || file_size(path)? == 0 {
            return Err(format!("PHP extension input is invalid: {name}"));
        }
        let output = extension_tree.join(format!("{name}.so"));
        fs::copy(path, &output).map_err(|e| format!("copy {} to {}: {e}", path.display(), output.display()))?;
        set_mode(&output, 0o755)?;
    }
    if file_size(&runtime.php_path)? == 0 {
        return Err("PHP executable input is empty".into());
    }
    let xtask = std::env::current_exe().map_err(|e| format!("locate the running xtask: {e}"))?;
    let mut inputs = vec![
        ("base-path", absolute(&runtime.rootfs_path)?),
        ("php-path", absolute(&runtime.php_path)?),
        ("xtask-path", xtask),
        ("maximum-bytes", PathBuf::from(maximum_bytes.to_string())),
    ];
    if let Some(fpm) = &runtime.php_fpm_path {
        inputs.push(("fpm-path", absolute(fpm)?));
    }
    if let Some(icu) = &runtime.icu_data {
        inputs.push(("icu-path", absolute(&icu.host_path)?));
    }
    for (name, value) in inputs {
        let path = stage.join(name);
        fs::write(&path, value.as_os_str().as_bytes()).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    let count = prepare_tests(&source_root, &fixture_root, &stage.join("phpt"))?;
    println!("Staged {count} PHP test and fixture files");

    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Metadata<'a> {
        version: u32,
        fingerprint: &'a str,
        generated_at: String,
    }
    let metadata = Metadata { version: 1, fingerprint: &fingerprint, generated_at: iso_timestamp_now() };
    let path = stage.join("metadata.json");
    let text = serde_json::to_string_pretty(&metadata).map_err(|e| e.to_string())? + "\n";
    fs::write(&path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

fn parse_maximum_bytes(value: &str) -> Result<u64, String> {
    value
        .parse::<u64>()
        .ok()
        .filter(|bytes| !value.starts_with('+') && *bytes <= MAX_SAFE_INTEGER)
        .ok_or_else(|| "PHP_TEST_VFS_MAX_BYTES must be a non-negative safe integer".to_string())
}

fn file_size(path: &Path) -> Result<u64, String> {
    Ok(fs::metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?.len())
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("resolve {}: {e}", path.display()))
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn mode_of(metadata: &fs::Metadata) -> u32 {
    metadata.permissions().mode() & 0o7777
}

/// The entry names of `dir`, sorted bytewise, so directory order never
/// affects the result.
fn sorted_names(dir: &Path) -> Result<Vec<OsString>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        names.push(entry.map_err(|e| format!("read {}: {e}", dir.display()))?.file_name());
    }
    names.sort();
    Ok(names)
}

fn skipped(name: &[u8]) -> bool {
    SKIPPED_NAMES.iter().any(|skip| skip.as_bytes() == name)
}

// ---------------------------------------------------------------------------
// Fingerprint
// ---------------------------------------------------------------------------

/// The image inputs' fingerprint. The upstream PHPT harness compares it with
/// the image's `.meta.json` to decide whether the image is current.
fn fingerprint(
    repo: &Path,
    source_root: &Path,
    fixture_root: &Path,
    runtime: &Runtime,
    maximum_bytes: u64,
) -> Result<String, String> {
    let mut hash = Sha256::new();
    hash.update(format!("php-test-vfs-v5\0max={maximum_bytes}\0"));
    hash_input_path(&mut hash, "builder", Some(&repo.join("tools/xtask/src/php_test.rs")))?;
    hash_input_path(&mut hash, "fixture-preparation", Some(&repo.join("tools/xtask/src/php_test")))?;
    for path in [
        "images/vfs/scripts/build-php-test-vfs-image.sh",
        "scripts/php-test-runtime.ts",
        "scripts/php-test-runtime-json.ts",
        "images/vfs/manifests/products/php-test.kandelo-manifest",
        "tools/xtask/src/vfs_image_build.rs",
        "tools/xtask/src/vfs_image_build",
        "crates/runtime-core/src",
        "Cargo.lock",
    ] {
        hash_input_path(&mut hash, path, Some(&repo.join(path)))?;
    }
    hash_input_path(&mut hash, "source", Some(source_root))?;
    hash_input_path(&mut hash, "fixtures", Some(fixture_root))?;
    hash_input_path(&mut hash, "rootfs", Some(&runtime.rootfs_path))?;
    hash_artifact(&mut hash, "php", Some(&runtime.php_path))?;
    hash_artifact(&mut hash, "php-fpm", runtime.php_fpm_path.as_deref())?;
    for (name, path) in &runtime.extensions {
        hash_artifact(&mut hash, &format!("extension-{name}"), Some(path))?;
    }
    hash_artifact(&mut hash, "intl-icu-data", runtime.icu_data.as_ref().map(|icu| icu.host_path.as_path()))?;
    if let Some(icu) = &runtime.icu_data {
        hash.update(format!("runtime-contract\0{}\0{}\0{}\0", icu.artifact, icu.guest_path, icu.mode));
    }
    Ok(crate::util::hex(&hash.finalize()))
}

/// Hash an artifact by its real path, so a resolver symlink and its target
/// hash alike.
fn hash_artifact(hash: &mut Sha256, label: &str, path: Option<&Path>) -> Result<(), String> {
    let real = match path {
        Some(path) if path.exists() => {
            Some(fs::canonicalize(path).map_err(|e| format!("resolve {}: {e}", path.display()))?)
        }
        other => other.map(Path::to_path_buf),
    };
    hash_input_path(hash, label, real.as_deref())
}

/// Hash a labelled file tree: each entry's relative path, mode and kind, a
/// symlink's target and a file's bytes, in sorted order.
fn hash_input_path(hash: &mut Sha256, label: &str, path: Option<&Path>) -> Result<(), String> {
    hash.update(format!("input\0{label}\0"));
    let Some(root) = path.filter(|path| path.exists()) else {
        hash.update("missing\0");
        return Ok(());
    };
    hash_tree_entry(hash, root, root)
}

fn hash_tree_entry(hash: &mut Sha256, root: &Path, current: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(current).map_err(|e| format!("stat {}: {e}", current.display()))?;
    let rel = current.strip_prefix(root).unwrap_or(current);
    let rel = if rel.as_os_str().is_empty() { Path::new(".") } else { rel };
    hash.update(rel.as_os_str().as_bytes());
    hash.update(format!("\0{}\0", mode_of(&metadata)));
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(current).map_err(|e| format!("readlink {}: {e}", current.display()))?;
        hash.update("link\0");
        hash.update(target.as_os_str().as_bytes());
        hash.update("\0");
    } else if file_type.is_dir() {
        hash.update("dir\0");
        for name in sorted_names(current)? {
            if !skipped(name.as_bytes()) {
                hash_tree_entry(hash, root, &current.join(name))?;
            }
        }
    } else if file_type.is_file() {
        hash.update("file\0");
        let bytes = fs::read(current).map_err(|e| format!("read {}: {e}", current.display()))?;
        hash.update(bytes);
    } else {
        hash.update("unsupported\0");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// PHPT selection
// ---------------------------------------------------------------------------

/// Copy php-src, prepare its fixtures and stage its PHPT tree into `mount`.
/// Returns the number of files and symlinks staged.
fn prepare_tests(source: &Path, fixture_root: &Path, mount: &Path) -> Result<usize, String> {
    let staging = tempfile::Builder::new()
        .prefix("kandelo-php-vfs-source-")
        .tempdir()
        .map_err(|e| format!("create a php-src staging directory: {e}"))?;
    let php_src = staging.path().join("php-src");
    copy_source_tree(source, &php_src)?;
    fixtures::prepare(&php_src, fixture_root)?;
    let count = stage_phpt_tree(&php_src, mount)?;
    staging.close().map_err(|e| format!("remove the php-src staging directory: {e}"))?;
    Ok(count)
}

/// Copy a source tree without `.git`, `.deps` and `.libs`, keeping modes and
/// copying symlinks as they are.
fn copy_source_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = fs::metadata(source).map_err(|e| format!("stat {}: {e}", source.display()))?;
    if !metadata.is_dir() {
        return Err(format!("PHP source {} is not a directory", source.display()));
    }
    copy_tree_entry(source, destination, &metadata)
}

fn copy_tree_entry(source: &Path, destination: &Path, metadata: &fs::Metadata) -> Result<(), String> {
    let file_type = metadata.file_type();
    if file_type.is_dir() {
        fs::create_dir(destination).map_err(|e| format!("create {}: {e}", destination.display()))?;
        for name in sorted_names(source)? {
            if skipped(name.as_bytes()) {
                continue;
            }
            let child = source.join(&name);
            let child_metadata =
                fs::symlink_metadata(&child).map_err(|e| format!("stat {}: {e}", child.display()))?;
            copy_tree_entry(&child, &destination.join(&name), &child_metadata)?;
        }
        set_mode(destination, mode_of(metadata))
    } else if file_type.is_file() {
        fs::copy(source, destination)
            .map_err(|e| format!("copy {} to {}: {e}", source.display(), destination.display()))?;
        set_mode(destination, mode_of(metadata))
    } else if file_type.is_symlink() {
        let target = fs::read_link(source).map_err(|e| format!("readlink {}: {e}", source.display()))?;
        std::os::unix::fs::symlink(&target, destination)
            .map_err(|e| format!("symlink {}: {e}", destination.display()))
    } else {
        Err(format!("cannot copy {}: not a file, directory or symlink", source.display()))
    }
}

/// Stage every PHPT directory and the support files in their test ancestors
/// from the prepared tree `php_src` into `mount`.
fn stage_phpt_tree(php_src: &Path, mount: &Path) -> Result<usize, String> {
    let phpt_dirs = collect_phpt_dirs(php_src)?;
    let support_dirs = collect_phpt_support_dirs(php_src, &phpt_dirs)?;
    fs::DirBuilder::new()
        .recursive(true)
        .create(mount)
        .map_err(|e| format!("create {}: {e}", mount.display()))?;
    let mut count = 0;
    for dir in &phpt_dirs {
        count += stage_test_tree(php_src, dir, &mount.join(relative(php_src, dir)))?;
    }
    for dir in &support_dirs {
        count += copy_support_files(php_src, dir, mount)?;
    }
    Ok(count)
}

fn relative<'a>(root: &Path, path: &'a Path) -> &'a Path {
    path.strip_prefix(root).unwrap_or(path)
}

/// Sort paths as strings, the order the staged directories are visited in.
fn sorted_paths(paths: BTreeSet<OsString>) -> Vec<PathBuf> {
    paths.into_iter().map(PathBuf::from).collect()
}

/// The directories holding `.phpt` files, plus helper fixture directories
/// PHPTs read without holding any.
fn collect_phpt_dirs(root: &Path) -> Result<Vec<PathBuf>, String> {
    fn walk(dir: &Path, dirs: &mut BTreeSet<OsString>) -> Result<(), String> {
        for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
            let entry = entry.map_err(|e| format!("read {}: {e}", dir.display()))?;
            let name = entry.file_name();
            if skipped(name.as_bytes()) {
                continue;
            }
            let file_type = entry.file_type().map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
            if file_type.is_dir() {
                walk(&entry.path(), dirs)?;
            } else if file_type.is_file() && name.as_bytes().ends_with(b".phpt") {
                dirs.insert(dir.as_os_str().to_owned());
            }
        }
        Ok(())
    }
    let mut dirs = BTreeSet::new();
    walk(root, &mut dirs)?;
    // Some PHPTs include helper fixtures from extension directories that do not
    // themselves contain .phpt files. Keep those directories in the browser VFS
    // so SKIPIF sections behave like they do against a complete php-src tree.
    for rel in ["ext/dl_test/tests"] {
        let full = root.join(rel);
        if full.exists() {
            dirs.insert(full.into_os_string());
        }
    }
    Ok(sorted_paths(dirs))
}

const SUPPORT_FILE_EXTENSIONS: [&str; 20] = [
    "inc", "php", "phtml", "pem", "crt", "csr", "key", "cnf", "ini", "txt", "dat", "data", "json", "xml", "xsd",
    "dtd", "rng", "csv", "sql", "stub",
];

/// Whether `name` ends in `.<ext>` for a support extension, ignoring ASCII case.
fn is_support_file_name(name: &[u8]) -> bool {
    SUPPORT_FILE_EXTENSIONS.iter().any(|ext| {
        name.len() > ext.len()
            && name[name.len() - ext.len() - 1] == b'.'
            && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
    })
}

fn is_test_path(rel: &[u8]) -> bool {
    rel.split(|&b| b == b'/' || b == b'\\').any(|segment| segment == b"tests")
}

fn directory_has_support_files(source_root: &Path, dir: &Path) -> Result<bool, String> {
    let rel = relative(source_root, dir).as_os_str().as_bytes();
    if rel.is_empty() || !is_test_path(rel) {
        return Ok(false);
    }
    for name in sorted_names(dir)? {
        // An unreadable or vanishing entry is not a support file.
        if is_support_file_name(name.as_bytes()) && fs::metadata(dir.join(&name)).is_ok_and(|m| m.is_file()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The test ancestors of PHPT directories that hold support files PHPTs
/// include (`tests/` helpers above an extension's test subdirectories).
fn collect_phpt_support_dirs(source_root: &Path, phpt_dirs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let phpt_set: BTreeSet<&Path> = phpt_dirs.iter().map(PathBuf::as_path).collect();
    let root = source_root.as_os_str().as_bytes();
    let mut dirs = BTreeSet::new();
    for phpt_dir in phpt_dirs {
        let mut current = phpt_dir.parent();
        while let Some(dir) = current {
            if dir == source_root || !dir.as_os_str().as_bytes().starts_with(root) {
                break;
            }
            if !phpt_set.contains(dir) && directory_has_support_files(source_root, dir)? {
                dirs.insert(dir.as_os_str().to_owned());
            }
            current = dir.parent();
        }
    }
    Ok(sorted_paths(dirs))
}

fn copy_support_files(source_root: &Path, dir: &Path, mount: &Path) -> Result<usize, String> {
    let rel_dir = relative(source_root, dir);
    let dest_dir = mount.join(rel_dir);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&dest_dir)
        .map_err(|e| format!("create {}: {e}", dest_dir.display()))?;
    let mut count = 0;
    for name in sorted_names(dir)? {
        if !is_support_file_name(name.as_bytes()) {
            continue;
        }
        let rel_path = if rel_dir.as_os_str().is_empty() {
            name.as_bytes().to_vec()
        } else {
            [rel_dir.as_os_str().as_bytes(), b"/", name.as_bytes()].concat()
        };
        if should_exclude(source_root, &rel_path) {
            continue;
        }
        if stage_fixture(&dir.join(&name), &dest_dir.join(&name))? {
            count += 1;
        }
    }
    Ok(count)
}

fn base_name(rel_path: &[u8]) -> &[u8] {
    rel_path.rsplit(|&b| b == b'/').next().unwrap_or(rel_path)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn source_path(source_root: &Path, rel_path: &[u8]) -> PathBuf {
    source_root.join(Path::new(std::ffi::OsStr::from_bytes(rel_path)))
}

/// Whether a source entry stays out of the image: VCS and libtool state,
/// generated PHPT artifacts, object files and built PHP executables.
fn should_exclude(source_root: &Path, rel_path: &[u8]) -> bool {
    let base = base_name(rel_path);
    if [b"/.git/".as_slice(), b"/.deps/", b"/.libs/"].iter().any(|dir| contains(rel_path, dir)) {
        return true;
    }
    if base.starts_with(b".nfs") || is_generated_phpt_artifact(source_root, rel_path) {
        return true;
    }
    if [b".o".as_slice(), b".lo", b".la", b".a"].iter().any(|suffix| base.ends_with(suffix)) {
        return true;
    }
    if [b"php".as_slice(), b"phpdbg", b"php-cgi", b"php-fpm"].contains(&base) {
        return fs::metadata(source_path(source_root, rel_path)).map_or(true, |m| m.len() > 1024 * 1024);
    }
    false
}

fn is_generated_phpt_artifact(source_root: &Path, rel_path: &[u8]) -> bool {
    let (dir, base) = match rel_path.iter().rposition(|&b| b == b'/') {
        Some(slash) => (&rel_path[..slash], &rel_path[slash + 1..]),
        None => (&b""[..], rel_path),
    };
    let sibling_phpt = |stem: &[u8]| {
        let mut name = stem.to_vec();
        name.extend_from_slice(b".phpt");
        source_path(source_root, dir).join(OsString::from_vec(name)).exists()
    };

    // Some PHPTs create a same-stem directory next to the test and then remove
    // it from --CLEAN--. If a long browser run is interrupted during the test,
    // the source checkout/cache can retain a huge generated directory; baking it
    // into the immutable browser VFS changes the next run's initial state. Keep
    // small same-stem directories because upstream also uses that convention for
    // legitimate helper fixtures (for example ext/phar/tests/bug53872/).
    if !base.is_empty() && sibling_phpt(base) {
        let full = source_path(source_root, rel_path);
        if fs::metadata(&full).is_ok_and(|m| m.is_dir())
            && fs::read_dir(&full).is_ok_and(|entries| entries.count() >= 100)
        {
            return true;
        }
    }

    for suffix in [b".skip.php".as_slice(), b".clean.php", b".php"] {
        if let Some(stem) = base.strip_suffix(suffix) {
            if !stem.is_empty() && sibling_phpt(stem) {
                return true;
            }
        }
    }

    // Same-stem archives and databases are often committed PHPT fixtures. The
    // staging-copy lifecycle prevents this builder from contaminating its source
    // tree, so filename heuristics must not discard those legitimate inputs.
    false
}

/// Copy one file with its mode, or recreate one symlink. Returns whether
/// anything was staged.
fn stage_fixture(source: &Path, destination: &Path) -> Result<bool, String> {
    let metadata = fs::symlink_metadata(source).map_err(|e| format!("stat {}: {e}", source.display()))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(source).map_err(|e| format!("readlink {}: {e}", source.display()))?;
        std::os::unix::fs::symlink(&target, destination)
            .map_err(|e| format!("symlink {}: {e}", destination.display()))?;
    } else if file_type.is_file() {
        fs::copy(source, destination)
            .map_err(|e| format!("copy {} to {}: {e}", source.display(), destination.display()))?;
        set_mode(destination, mode_of(&metadata))?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn stage_test_tree(source_root: &Path, directory: &Path, destination: &Path) -> Result<usize, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(destination)
        .map_err(|e| format!("create {}: {e}", destination.display()))?;
    let mut count = 0;
    for (name, is_dir) in sorted_entries(directory)? {
        let source = directory.join(&name);
        if should_exclude(source_root, relative(source_root, &source).as_os_str().as_bytes()) {
            continue;
        }
        let target = destination.join(&name);
        if is_dir {
            fs::DirBuilder::new()
                .recursive(true)
                .create(&target)
                .map_err(|e| format!("create {}: {e}", target.display()))?;
            count += stage_test_tree(source_root, &source, &target)?;
            let metadata = fs::symlink_metadata(&source).map_err(|e| format!("stat {}: {e}", source.display()))?;
            set_mode(&target, mode_of(&metadata))?;
        } else if stage_fixture(&source, &target)? {
            count += 1;
        }
    }
    Ok(count)
}

/// Entry names with whether each is a directory (not following symlinks),
/// sorted bytewise.
fn sorted_entries(dir: &Path) -> Result<Vec<(OsString, bool)>, String> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("read {}: {e}", dir.display()))?;
        let is_dir = entry
            .file_type()
            .map_err(|e| format!("stat {}: {e}", entry.path().display()))?
            .is_dir();
        entries.push((entry.file_name(), is_dir));
    }
    entries.sort();
    Ok(entries)
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
fn iso_timestamp_now() -> String {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    iso_timestamp(elapsed.as_millis() as i64)
}

fn iso_timestamp(unix_millis: i64) -> String {
    let days = unix_millis.div_euclid(86_400_000);
    let millis_of_day = unix_millis.rem_euclid(86_400_000);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        millis_of_day / 3_600_000,
        millis_of_day / 60_000 % 60,
        millis_of_day / 1000 % 60,
        millis_of_day % 1000
    )
}

#[cfg(test)]
mod tests;
