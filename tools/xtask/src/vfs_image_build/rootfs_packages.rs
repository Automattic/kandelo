//! Write the rootfs package fragment: the manifest lines that install each
//! package output the rootfs package list declares.
//!
//! A package build stages each output from its private dependency directory
//! (`--stage`). A build may also name one artifact tree (`--binaries-dir`).
//! Without either, `crates/artifact-resolver` chooses each file. The image
//! records a digest for each lazy output and the host later asks the same
//! resolver for the bytes, so any other lookup here could vouch for bytes
//! nobody serves. Every retained original is checked against the program that
//! references it.

use super::artifact::{checked_absolute, dependency_root, portable, text_path};
use super::{Content, Entry, digest, read_manifest};
use crate::local_build::read_stable_file;
use crate::resolve_artifacts;
use artifact_resolver::OriginalProgram;
use artifact_resolver::receipt::RECEIPT_PATH;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use wasm_artifact::original_program::{ORIGINAL_REFERENCE_SECTION, original_reference};

pub(super) const MAX_ARTIFACT: usize = 512 * 1024 * 1024;
const MAX_HANDOFF: usize = 4 * 1024 * 1024;
const USAGE: &str = "usage: xtask vfs-image prepare-rootfs <packages> <output-fragment> \
[--stage <new-dir> | --binaries-dir <tree>] [--default-install <lazy|eager>] [--original-inputs <json>]\n\
       xtask vfs-image prepare-rootfs <packages> --print-packages\n\
--stage copies each output from its WASM_POSIX_DEP_<PACKAGE>_DIR into a new directory.\n\
--binaries-dir reads each output from that artifact tree. Without either option the\n\
binary resolver chooses each file.\n\
--original-inputs names a kandelo-dependency-original-inputs file; without it,\n\
ROOTFS_ORIGINAL_INPUTS or WASM_POSIX_DEP_ORIGINAL_INPUTS is used when set, and the\n\
resolver finds the originals otherwise.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Handoff {
    schema: u32,
    kind: String,
    consumer_package: String,
    inputs: Vec<OriginalInput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OriginalInput {
    package_name: String,
    resolver_path: String,
    executable_path: PathBuf,
    executable_size: u64,
    executable_sha256: String,
    original: OriginalArtifact,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OriginalArtifact {
    package_name: String,
    path: PathBuf,
    rel_path: String,
    source_artifact: String,
    cache_key: String,
    mode: u32,
    size: u64,
    sha256: String,
}

impl Handoff {
    pub(super) fn read(path: &Path, expected_consumer: &str) -> Result<Self, String> {
        checked_absolute(path)?;
        let bytes = read_stable_file(path, 1, MAX_HANDOFF, "dependency original inputs")?;
        let handoff: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("invalid dependency original inputs: {error}"))?;
        if handoff.schema != 1
            || handoff.kind != "kandelo-dependency-original-inputs"
            || handoff.consumer_package != expected_consumer
            || handoff.inputs.len() > 4096
        {
            return Err("unsupported dependency original inputs or wrong consumer".into());
        }

        let mut seen = BTreeSet::new();
        for input in &handoff.inputs {
            input.check()?;
            if !seen.insert((&input.package_name, &input.resolver_path)) {
                return Err("dependency original input ownership or identity differs".into());
            }
        }
        Ok(handoff)
    }
}

impl OriginalInput {
    fn check(&self) -> Result<(), String> {
        let original = &self.original;
        let package = &self.package_name;
        if package.is_empty()
            || !package.as_bytes()[0].is_ascii_alphanumeric()
            || !package
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(format!("invalid original input package {package:?}"));
        }
        portable(Path::new(&self.resolver_path))?;
        portable(Path::new(&original.rel_path))?;
        portable(Path::new(&original.source_artifact))?;
        checked_absolute(&self.executable_path)?;
        checked_absolute(&original.path)?;
        digest(&self.executable_sha256)?;
        digest(&original.cache_key)?;
        digest(&original.sha256)?;
        let resolver_path = artifact_resolver::with_default_arch(&self.resolver_path)?;
        let arch = match resolver_path.split('/').take(2).collect::<Vec<_>>().as_slice() {
            ["programs", arch @ ("wasm32" | "wasm64")] => *arch,
            _ => return Err("invalid resolver path for original-bearing output".into()),
        };
        if original.package_name != *package
            || original.mode & !0o444 != 0
            || original.size > MAX_ARTIFACT as u64
            || self.executable_size > MAX_ARTIFACT as u64
            || original.rel_path.len() > 4096
            || original.rel_path.contains(['%', '?', '#'])
            || original.rel_path
                != artifact_resolver::original_companion(
                    package,
                    arch,
                    &original.cache_key,
                    &original.source_artifact,
                )
        {
            return Err("dependency original input ownership or identity differs".into());
        }
        Ok(())
    }
}

pub(super) fn retained_original(
    handoff: Option<&Handoff>,
    package: &str,
    path: &Path,
    source: &Path,
    location: &str,
) -> Result<Option<Entry>, String> {
    let resolver = portable(path)?;
    let bytes = read_stable_file(source, 0, MAX_ARTIFACT, "image dependency artifact")?;
    let inputs = handoff.map_or(&[][..], |handoff| handoff.inputs.as_slice());
    let Some(original) = original_for(inputs, package, resolver, source, &bytes)? else {
        return Ok(None);
    };
    Ok(Some(Entry {
        location: location.into(),
        path: format!("/usr/lib/kandelo/originals/{}.wasm", original.sha256),
        mode: original.mode,
        uid: 0,
        gid: 0,
        group: None,
        package: Some(package.into()),
        id: None,
        requires: Vec::new(),
        replaces: Vec::new(),
        materialize: false,
        inheritance: None,
        chmod: false,
        content: Content::Lazy {
            url: format!("kandelo-lazy:{}", original.rel_path),
            size: original.size,
            digest: Some(digest(&original.sha256)?),
        },
    }))
}

