//! Prepare the canonical rootfs package fragment from the resolver's private
//! dependency outputs. Standalone clients can still use the legacy generator
//! for its TOML and installed-projection interfaces.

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
const USAGE: &str = "usage: xtask vfs-image prepare-rootfs <packages> <stage-dir> <output-fragment> [--default-install <lazy|eager>]";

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

fn generate(
    entries: &[Entry],
    stage: &Path,
    inputs: &[OriginalInput],
    eager: bool,
) -> Result<String, String> {
    // Preserve the legacy installation order: each package at first
    // occurrence, each output followed by its aliases, originals at the end.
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

    let mut lines = "# Generated by xtask vfs-image prepare-rootfs; do not edit.\n\n".to_owned();
    let mut staged = BTreeSet::new();
    let mut originals = BTreeMap::<&str, &OriginalArtifact>::new();
    for package in package_order {
        writeln!(lines, "# {package}").unwrap();
        let root = dependency_root(package, |key| std::env::var_os(key))?;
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
            let source_rel = source_path
                .as_deref()
                .unwrap_or_else(|| Path::new(path.file_name().expect("validated artifact path")));
            portable(source_rel)?;
            let source = root.join(source_rel);
            checked_absolute(&source)?;
            let bytes = read_stable_file(&source, 0, MAX_ARTIFACT, "rootfs dependency artifact")?;
            if !staged.insert(resolver) {
                return Err(format!("duplicate staged rootfs binary path: {resolver}"));
            }
            let destination = stage.join(path);
            fs::create_dir_all(destination.parent().expect("absolute staging path"))
                .map_err(|error| error.to_string())?;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|error| format!("{}: {error}", destination.display()))?;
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
                writeln!(lines, "# {path} sha256={sha:x}").unwrap();
                writeln!(
                    lines,
                    "{path} f {mode:04o} {uid} {gid} src={}",
                    token(text_path(&destination)?)?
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

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let [manifest, stage, output, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let eager = match rest {
        [] => false,
        [flag, mode] if flag == "--default-install" && mode == "eager" => true,
        [flag, mode] if flag == "--default-install" && mode == "lazy" => false,
        _ => return Err(USAGE.into()),
    };
    let entries = read_manifest(&[manifest])?;
    let stage = Path::new(stage);
    if !stage.is_absolute() {
        return Err("rootfs staging directory must be absolute".into());
    }
    let handoff = std::env::var_os("ROOTFS_ORIGINAL_INPUTS")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("WASM_POSIX_DEP_ORIGINAL_INPUTS"))
        .map(|path| {
            Handoff::read(
                Path::new(&path),
                &std::env::var("WASM_POSIX_DEP_NAME").unwrap_or_else(|_| "rootfs".into()),
            )
        })
        .transpose()?;
    fs::create_dir(stage).map_err(|error| {
        format!(
            "create fresh staging directory {}: {error}",
            stage.display()
        )
    })?;
    let inputs = handoff.as_ref().map_or(&[][..], |h| h.inputs.as_slice());
    let fragment = generate(&entries, stage, inputs, eager)?;
    fs::write(output, fragment).map_err(|error| format!("{output}: {error}"))
}
