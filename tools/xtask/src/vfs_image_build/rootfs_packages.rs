//! Write the rootfs package fragment: the manifest lines that install each
//! package output the rootfs package list declares.
//!
//! The output bytes come from one of two places. A package build stages each
//! output from its private dependency directory (`--stage`). Every other
//! build reads the files the repository's binary resolver chose
//! (`--sources`, written by `scripts/resolve-rootfs-package-sources.mjs`).
//! Either way this module records each output's size and digest, and checks
//! every retained original against the program that references it.

use super::artifact::{checked_absolute, dependency_root, portable, text_path};
use super::{Content, Entry, digest, read_manifest};
use crate::local_build::read_stable_file;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use wasm_artifact::original_program::original_reference;

pub(super) const MAX_ARTIFACT: usize = 512 * 1024 * 1024;
const MAX_HANDOFF: usize = 4 * 1024 * 1024;
const USAGE: &str = "usage: xtask vfs-image prepare-rootfs <packages> <output-fragment> \
(--stage <new-dir> | --sources <json>) [--default-install <lazy|eager>] [--original-inputs <json>]\n\
       xtask vfs-image prepare-rootfs <packages> --print-packages\n\
--stage copies each output from its WASM_POSIX_DEP_<PACKAGE>_DIR into a new directory.\n\
--sources reads each output from the path a kandelo-rootfs-package-sources file names.\n\
--original-inputs names a kandelo-dependency-original-inputs file; without it,\n\
ROOTFS_ORIGINAL_INPUTS or WASM_POSIX_DEP_ORIGINAL_INPUTS is used when set.";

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
            let original = &input.original;
            let package = &input.package_name;
            if package.is_empty()
                || !package.as_bytes()[0].is_ascii_alphanumeric()
                || !package
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
            {
                return Err(format!("invalid original input package {package:?}"));
            }
            portable(Path::new(&input.resolver_path))?;
            portable(Path::new(&original.rel_path))?;
            portable(Path::new(&original.source_artifact))?;
            checked_absolute(&input.executable_path)?;
            checked_absolute(&original.path)?;
            digest(&input.executable_sha256)?;
            digest(&original.cache_key)?;
            digest(&original.sha256)?;
            let arch = match input
                .resolver_path
                .split('/')
                .take(2)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["programs", arch @ ("wasm32" | "wasm64")] => *arch,
                _ => return Err("invalid resolver path for original-bearing output".into()),
            };
            if original.package_name != *package
                || original.mode & !0o444 != 0
                || original.size > MAX_ARTIFACT as u64
                || input.executable_size > MAX_ARTIFACT as u64
                || original.rel_path.len() > 4096
                || original.rel_path.contains(['%', '?', '#'])
                || original.rel_path
                    != format!(
                        "programs/{arch}/.originals/{package}/{}/{}",
                        original.cache_key, original.source_artifact
                    )
                || !seen.insert((package, &input.resolver_path))
            {
                return Err("dependency original input ownership or identity differs".into());
            }
        }
        Ok(handoff)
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
    /// Install the file the resolver chose, by resolver path.
    Resolved(BTreeMap<String, PathBuf>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SourceList {
    schema: u32,
    kind: String,
    sources: Vec<ResolvedSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolvedSource {
    resolver_path: String,
    path: PathBuf,
}

fn read_sources(path: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let bytes = read_stable_file(path, 1, MAX_HANDOFF, "rootfs package sources")?;
    let list: SourceList = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid rootfs package sources: {error}"))?;
    if list.schema != 1 || list.kind != "kandelo-rootfs-package-sources" {
        return Err("unsupported rootfs package sources".into());
    }
    let mut sources = BTreeMap::new();
    for source in list.sources {
        portable(Path::new(&source.resolver_path))?;
        // The resolver may answer with a link into a package generation; the
        // writer of this file resolves it, so the bytes read here are the
        // bytes a stable no-follow read sees.
        checked_absolute(&source.path)?;
        if sources
            .insert(source.resolver_path.clone(), source.path)
            .is_some()
        {
            return Err(format!(
                "duplicate rootfs package source {}",
                source.resolver_path
            ));
        }
    }
    Ok(sources)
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
    let mut used = BTreeSet::new();
    let mut originals = BTreeMap::<&str, &OriginalArtifact>::new();
    for package in package_order {
        writeln!(lines, "# {package}").unwrap();
        let root = match sources {
            Sources::Staged(_) => Some(dependency_root(package, env)?),
            Sources::Resolved(_) => None,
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
                (Sources::Resolved(resolved), _) => {
                    // An output may be installed at several paths.
                    let source = resolved.get(resolver).cloned().ok_or_else(|| {
                        format!(
                            "{}: the resolver chose no file for {resolver}",
                            output.location
                        )
                    })?;
                    used.insert(resolver);
                    (source, None)
                }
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
    if let Sources::Resolved(resolved) = &sources
        && let Some(path) = resolved.keys().find(|path| !used.contains(path.as_str()))
    {
        return Err(format!(
            "rootfs package sources name an undeclared output: {path}"
        ));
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
    let mut sources = None;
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
            "--sources" if sources.is_none() => sources = Some(value()?),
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
    let inputs = handoff.as_ref().map_or(&[][..], |h| h.inputs.as_slice());
    let fragment = match (stage, sources) {
        (Some(stage), None) => {
            let stage = Path::new(stage);
            if !stage.is_absolute() {
                return Err("rootfs staging directory must be absolute".into());
            }
            fs::create_dir(stage).map_err(|error| {
                format!(
                    "create fresh staging directory {}: {error}",
                    stage.display()
                )
            })?;
            generate(
                &entries,
                Sources::Staged(stage),
                inputs,
                eager.unwrap_or(false),
                &|key| std::env::var_os(key),
            )?
        }
        (None, Some(sources)) => generate(
            &entries,
            Sources::Resolved(read_sources(Path::new(sources))?),
            inputs,
            eager.unwrap_or(false),
            &|key| std::env::var_os(key),
        )?,
        _ => {
            return Err(format!(
                "pass exactly one of --stage and --sources\n{USAGE}"
            ));
        }
    };
    fs::write(output, fragment).map_err(|error| format!("{output}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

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
    fn reads_resolved_sources_and_requires_every_one_declared() {
        let fixture = Fixture::new();
        let wasm = fixture.write("resolved/fixture.wasm", b"wasm-bytes");
        let data = fixture.write("resolved/runtime.dat", b"runtime-bytes");
        let entries = fixture.entries(PACKAGES);
        let sources = |extra: Option<(&str, PathBuf)>| {
            let mut map = BTreeMap::from([
                (
                    "programs/wasm32/fixture-package/fixture.wasm".to_owned(),
                    wasm.clone(),
                ),
                (
                    "programs/wasm32/fixture-package/renamed.dat".to_owned(),
                    data.clone(),
                ),
            ]);
            map.extend(extra.map(|(key, path)| (key.to_owned(), path)));
            Sources::Resolved(map)
        };
        let text = generate(&entries, sources(None), &[], false, &|_| None).unwrap();
        assert!(text.contains("lazy_size=10"), "{text}");
        assert!(
            text.contains(&format!("src={}\n", data.display())),
            "{text}"
        );

        let error = generate(
            &entries,
            sources(Some(("programs/wasm32/other.wasm", wasm.clone()))),
            &[],
            false,
            &|_| None,
        )
        .unwrap_err();
        assert!(
            error.contains("undeclared output: programs/wasm32/other.wasm"),
            "{error}"
        );

        let Sources::Resolved(mut partial) = sources(None) else {
            unreachable!()
        };
        partial.remove("programs/wasm32/fixture-package/renamed.dat");
        let error =
            generate(&entries, Sources::Resolved(partial), &[], false, &|_| None).unwrap_err();
        assert!(error.contains("the resolver chose no file"), "{error}");
    }

    #[test]
    fn source_lists_name_canonical_files_once() {
        let fixture = Fixture::new();
        let file = fixture.write("a.wasm", b"x");
        let list = |sources: serde_json::Value| {
            let path = fixture.root().join("sources.json");
            fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1, "kind": "kandelo-rootfs-package-sources", "sources": sources,
                }))
                .unwrap(),
            )
            .unwrap();
            read_sources(&path)
        };
        let entry =
            |path: &Path| serde_json::json!({ "resolverPath": "programs/a.wasm", "path": path });
        assert_eq!(list(serde_json::json!([entry(&file)])).unwrap().len(), 1);
        let error = list(serde_json::json!([entry(&file), entry(&file)])).unwrap_err();
        assert!(error.contains("duplicate rootfs package source"), "{error}");
        symlink(&file, fixture.root().join("link.wasm")).unwrap();
        let error = list(serde_json::json!([entry(
            &fixture.root().join("link.wasm")
        )]))
        .unwrap_err();
        assert!(error.contains("not an exact canonical path"), "{error}");
        let error =
            list(serde_json::json!([{ "resolverPath": "../a.wasm", "path": file }])).unwrap_err();
        assert!(
            error.contains("canonical relative artifact path"),
            "{error}"
        );
    }
}