fn original_for<'a>(
    inputs: &'a [OriginalInput],
    package: &str,
    resolver: &str,
    source: &Path,
    bytes: &[u8],
) -> Result<Option<&'a OriginalArtifact>, String> {
    // Ordinary non-Wasm runtime data is also a rootfs package output.
    let reference = if bytes.starts_with(b"\0asm") {
        original_reference(bytes)
            .map_err(|error| format!("{resolver}: invalid Wasm (ENOEXEC): {error}"))?
    } else {
        None
    };
    let matches = |input: &&OriginalInput| {
        if input.package_name != package {
            return false;
        }
        if input.resolver_path == resolver {
            return true;
        }
        let legacy = input
            .resolver_path
            .strip_prefix("programs/wasm32/")
            .or_else(|| input.resolver_path.strip_prefix("programs/wasm64/"));
        legacy.is_some_and(|suffix| resolver.strip_prefix("programs/") == Some(suffix))
    };
    let mut candidates = inputs.iter().filter(matches);
    let Some(input) = candidates.next() else {
        return if reference.is_some() {
            Err(format!(
                "program references an original absent from its selected package: {resolver}"
            ))
        } else {
            Ok(None)
        };
    };
    if candidates.next().is_some() {
        return Err(format!(
            "ambiguous dependency original input for {resolver}"
        ));
    }
    if input.executable_path != source
        || input.executable_size != bytes.len() as u64
        || digest(&input.executable_sha256)? != <[u8; 32]>::from(Sha256::digest(bytes))
    {
        return Err(format!(
            "prepared program differs from dependency original input: {resolver}"
        ));
    }
    let original = &input.original;
    let mode = || {
        fs::symlink_metadata(&original.path)
            .map(|metadata| metadata.permissions().mode() & 0o7777)
            .map_err(|error| format!("{}: {error}", original.path.display()))
    };
    if mode()? != original.mode {
        return Err(format!(
            "original mode differs from resolver input: {resolver}"
        ));
    }
    let original_bytes = read_stable_file(&original.path, 1, MAX_ARTIFACT, "original program")?;
    let expected = digest(&original.sha256)?;
    if original_bytes.len() as u64 != original.size
        || <[u8; 32]>::from(Sha256::digest(&original_bytes)) != expected
        || mode()? != original.mode
    {
        return Err(format!(
            "original bytes or mode differ from resolver input: {resolver}"
        ));
    }
    if !reference
        .is_some_and(|reference| reference.length == original.size && reference.sha256 == expected)
    {
        return Err(format!(
            "program reference differs from the selected original (ENOEXEC): {resolver}"
        ));
    }
    Ok(Some(original))
}

fn token(value: &str) -> Result<&str, String> {
    if value.is_empty()
        || value
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!("invalid manifest token {value:?}"));
    }
    Ok(value)
}

/// Where each package output's bytes come from.
enum Sources<'a> {
    /// Copy each output from its package's dependency output directory into
    /// this new directory, and install the copy.
    Staged(&'a Path),
    /// Install these files, by resolver path.
    Chosen(BTreeMap<String, PathBuf>),
}

/// The resolver path of each package output. It is also a URL path below
/// `binaries/`, so it must have one spelling: printable ASCII leaves no
/// question of Unicode form or escaping.
fn resolver_paths(entries: &[Entry]) -> Result<BTreeMap<String, &str>, String> {
    let mut paths = BTreeMap::new();
    for entry in entries {
        let (Content::Artifact { path, .. }, Some(package)) = (&entry.content, &entry.package) else {
            continue;
        };
        let text = portable(path)?;
        if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(format!("{}: artifact path {text:?} must be printable ASCII", entry.location));
        }
        paths.insert(text.to_owned(), package.as_str());
    }
    Ok(paths)
}

/// The files of one artifact tree, with no fallback to another.
fn files_of_tree(outputs: &BTreeMap<String, &str>, tree: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    outputs
        .keys()
        .map(|resolver| {
            let path = tree.join(resolver);
            if fs::symlink_metadata(&path).is_err() {
                return Err(format!(
                    "binary not found for rootfs package output: {resolver}\n  checked selected \
                     artifact tree: {}\n  Resolve the package into it before building the rootfs.",
                    path.display()
                ));
            }
            match fs::canonicalize(&path) {
                Ok(file) if file.is_file() => Ok((resolver.clone(), file)),
                _ => Err(format!("{} is not a regular file", path.display())),
            }
        })
        .collect()
}

fn files_from_resolver(outputs: &BTreeMap<String, &str>) -> Result<BTreeMap<String, PathBuf>, String> {
    let resolver = resolve_artifacts::resolver()?;
    let mut files = BTreeMap::new();
    let mut unresolved = String::new();
    for output in outputs.keys() {
        match resolver.resolve(output) {
            Ok(artifact) => {
                let file = fs::canonicalize(&artifact.path)
                    .map_err(|error| format!("{}: {error}", artifact.path.display()))?;
                files.insert(output.clone(), file);
            }
            Err(error) => unresolved += &format!("\n{error}"),
        }
    }
    if unresolved.is_empty() {
        return Ok(files);
    }
    Err(format!(
        "the binary resolver could not resolve every rootfs package output:{unresolved}\n  Build \
         the packages locally (./run.sh setup) before building the rootfs."
    ))
}

/// The retained originals of the chosen files. A tree with a receipt answers
/// for itself, even for a program that lost its reference.
fn find_originals(
    outputs: &BTreeMap<String, &str>,
    files: &BTreeMap<String, PathBuf>,
    tree: Option<&Path>,
) -> Result<Vec<OriginalInput>, String> {
    let receipt_tree = tree.filter(|tree| tree.join(RECEIPT_PATH).exists());
    let resolver = match receipt_tree {
        Some(tree) => resolve_artifacts::resolver_for_tree(fs::canonicalize(tree).map_err(|e| e.to_string())?),
        None => resolve_artifacts::resolver(),
    }?;
    let mut inputs = Vec::new();
    for (resolver_path, file) in files {
        let bytes = read_stable_file(file, 0, MAX_ARTIFACT, "rootfs package output")?;
        // Finding out through the resolver costs an index check.
        let may_have_one = tree.is_none()
            || receipt_tree.is_some()
            || bytes.windows(ORIGINAL_REFERENCE_SECTION.len()).any(|at| at == ORIGINAL_REFERENCE_SECTION.as_bytes());
        if !may_have_one {
            continue;
        }
        let package = outputs[resolver_path];
        let Some(original) = resolver.original(resolver_path, package, file)? else { continue };
        let input = OriginalInput {
            package_name: package.to_owned(),
            resolver_path: resolver_path.clone(),
            executable_path: file.clone(),
            executable_size: bytes.len() as u64,
            executable_sha256: format!("{:x}", Sha256::digest(&bytes)),
            original: original.into(),
        };
        input.check()?;
        inputs.push(input);
    }
    Ok(inputs)
}

impl From<OriginalProgram> for OriginalArtifact {
    fn from(original: OriginalProgram) -> Self {
        let OriginalProgram { path, package_name, rel_path, source_artifact, cache_key, mode, size, sha256 } = original;
        Self { package_name, path, rel_path, source_artifact, cache_key, mode, size, sha256 }
    }
}

fn generate(
    entries: &[Entry],
    sources: Sources<'_>,
    inputs: &[OriginalInput],
    eager: bool,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<String, String> {
    // Preserve the established installation order: each package at first
    // occurrence, each output followed by its aliases, originals at the end.
    let (package_order, groups, aliases) = package_outputs(entries)?;

    let mut lines = "# Generated by xtask vfs-image prepare-rootfs; do not edit.\n\n".to_owned();
    let mut staged = BTreeSet::new();
    let mut originals = BTreeMap::<&str, &OriginalArtifact>::new();
    for package in package_order {
        writeln!(lines, "# {package}").unwrap();
        let root = match sources {
            Sources::Staged(_) => Some(dependency_root(package, env)?),
            Sources::Chosen(_) => None,
        };
        for output in &groups[package] {
            let Content::Artifact {
                path,
                source_path,
                lazy_url,
            } = &output.content
            else {
                unreachable!()
            };
            let resolver = portable(path)?;
            let (source, installed) = match (&sources, &root) {
                (Sources::Staged(stage), Some(root)) => {
                    // One staged copy per resolver path.
                    if !staged.insert(resolver) {
                        return Err(format!("duplicate staged rootfs binary path: {resolver}"));
                    }
                    let source_rel = source_path.as_deref().unwrap_or_else(|| {
                        Path::new(path.file_name().expect("validated artifact path"))
                    });
                    portable(source_rel)?;
                    let source = root.join(source_rel);
                    checked_absolute(&source)?;
                    (source, Some(stage.join(path)))
                }
                // An output may be installed at several paths.
                (Sources::Chosen(files), _) => (files[resolver].clone(), None),
                _ => unreachable!("a staged build has a dependency root"),
            };
            let bytes = read_stable_file(&source, 0, MAX_ARTIFACT, "rootfs package output")?;
            let installed = match installed {
                Some(destination) => {
                    fs::create_dir_all(destination.parent().expect("absolute staging path"))
                        .map_err(|error| error.to_string())?;
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&destination)
                        .and_then(|mut file| file.write_all(&bytes))
                        .map_err(|error| format!("{}: {error}", destination.display()))?;
                    destination
                }
                None => source.clone(),
            };
            let sha = Sha256::digest(&bytes);
            let Entry {
                path,
                mode,
                uid,
                gid,
                ..
            } = output;
            if let Some(url) = lazy_url.as_ref().filter(|_| !eager) {
                writeln!(
                    lines,
                    "{path} f {mode:04o} {uid} {gid} lazy_url={} lazy_size={} lazy_sha256={sha:x}",
                    token(url)?,
                    bytes.len()
                )
                .unwrap();
            } else {
                // `src=` names a path, which a local build may rewrite in
                // place; the digest line lets the rootfs input stamp, which
                // hashes this fragment, see the bytes.
                writeln!(lines, "# {path} sha256={sha:x}").unwrap();
                writeln!(
                    lines,
                    "{path} f {mode:04o} {uid} {gid} src={}",
                    token(text_path(&installed)?)?
                )
                .unwrap();
            }
            for alias in aliases.get(path.as_str()).into_iter().flatten() {
                writeln!(lines, "{} l 0777 {uid} {gid} target={path}", alias.path).unwrap();
            }
            if let Some(original) = original_for(inputs, package, resolver, &source, &bytes)? {
                if let Some(previous) = originals.get(original.sha256.as_str()) {
                    if previous.mode != original.mode || previous.size != original.size {
                        return Err(format!("conflicting retained original {}", original.sha256));
                    }
                } else {
                    originals.insert(&original.sha256, original);
                }
            }
        }
        lines.push('\n');
    }
    if !originals.is_empty() {
        lines.push_str("# Retained original programs\n");
        for original in originals.values() {
            writeln!(lines,
                "/usr/lib/kandelo/originals/{0}.wasm f {1:04o} 0 0 lazy_url=kandelo-lazy:{2} lazy_size={3} lazy_sha256={0}",
                original.sha256, original.mode, token(&original.rel_path)?, original.size
            ).unwrap();
        }
    }
    Ok(lines)
}

type PackageOutputs<'a> = (
    Vec<&'a str>,
    BTreeMap<&'a str, Vec<&'a Entry>>,
    BTreeMap<&'a str, Vec<&'a Entry>>,
);

/// Group the package list's outputs by package, in first-occurrence order,
/// and attach each symlink alias to the output it names.
fn package_outputs(entries: &[Entry]) -> Result<PackageOutputs<'_>, String> {
    let mut package_order = Vec::new();
    let mut groups = BTreeMap::<&str, Vec<&Entry>>::new();
    let mut files = BTreeMap::new();
    let mut aliases: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for entry in entries {
        match entry.content {
            Content::Link(_) => continue,
            Content::Artifact { .. } if entry.package.is_some() => {
                let package = entry.package.as_deref().expect("required package");
                if !groups.contains_key(package) {
                    package_order.push(package);
                }
                groups.entry(package).or_default().push(entry);
                files.insert(entry.path.as_str(), entry);
            }
            _ => {
                return Err(format!(
                    "{}: expected a package-owned artifact",
                    entry.location
                ));
            }
        }
    }
    for entry in entries {
        if let Content::Link(target) = &entry.content {
            let matches = files.get(target.as_str()).is_some_and(|file| {
                entry.package == file.package && entry.uid == file.uid && entry.gid == file.gid
            });
            if !matches {
                return Err(format!(
                    "{}: alias must match its artifact's package and ownership",
                    entry.location
                ));
            }
            aliases.entry(target).or_default().push(entry);
        }
    }
    Ok((package_order, groups, aliases))
}

fn original_inputs(explicit: Option<&str>) -> Result<Option<Handoff>, String> {
    let path = explicit
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("ROOTFS_ORIGINAL_INPUTS").filter(|v| !v.is_empty()))
        .or_else(|| std::env::var_os("WASM_POSIX_DEP_ORIGINAL_INPUTS"));
    path.map(|path| {
        Handoff::read(
            Path::new(&path),
            &std::env::var("WASM_POSIX_DEP_NAME").unwrap_or_else(|_| "rootfs".into()),
        )
    })
    .transpose()
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let [manifest, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    if rest == ["--print-packages"] {
        // The packages whose outputs the fragment installs, for a caller that
        // must resolve them first.
        let entries = read_manifest(&[manifest])?;
        let (packages, ..) = package_outputs(&entries)?;
        for package in packages {
            println!("{package}");
        }
        return Ok(());
    }
    let [output, options @ ..] = rest else {
        return Err(USAGE.into());
    };
    let mut stage = None;
    let mut tree = None;
    let mut eager = None;
    let mut originals = None;
    let mut options = options.iter().map(String::as_str);
    while let Some(option) = options.next() {
        let mut value = || {
            options
                .next()
                .ok_or_else(|| format!("{option} requires a value"))
        };
        match option {
            "--stage" if stage.is_none() => stage = Some(value()?),
            "--binaries-dir" if tree.is_none() => tree = Some(Path::new(value()?)),
            "--original-inputs" if originals.is_none() => originals = Some(value()?),
            "--default-install" if eager.is_none() => {
                eager = Some(match value()? {
                    "eager" => true,
                    "lazy" => false,
                    _ => return Err("--default-install must be lazy or eager".into()),
                });
            }
            _ => return Err(format!("unknown or repeated option {option}\n{USAGE}")),
        }
    }
    if manifest.ends_with(".toml") {
        return Err(format!(
            "{manifest}: the rootfs package list is a .kandelo-manifest fragment; \
             TOML package configs are no longer read"
        ));
    }
    let entries = read_manifest(&[manifest])?;
    let handoff = original_inputs(originals)?;
    let sources = match (stage.map(Path::new), tree) {
        (Some(_), Some(_)) => return Err(format!("pass at most one of --stage and --binaries-dir\n{USAGE}")),
        (Some(stage), None) => {
            if !stage.is_absolute() {
                return Err("rootfs staging directory must be absolute".into());
            }
            fs::create_dir(stage).map_err(|error| {
                format!("create fresh staging directory {}: {error}", stage.display())
            })?;
            Sources::Staged(stage)
        }
        (None, tree) => {
            let outputs = resolver_paths(&entries)?;
            Sources::Chosen(match tree {
                Some(tree) => files_of_tree(&outputs, tree)?,
                None => files_from_resolver(&outputs)?,
            })
        }
    };
    let inputs = match (handoff, &sources) {
        (Some(handoff), _) => handoff.inputs,
        // A package build is handed its originals; it never looks for them.
        (None, Sources::Chosen(files)) if std::env::var_os("WASM_POSIX_DEP_OUT_DIR").is_none() => {
            find_originals(&resolver_paths(&entries)?, files, tree)?
        }
        (None, _) => Vec::new(),
    };
    let fragment =
        generate(&entries, sources, &inputs, eager.unwrap_or(false), &|key| std::env::var_os(key))?;
    fs::write(output, fragment).map_err(|error| format!("{output}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use wasm_artifact::original_program::OriginalProgramReference;

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        /// Canonical, because the resolver inputs must be exact paths.
        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
            let path = self.root().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        fn entries(&self, manifest: &str) -> Vec<Entry> {
            let path = self.write("packages.kandelo-manifest", manifest.as_bytes());
            read_manifest(&[path.to_str().unwrap()]).unwrap()
        }
    }

    const PACKAGES: &str = "/usr/bin/fixture f 0755 artifact=programs/wasm32/fixture-package/fixture.wasm package=fixture-package lazy_url=binaries/programs/wasm32/fixture-package/fixture.wasm\n\
        /usr/bin/fixture-alias l 0777 target=/usr/bin/fixture package=fixture-package\n\
        /usr/share/fixture/runtime.dat f 0644 artifact=programs/wasm32/fixture-package/renamed.dat artifact_src=runtime.dat package=fixture-package\n";

    fn env_for(root: PathBuf) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        move |key| (key == "WASM_POSIX_DEP_FIXTURE_PACKAGE_DIR").then(|| root.clone().into())
    }

    #[test]
    fn stages_each_output_and_records_its_digest() {
        let fixture = Fixture::new();
        fixture.write("dependency/fixture.wasm", b"wasm-bytes");
        fixture.write("dependency/runtime.dat", b"runtime-bytes");
        let stage = fixture.root().join("stage");
        fs::create_dir(&stage).unwrap();
        let entries = fixture.entries(PACKAGES);
        let env = env_for(fixture.root().join("dependency"));
        let text = generate(&entries, Sources::Staged(&stage), &[], false, &env).unwrap();

        let staged = stage.join("programs/wasm32/fixture-package/renamed.dat");
        assert_eq!(fs::read(&staged).unwrap(), b"runtime-bytes");
        assert_eq!(
            fs::read(stage.join("programs/wasm32/fixture-package/fixture.wasm")).unwrap(),
            b"wasm-bytes"
        );
        let lazy = format!(
            "/usr/bin/fixture f 0755 0 0 lazy_url=binaries/programs/wasm32/fixture-package/fixture.wasm lazy_size=10 lazy_sha256={:x}\n\
             /usr/bin/fixture-alias l 0777 0 0 target=/usr/bin/fixture\n",
            Sha256::digest(b"wasm-bytes")
        );
        assert!(text.contains(&lazy), "{text}");
        assert!(text.contains(&format!(
            "# /usr/share/fixture/runtime.dat sha256={:x}\n/usr/share/fixture/runtime.dat f 0644 0 0 src={}\n",
            Sha256::digest(b"runtime-bytes"),
            staged.display()
        )), "{text}");

        // --default-install eager installs the lazy output's bytes too.
        let eager_stage = fixture.root().join("eager-stage");
        fs::create_dir(&eager_stage).unwrap();
        let text = generate(&entries, Sources::Staged(&eager_stage), &[], true, &env).unwrap();
        assert!(!text.contains("lazy_url="), "{text}");
    }

    #[test]
    fn staging_refuses_inputs_it_cannot_vouch_for() {
        let fixture = Fixture::new();
        let stage = fixture.root().join("stage");
        let one = "/usr/bin/fixture f 0755 artifact=programs/wasm32/fixture.wasm package=fixture-package\n";
        let entries = fixture.entries(one);
        let run = |env: &dyn Fn(&str) -> Option<std::ffi::OsString>| {
            let _ = fs::remove_dir_all(&stage);
            fs::create_dir(&stage).unwrap();
            generate(&entries, Sources::Staged(&stage), &[], false, env).unwrap_err()
        };

        let error = run(&|_| None);
        assert!(
            error.contains("WASM_POSIX_DEP_FIXTURE_PACKAGE_DIR is required"),
            "{error}"
        );

        // A linked artifact is not followed.
        fixture.write("outside.wasm", b"outside");
        fs::create_dir_all(fixture.root().join("linked-artifact")).unwrap();
        symlink(
            fixture.root().join("outside.wasm"),
            fixture.root().join("linked-artifact/fixture.wasm"),
        )
        .unwrap();
        let error = run(&env_for(fixture.root().join("linked-artifact")));
        assert!(error.contains("not an exact canonical path"), "{error}");

        // Nor is a linked dependency root.
        fixture.write("dependency/fixture.wasm", b"bytes");
        symlink(
            fixture.root().join("dependency"),
            fixture.root().join("linked-root"),
        )
        .unwrap();
        let error = run(&env_for(fixture.root().join("linked-root")));
        assert!(error.contains("not an exact canonical path"), "{error}");

        // An artifact_src may not leave its dependency root.
        let escaping = fixture.entries(
            "/usr/bin/fixture f 0755 artifact=programs/wasm32/fixture.wasm artifact_src=../outside.wasm package=fixture-package\n",
        );
        let error = generate(
            &escaping,
            Sources::Staged(&stage),
            &[],
            false,
            &env_for(fixture.root().join("dependency")),
        )
        .unwrap_err();
        assert!(
            error.contains("canonical relative artifact path"),
            "{error}"
        );

        // One staged copy per resolver path.
        let twice = fixture.entries(&format!(
            "{one}/bin/fixture f 0755 artifact=programs/wasm32/fixture.wasm package=fixture-package\n"
        ));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir(&stage).unwrap();
        let error = generate(
            &twice,
            Sources::Staged(&stage),
            &[],
            false,
            &env_for(fixture.root().join("dependency")),
        )
        .unwrap_err();
        assert!(
            error.contains("duplicate staged rootfs binary path"),
            "{error}"
        );
    }

    #[test]
    fn a_selected_tree_supplies_every_output_or_nothing() {
        let fixture = Fixture::new();
        let data = "tree/programs/wasm32/fixture-package/renamed.dat";
        fixture.write("tree/programs/wasm32/fixture-package/fixture.wasm", b"wasm-bytes");
        let target = fixture.write("elsewhere.dat", b"runtime-bytes");
        fs::create_dir_all(fixture.root().join(data).parent().unwrap()).unwrap();
        let entries = fixture.entries(PACKAGES);
        let outputs = resolver_paths(&entries).unwrap();
        let files = || files_of_tree(&outputs, &fixture.root().join("tree"));

        let error = files().unwrap_err();
        assert!(error.contains("checked selected artifact tree"), "{error}");
        symlink(fixture.root().join("nothing"), fixture.root().join(data)).unwrap();
        let error = files().unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
        fs::remove_file(fixture.root().join(data)).unwrap();
        symlink(&target, fixture.root().join(data)).unwrap();

        let sources = Sources::Chosen(files().unwrap());
        let text = generate(&entries, sources, &[], false, &|_| None).unwrap();
        assert!(text.contains("lazy_size=10"), "{text}");
        assert!(text.contains(&format!("src={}\n", target.display())), "{text}");
    }

    #[test]
    fn a_resolver_path_has_one_spelling() {
        let fixture = Fixture::new();
        for path in ["programs/cafe\u{301}.wasm", "programs/caf\u{e9}.wasm"] {
            let entries = fixture.entries(&format!("/bin/x f 0755 artifact={path} package=p\n"));
            let error = resolver_paths(&entries).unwrap_err();
            assert!(error.contains("printable ASCII"), "{error}");
        }
    }

    const ORIGINAL_RESOLVER: &str = "programs/wasm32/fixture-package/fixture.wasm";
    const ORIGINAL_BYTES: &[u8] = b"\0asm\x01\0\0\0the uninstrumented original";

    fn sha(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// A Wasm module, with an original-program reference section when given
    /// its payload.
    fn wasm(reference: Option<&[u8]>) -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        if let Some(payload) = reference {
            let name = ORIGINAL_REFERENCE_SECTION.as_bytes();
            let length = 1 + name.len() + payload.len();
            assert!(length < 128);
            bytes.extend_from_slice(&[0, length as u8, name.len() as u8]);
            bytes.extend_from_slice(name);
            bytes.extend_from_slice(payload);
        }
        bytes
    }

    fn referencing(length: u64, sha256: [u8; 32]) -> Vec<u8> {
        wasm(Some(&OriginalProgramReference { length, sha256 }.encode()))
    }

    fn references_original() -> Vec<u8> {
        referencing(
            ORIGINAL_BYTES.len() as u64,
            Sha256::digest(ORIGINAL_BYTES).into(),
        )
    }

    fn original_rel_path() -> String {
        format!(
            "programs/wasm32/.originals/fixture-package/{}/fixture.wasm",
            "c".repeat(64)
        )
    }

    /// Write `program` and the read-only original, and describe them as the
    /// dependency resolver does.
    fn original_input(fixture: &Fixture, program: &[u8]) -> serde_json::Value {
        let executable = fixture.write("dependency/fixture.wasm", program);
        let original = fixture.write("originals/fixture.wasm", ORIGINAL_BYTES);
        fs::set_permissions(&original, fs::Permissions::from_mode(0o444)).unwrap();
        serde_json::json!({
            "packageName": "fixture-package",
            "resolverPath": ORIGINAL_RESOLVER,
            "executablePath": executable,
            "executableSize": program.len(),
            "executableSha256": sha(program),
            "original": {
                "packageName": "fixture-package",
                "path": original,
                "relPath": original_rel_path(),
                "sourceArtifact": "fixture.wasm",
                "cacheKey": "c".repeat(64),
                "mode": 0o444,
                "size": ORIGINAL_BYTES.len(),
                "sha256": sha(ORIGINAL_BYTES),
            },
        })
    }

    fn original_document(inputs: &[serde_json::Value]) -> serde_json::Value {
        serde_json::json!({
            "schema": 1,
            "kind": "kandelo-dependency-original-inputs",
            "consumerPackage": "rootfs",
            "inputs": inputs,
        })
    }

    fn read_handoff(fixture: &Fixture, document: &[u8], consumer: &str) -> Result<Handoff, String> {
        let path = fixture.write("original-inputs.json", document);
        Handoff::read(&path, consumer)
    }

    /// A fixture whose handoff describes `program` as the resolver selected it.
    fn original_scenario(program: &[u8]) -> (Fixture, Handoff, PathBuf) {
        let fixture = Fixture::new();
        let input = original_input(&fixture, program);
        let document = serde_json::to_vec(&original_document(&[input])).unwrap();
        let handoff = read_handoff(&fixture, &document, "rootfs").unwrap();
        let executable = fixture.root().join("dependency/fixture.wasm");
        (fixture, handoff, executable)
    }

    #[test]
    fn original_input_handoffs_refuse_foreign_or_malformed_documents() {
        let fixture = Fixture::new();
        let input = original_input(&fixture, &references_original());
        let read = |document: &serde_json::Value| {
            read_handoff(&fixture, &serde_json::to_vec(document).unwrap(), "rootfs")
                .map(|handoff| handoff.inputs.len())
        };
        assert_eq!(read(&original_document(&[input.clone()])).unwrap(), 1);

        let document = serde_json::to_vec(&original_document(&[input.clone()])).unwrap();
        let error = read_handoff(&fixture, &document, "shell").err().unwrap();
        assert!(error.contains("wrong consumer"), "{error}");
        for (field, value) in [
            ("schema", serde_json::json!(2)),
            (
                "kind",
                serde_json::json!("kandelo-dependency-shared-memory-outputs"),
            ),
        ] {
            let mut document = original_document(&[input.clone()]);
            document[field] = value;
            let error = read(&document).unwrap_err();
            assert!(error.contains("wrong consumer"), "{field}: {error}");
        }

        let mut document = original_document(&[input.clone()]);
        document["extra"] = true.into();
        let error = read(&document).unwrap_err();
        assert!(error.contains("unknown field `extra`"), "{error}");
        let mut unknown = input.clone();
        unknown["original"]["seal"] = true.into();
        let error = read(&original_document(&[unknown])).unwrap_err();
        assert!(error.contains("unknown field `seal`"), "{error}");

        let error = read(&original_document(&[input.clone(), input.clone()])).unwrap_err();
        assert!(error.contains("ownership or identity differs"), "{error}");

        // An original is read-only: no write or execute bit.
        for mode in [0o644, 0o555, 0o4444] {
            let mut bad = input.clone();
            bad["original"]["mode"] = mode.into();
            let error = read(&original_document(&[bad])).unwrap_err();
            assert!(
                error.contains("ownership or identity differs"),
                "{mode:o}: {error}"
            );
        }
        let mut bad = input.clone();
        bad["original"]["mode"] = (u64::from(u32::MAX) + 1).into();
        let error = read(&original_document(&[bad])).unwrap_err();
        assert!(
            error.contains("invalid dependency original inputs"),
            "{error}"
        );

        let mut bad = input.clone();
        bad["packageName"] = "Fixture-Package".into();
        let error = read(&original_document(&[bad])).unwrap_err();
        assert!(error.contains("invalid original input package"), "{error}");

        for (field, value) in [
            ("resolverPath", "programs/wasm32/../fixture.wasm"),
            (
                "resolverPath",
                "programs/wasm32/fixture-package/./fixture.wasm",
            ),
        ] {
            let mut bad = input.clone();
            bad[field] = value.into();
            let error = read(&original_document(&[bad])).unwrap_err();
            assert!(
                error.contains("canonical relative artifact path"),
                "{value}: {error}"
            );
        }
        let mut bad = input.clone();
        bad["original"]["relPath"] = "programs/wasm32/.originals/../fixture.wasm".into();
        let error = read(&original_document(&[bad])).unwrap_err();
        assert!(
            error.contains("canonical relative artifact path"),
            "{error}"
        );

        // A URL-significant character cannot reach a kandelo-lazy: address,
        // even when the path is otherwise consistent.
        for source in ["fix%20ture.wasm", "fixture.wasm?v=1", "fixture.wasm#x"] {
            let mut bad = input.clone();
            bad["original"]["sourceArtifact"] = source.into();
            bad["original"]["relPath"] = format!(
                "programs/wasm32/.originals/fixture-package/{}/{source}",
                "c".repeat(64)
            )
            .into();
            let error = read(&original_document(&[bad])).unwrap_err();
            assert!(
                error.contains("ownership or identity differs"),
                "{source}: {error}"
            );
        }

        // The handoff itself is read once, without following a link, and
        // within its size limit.
        let link = fixture.root().join("linked-inputs.json");
        symlink(fixture.root().join("original-inputs.json"), &link).unwrap();
        let error = Handoff::read(&link, "rootfs").err().unwrap();
        assert!(error.contains("not an exact canonical path"), "{error}");

        let mut padded = serde_json::to_vec(&original_document(&[input])).unwrap();
        padded.resize(MAX_HANDOFF, b' ');
        assert_eq!(
            read_handoff(&fixture, &padded, "rootfs")
                .unwrap()
                .inputs
                .len(),
            1
        );
        padded.push(b' ');
        let error = read_handoff(&fixture, &padded, "rootfs").err().unwrap();
        assert!(
            error.contains(&format!("must contain 1 through {MAX_HANDOFF} bytes")),
            "{error}"
        );
    }

    #[test]
    fn original_for_admits_programs_without_an_original_and_refuses_bad_references() {
        // Nothing to retain: no reference and no handoff record.
        let fixture = Fixture::new();
        let plain = fixture.write("plain.wasm", &wasm(None));
        let other = "programs/wasm32/fixture-package/plain.wasm";
        for bytes in [wasm(None), b"runtime data".to_vec()] {
            assert!(
                original_for(&[], "fixture-package", other, &plain, &bytes)
                    .unwrap()
                    .is_none()
            );
        }

        // A program that names an original must come with it.
        let error = original_for(
            &[],
            "fixture-package",
            other,
            &plain,
            &references_original(),
        )
        .err()
        .unwrap();
        assert!(
            error.contains("references an original absent from its selected package"),
            "{error}"
        );

        // The selected program and its original match.
        let program = references_original();
        let (_fixture, handoff, executable) = original_scenario(&program);
        let original = original_for(
            &handoff.inputs,
            "fixture-package",
            ORIGINAL_RESOLVER,
            &executable,
            &program,
        )
        .unwrap()
        .unwrap();
        assert_eq!(original.sha256, sha(ORIGINAL_BYTES));
        // Another package's program is not matched to this original.
        assert!(
            original_for(
                &handoff.inputs,
                "other-package",
                ORIGINAL_RESOLVER,
                &executable,
                &wasm(None)
            )
            .unwrap()
            .is_none()
        );

        // A stripped program, a malformed reference, or a reference to other
        // bytes cannot run as the original's program.
        for (program, expected) in [
            (
                wasm(None),
                "program reference differs from the selected original (ENOEXEC)",
            ),
            (wasm(Some(&[1, 0, 0, 0])), "invalid Wasm (ENOEXEC)"),
            (
                referencing(
                    ORIGINAL_BYTES.len() as u64 + 1,
                    Sha256::digest(ORIGINAL_BYTES).into(),
                ),
                "program reference differs from the selected original (ENOEXEC)",
            ),
            (
                referencing(ORIGINAL_BYTES.len() as u64, [7; 32]),
                "program reference differs from the selected original (ENOEXEC)",
            ),
        ] {
            let (_fixture, handoff, executable) = original_scenario(&program);
            let error = original_for(
                &handoff.inputs,
                "fixture-package",
                ORIGINAL_RESOLVER,
                &executable,
                &program,
            )
            .err()
            .unwrap();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn original_for_refuses_files_that_changed_after_the_handoff() {
        let program = references_original();
        let (fixture, handoff, executable) = original_scenario(&program);
        let check = |source: &Path, bytes: &[u8]| {
            original_for(
                &handoff.inputs,
                "fixture-package",
                ORIGINAL_RESOLVER,
                source,
                bytes,
            )
            .map(|original| original.map(|original| original.sha256.clone()))
        };
        assert_eq!(
            check(&executable, &program).unwrap(),
            Some(sha(ORIGINAL_BYTES))
        );

        // The executable: other bytes (still carrying the same reference) or
        // another file.
        let mut changed = program.clone();
        changed.extend_from_slice(&[0, 2, 1, b'x']);
        let error = check(&executable, &changed).unwrap_err();
        assert!(
            error.contains("prepared program differs from dependency original input"),
            "{error}"
        );
        let copy = fixture.write("elsewhere/fixture.wasm", &program);
        let error = check(&copy, &program).unwrap_err();
        assert!(
            error.contains("prepared program differs from dependency original input"),
            "{error}"
        );

        // The original: its mode or its bytes.
        let original = fixture.root().join("originals/fixture.wasm");
        let set_mode =
            |mode| fs::set_permissions(&original, fs::Permissions::from_mode(mode)).unwrap();
        set_mode(0o440);
        let error = check(&executable, &program).unwrap_err();
        assert!(
            error.contains("original mode differs from resolver input"),
            "{error}"
        );
        for bytes in [
            b"\0asm\x01\0\0\0the uninstrumented ORIGINAL".to_vec(),
            [ORIGINAL_BYTES, b"!"].concat(),
        ] {
            set_mode(0o644);
            fs::write(&original, &bytes).unwrap();
            set_mode(0o444);
            let error = check(&executable, &program).unwrap_err();
            assert!(
                error.contains("original bytes or mode differ from resolver input"),
                "{error}"
            );
        }
    }

    #[test]
    fn retained_original_is_a_read_only_lazy_root_file_named_by_its_digest() {
        let program = references_original();
        let (fixture, handoff, executable) = original_scenario(&program);
        let entry = retained_original(
            Some(&handoff),
            "fixture-package",
            Path::new(ORIGINAL_RESOLVER),
            &executable,
            "shell.kandelo-manifest line 9",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            entry.path,
            format!("/usr/lib/kandelo/originals/{}.wasm", sha(ORIGINAL_BYTES))
        );
        assert_eq!((entry.mode, entry.uid, entry.gid), (0o444, 0, 0));
        assert_eq!(entry.package.as_deref(), Some("fixture-package"));
        assert_eq!(entry.location, "shell.kandelo-manifest line 9");
        assert!(!entry.materialize && entry.replaces.is_empty());
        let Content::Lazy { url, size, digest } = &entry.content else {
            panic!("a retained original is a lazy file");
        };
        assert_eq!(url, &format!("kandelo-lazy:{}", original_rel_path()));
        assert_eq!(*size, ORIGINAL_BYTES.len() as u64);
        assert_eq!(*digest, Some(Sha256::digest(ORIGINAL_BYTES).into()));

        // A program with no original retains nothing, with or without a
        // handoff.
        let plain = fixture.write("dependency/plain.wasm", &wasm(None));
        let resolver = Path::new("programs/wasm32/fixture-package/plain.wasm");
        for handoff in [None, Some(&handoff)] {
            assert!(
                retained_original(handoff, "fixture-package", resolver, &plain, "line 1")
                    .unwrap()
                    .is_none()
            );
        }
    }
}
