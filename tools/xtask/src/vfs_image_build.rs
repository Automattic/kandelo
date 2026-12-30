//! Native assembly of a rootfs or ordered overlays on an existing disk.
//! Both the browser image module and this tool use runtime-core's composition
//! and export APIs so they produce the same filesystem and lazy records.

use runtime_core::rootfs;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use wasm_posix_shared::{Errno, KANDELO_REFERENCE_EPOCH_SECONDS};

mod archives;
mod artifact;
pub(crate) mod ci_base;
pub(crate) mod compose;
mod derived;
mod eager_budget;
pub(crate) mod edit;
pub(crate) mod entries;
#[cfg(test)]
mod file_list_size;
pub(crate) mod image_file;
mod image_tree;
mod inherit;
pub(crate) mod kegs;
pub(crate) mod layout;
mod lazy_state;
mod materialize;
pub(crate) mod node_archives;
pub(crate) mod ordered_json;
pub(crate) mod perl_source;
mod resolver_inputs;
pub(crate) mod rootfs_packages;
pub(crate) mod scummvm;
pub(crate) mod shell;
mod shell_checks;
pub(crate) mod shell_demo;
pub(crate) mod shell_sdk;
mod staged_tree;

use image_file::{ImageFile, no_source, work_disk};

const USAGE: &str = "usage: xtask vfs-image build <manifest> <source-tree> -o <output> \
[--manifest-fragment <path>] [--repo-root <path>] [--sab-size <bytes>] \
[--max-size <bytes>] [--kernel-abi <n>] [--abi-snapshot-sha256 <sha256>] [--compress]\n\
With --base <disk> or --standalone-product, path#section selects one stage and path#* selects all stages.\n\
Use --selection <json> to apply only entries owned by selected packages.\n\
Use --metadata-json <file> for product export settings.\n\
Use --standalone-product to record the current ABI and validate a standalone product image.\n\
Use --product-overlay with --base to record the current ABI and validate a product overlay.\n\
Use --eager-overlay with --base to reuse lazy artifact declarations as resident files.\n\
Use --materialize-lazy <program-mirror> with --base to make every inherited deferred file resident,\n\
reading kandelo-lazy:programs/... from <program-mirror>/programs/... and checking each SHA-256;\n\
the output must then defer nothing.\n\
Use --created-by <name> or --metadata-json <file> for an eager overlay's metadata.\n\
Use --shell-derived with --base to bind a product to its exact shell input and verify its profile.\n\
Use --eager-budget <file> with --base and compression to enforce the image's eager-content limits.\n\
Use --reuse-inherited to keep matching standalone lazy files and symlinks from the base.\n\
Use --inherited-manifest <file> to keep files owned by the base's package graph.\n\
Use --resolver-artifacts to bind package artifacts to their exact dependency output directories.\n\
Use --artifact <name>=<path> to bind an eager file, staged tree or component disk supplied by a product recipe.\n\
Use --resolver-handoffs to install verified originals, runtime side modules and shared-memory variants.";
const DEFAULT_SAB_SIZE: u64 = 16 * 1024 * 1024;
const MAX_TIMESTAMP_SECONDS: u64 = ((1 << 53) - 1) / 1000;
const PRODUCT_IMAGE_CREATOR: &str = "images/vfs/scripts/saveImage";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Metadata<'a> {
    version: u32,
    kernel_abi: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    abi_snapshot_sha256: Option<&'a str>,
    created_by: &'a str,
}

#[derive(Debug)]
enum Content {
    Directory,
    ImportedDirectory,
    File(Option<PathBuf>),
    Generated(Vec<u8>),
    /// Taken out of another image.
    Copied(image_file::Section),
    Artifact {
        path: PathBuf,
        source_path: Option<PathBuf>,
        lazy_url: Option<String>,
    },
    Tree(staged_tree::Declaration),
    ImageCopy(image_tree::Declaration),
    Lazy {
        url: String,
        size: u64,
        digest: Option<[u8; 32]>,
    },
    InheritedLazy {
        url: String,
    },
    InheritedResident,
    ArchiveMemberMetadata {
        url: String,
    },
    Link(String),
    Remove,
    RetireArchive(String),
    Archive(archives::Archive),
}

impl Content {
    fn is_directory(&self) -> bool {
        matches!(self, Self::Directory | Self::ImportedDirectory)
    }
}

struct Entry {
    location: String,
    path: String,
    mode: u32,
    uid: u32,
    gid: u32,
    group: Option<String>,
    package: Option<String>,
    id: Option<String>,
    requires: Vec<String>,
    replaces: Vec<String>,
    materialize: bool,
    inheritance: Option<inherit::File>,
    chmod: bool,
    content: Content,
}

impl Entry {
    fn replaced_archive(&self) -> Option<&str> {
        match &self.content {
            Content::Archive(archive) => archive.replaces_archive.as_deref(),
            Content::RetireArchive(url) => Some(url),
            _ => None,
        }
    }
}

fn canonical_path(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|rest| {
            !rest.contains(['\\', '\0']) && rest.split('/').all(|p| !matches!(p, "" | "." | ".."))
        })
}

fn digest(input: &str) -> Result<[u8; 32], String> {
    if input.len() != 64
        || !input
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("expected a 64-character lowercase SHA-256".into());
    }
    let mut digest = [0; 32];
    for (out, bytes) in digest.iter_mut().zip(input.as_bytes().chunks_exact(2)) {
        let pair = std::str::from_utf8(bytes).expect("validated ASCII hex");
        *out = u8::from_str_radix(pair, 16).expect("validated ASCII hex");
    }
    Ok(digest)
}

fn valid_name(name: &str, uppercase: bool) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (uppercase && byte.is_ascii_uppercase())
                || b"._-".contains(&byte)
        })
}

fn parse_replacements(value: &str) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    if !value
        .split(',')
        .all(|path| path != "/" && canonical_path(path) && seen.insert(path))
    {
        return Err("replaces= must list unique canonical absolute paths below /".into());
    }
    Ok(value.split(',').map(String::from).collect())
}

fn parse_entry(line: &str, location: String) -> Result<Option<Entry>, String> {
    let mut fields = line
        .split_whitespace()
        .take_while(|word| !word.starts_with('#'))
        .peekable();
    let Some(path) = fields.next() else {
        return Ok(None);
    };
    if path == "copy" {
        return image_tree::parse(fields, &location)
            .map(Some)
            .map_err(|error| format!("{location}: {error}"));
    }
    if matches!(path, "remove" | "replace-archive") {
        let operand = fields
            .next()
            .ok_or_else(|| format!("{location}: {path} requires an argument"))?;
        let content = if path == "remove" {
            if operand == "/" || !canonical_path(operand) {
                return Err(format!(
                    "{location}: remove requires a canonical path below /"
                ));
            }
            Content::Remove
        } else {
            archives::validate_replaced_archive(operand)
                .map_err(|error| format!("{location}: {error}"))?;
            Content::RetireArchive(operand.into())
        };
        let package = match fields.next() {
            None => None,
            Some(field) => Some(
                field
                    .strip_prefix("package=")
                    .filter(|name| valid_name(name, false) && fields.next().is_none())
                    .ok_or_else(|| {
                        format!("{location}: expected {path} <argument> [package=<owner>]")
                    })?
                    .to_owned(),
            ),
        };
        return Ok(Some(Entry {
            location,
            path: operand.into(),
            mode: 0,
            uid: 0,
            gid: 0,
            group: None,
            package,
            id: None,
            requires: Vec::new(),
            replaces: Vec::new(),
            materialize: false,
            inheritance: None,
            chmod: false,
            content,
        }));
    }
    if matches!(path, "archive" | "lazy-archive") {
        return archives::Archive::parse(path == "lazy-archive", fields)
            .map(|archive| {
                Some(Entry {
                    path: archive.base.clone(),
                    location: location.clone(),
                    mode: 0,
                    uid: archive.uid,
                    gid: archive.gid,
                    group: None,
                    package: archive.package.clone(),
                    id: archive.id.clone(),
                    requires: Vec::new(),
                    replaces: archive.replaces.clone(),
                    materialize: false,
                    inheritance: None,
                    chmod: false,
                    content: Content::Archive(archive),
                })
            })
            .map_err(|error| format!("{location}: {error}"));
    }
    let result = (|| {
        if !canonical_path(path) {
            return Err(format!("{path:?} is not a canonical absolute POSIX path"));
        }
        let kind = fields.next().ok_or("expected a node type")?;
        let mode = fields.next().ok_or("expected an octal mode")?;
        if !mode.bytes().all(|digit| matches!(digit, b'0'..=b'7')) {
            return Err(format!("invalid octal mode {mode:?}"));
        }
        let mode =
            u32::from_str_radix(mode, 8).map_err(|_| format!("invalid octal mode {mode:?}"))?;
        let mut owner = || {
            if fields.peek().is_some_and(|field| !field.contains('=')) {
                let field = fields.next().expect("peeked owner");
                if !field.bytes().all(|digit| digit.is_ascii_digit()) {
                    return Err(format!("invalid numeric owner {field:?}"));
                }
                field
                    .parse::<u32>()
                    .map(Some)
                    .map_err(|_| format!("invalid numeric owner {field:?}"))
            } else {
                Ok(None)
            }
        };
        let uid = owner()?.unwrap_or_default();
        let numeric_gid = owner()?;
        let gid = numeric_gid.unwrap_or_default();
        let mut extras = BTreeMap::new();
        for field in fields {
            let (key, value) = field.split_once('=').ok_or("expected key=value")?;
            if key.is_empty() || value.is_empty() || extras.insert(key, value).is_some() {
                return Err(format!("empty or duplicate field {field:?}"));
            }
        }
        let package = extras.remove("package");
        let group = extras.remove("group");
        if let Some(group) = group
            && (!matches!(kind, "d" | "f") || numeric_gid.is_some() || !valid_name(group, false))
        {
            return Err("group= requires a directory or file without a numeric GID".into());
        }
        let id = extras.remove("id");
        for (field, name) in [("package", package), ("id", id)] {
            if let Some(name) = name
                && !valid_name(name, field == "id")
            {
                return Err(format!("invalid {field}={name}"));
            }
        }
        let requires = extras.remove("requires").map_or_else(Vec::new, |value| {
            value.split(',').map(String::from).collect()
        });
        if !requires.is_empty() {
            if package.is_none() {
                return Err("requires= needs an owning package=".into());
            }
            let mut seen = BTreeSet::new();
            if !requires
                .iter()
                .all(|name| valid_name(name, false) && seen.insert(name))
            {
                return Err("requires= must list unique package names".into());
            }
        }
        let replaces = extras
            .remove("replaces")
            .map(parse_replacements)
            .transpose()?
            .unwrap_or_default();
        let materialize = match extras.remove("materialize") {
            None => false,
            Some("in-place") => true,
            Some(_) => return Err("expected materialize=in-place".into()),
        };
        let inheritance = extras
            .remove("inherit")
            .map(inherit::File::parse)
            .transpose()?;
        let chmod = match extras.remove("chmod") {
            None => false,
            Some("always") if kind == "d" => true,
            Some(_) => return Err("chmod=always applies to a directory".into()),
        };
        let content = match kind {
            "d" if extras.contains_key("artifact") => {
                if package.is_none() {
                    return Err("a staged tree requires package=".into());
                }
                Content::Tree(staged_tree::Declaration::parse(&mut extras)?)
            }
            "d" => Content::Directory,
            "f" if extras.contains_key("archive_member") => {
                let url = extras
                    .remove("archive_member")
                    .expect("checked archive_member=");
                if package.is_none()
                    || !url
                        .strip_prefix("kandelo-lazy:")
                        .is_some_and(|path| !path.is_empty())
                    || !replaces.is_empty()
                {
                    return Err("archive_member= requires a kandelo-lazy: address and package= without replaces=".into());
                }
                Content::ArchiveMemberMetadata { url: url.into() }
            }
            "f" if extras.contains_key("artifact") => Content::Artifact {
                path: extras.remove("artifact").expect("checked artifact=").into(),
                source_path: extras.remove("artifact_src").map(PathBuf::from),
                lazy_url: extras.remove("lazy_url").map(String::from),
            },
            "f" => match extras.remove("lazy_url") {
                Some(url) => {
                    let size = extras
                        .remove("lazy_size")
                        .ok_or("lazy_url= requires lazy_size=")?;
                    if !size.bytes().all(|digit| digit.is_ascii_digit()) {
                        return Err("invalid lazy_size=".into());
                    }
                    let size = size.parse().map_err(|_| "invalid lazy_size=")?;
                    let digest = extras.remove("lazy_sha256").map(digest).transpose()?;
                    if mode & 0o6000 != 0 && digest.is_none() {
                        return Err("a set-ID lazy file requires lazy_sha256=".into());
                    }
                    Content::Lazy {
                        url: url.into(),
                        size,
                        digest,
                    }
                }
                None => Content::File(extras.remove("src").map(PathBuf::from)),
            },
            "l" => Content::Link(
                extras
                    .remove("target")
                    .ok_or("symlink requires target=")?
                    .into(),
            ),
            _ => return Err(format!("unsupported node type {kind:?}")),
        };
        if let Some(key) = extras.keys().next() {
            return Err(format!("unsupported field {key:?} for node type {kind:?}"));
        }
        if path == "/" && !matches!(content, Content::Directory | Content::Tree(_)) {
            return Err("the root path must be a directory".into());
        }
        if materialize
            && (!replaces.is_empty()
                || !matches!(
                    content,
                    Content::File(Some(_)) | Content::Artifact { lazy_url: None, .. }
                ))
        {
            return Err(
                "materialize=in-place requires an eager src= or artifact= file without replaces="
                    .into(),
            );
        }
        if let Some(rule) = &inheritance {
            let has_fallback = matches!(
                content,
                Content::File(Some(_)) | Content::Artifact { lazy_url: None, .. }
            );
            if materialize
                || !replaces.is_empty()
                || group.is_some()
                || match rule {
                    inherit::File::Required => !matches!(content, Content::File(None)),
                    _ => !has_fallback,
                }
            {
                return Err("inherit=required needs a file with no source; inherit=prefer or inherit=set:<name> needs an eager source".into());
            }
        }
        if chmod && !matches!(content, Content::Directory) {
            return Err("chmod=always applies to a plain directory".into());
        }
        Ok((
            mode,
            uid,
            gid,
            group,
            package,
            id,
            requires,
            replaces,
            materialize,
            inheritance,
            chmod,
            content,
        ))
    })();
    let (
        mode,
        uid,
        gid,
        group,
        package,
        id,
        requires,
        replaces,
        materialize,
        inheritance,
        chmod,
        content,
    ) = result.map_err(|error: String| format!("{location}: {error}"))?;
    Ok(Some(Entry {
        location,
        path: path.into(),
        mode,
        uid,
        gid,
        group: group.map(String::from),
        package: package.map(String::from),
        id: id.map(String::from),
        requires,
        replaces,
        materialize,
        inheritance,
        chmod,
        content,
    }))
}

fn read_manifest(paths: &[&str]) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for path in paths {
        entries.extend(read_entries(path, None)?);
    }
    if let Some(entry) = entries.iter().find(|entry| {
        entry.materialize
            || entry.inheritance.is_some()
            || !entry.replaces.is_empty()
            || entry.group.is_some()
            || matches!(entry.content, Content::Remove)
            || entry.replaced_archive().is_some()
            || matches!(entry.content, Content::ArchiveMemberMetadata { .. })
    }) {
        let field = if matches!(entry.content, Content::Remove) {
            "remove"
        } else if matches!(entry.content, Content::ArchiveMemberMetadata { .. }) {
            "archive_member="
        } else if entry.group.is_some() {
            "group="
        } else if entry.materialize {
            "materialize="
        } else if entry.inheritance.is_some() {
            "inherit="
        } else if entry.replaced_archive().is_some() {
            "replaces_archive="
        } else {
            "replaces="
        };
        return Err(format!(
            "{}: {field} requires an imported base image",
            entry.location
        ));
    }
    validate_manifest_entries(&entries)?;
    Ok(entries)
}

fn section_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn section_heading(line: &str) -> Option<&str> {
    let mut parts = line.split_whitespace();
    if parts.next() != Some("#") || parts.next() != Some("@section") {
        return None;
    }
    parts
        .next()
        .filter(|name| section_name(name) && parts.next().is_none())
}

fn include_fields(line: &str) -> Option<impl Iterator<Item = &str>> {
    let mut fields = line.split_whitespace();
    if fields.next() == Some("#") && fields.next() == Some("@include") {
        Some(fields)
    } else {
        None
    }
}

fn read_sectioned_manifest(path: &Path) -> Result<Vec<(String, Vec<Entry>)>, String> {
    let source =
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut stages: Vec<(String, Vec<Entry>)> = Vec::new();
    let mut seen = BTreeSet::new();
    let mut in_section = false;
    for (index, line) in source.lines().enumerate() {
        let location = format!("{} line {}", path.display(), index + 1);
        if let Some(mut fields) = include_fields(line) {
            let invalid =
                || format!("{location}: expected # @include <relative manifest>#<section>");
            let reference = fields
                .next()
                .filter(|_| fields.next().is_none())
                .ok_or_else(invalid)?;
            let (relative, section) = reference
                .rsplit_once('#')
                .filter(|(relative, section)| {
                    relative.ends_with(".kandelo-manifest") && section_name(section)
                })
                .ok_or_else(invalid)?;
            let relative = Path::new(relative);
            artifact::portable(relative).map_err(|error| format!("{location}: {error}"))?;
            let parent = path
                .canonicalize()
                .map_err(|error| format!("{location}: {error}"))?;
            let parent = parent.parent().ok_or_else(invalid)?;
            let included = parent.join(relative);
            artifact::checked_absolute(&included)
                .map_err(|error| format!("{location}: {error}"))?;
            if !seen.insert(reference) {
                return Err(format!("{location}: duplicate include {reference}"));
            }
            let entries = read_entries(artifact::text_path(&included)?, Some(section))
                .map_err(|error| format!("{location}: {error}"))?;
            stages.push((reference.into(), entries));
            in_section = false;
        } else if let Some(name) = section_heading(line) {
            if !seen.insert(name) {
                return Err(format!("{location}: duplicate section {name}"));
            }
            stages.push((name.into(), Vec::new()));
            in_section = true;
        } else if let Some(entry) = parse_entry(line, location)? {
            if !in_section {
                return Err(format!("{}: declaration outside a section", entry.location));
            }
            let (_, entries) = stages.last_mut().expect("current section");
            entries.push(entry);
        }
    }
    if stages.is_empty() {
        return Err(format!("{}: manifest has no sections", path.display()));
    }
    Ok(stages)
}

fn read_entries(path: &str, section: Option<&str>) -> Result<Vec<Entry>, String> {
    let source = fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    let mut entries = Vec::new();
    let mut selected = section.is_none();
    let mut found = selected;
    for (index, line) in source.lines().enumerate() {
        let location = format!("{path} line {}", index + 1);
        if include_fields(line).is_some() {
            if section.is_none() {
                return Err(format!(
                    "{location}: apply included stages with --base and {path}#*"
                ));
            }
            selected = false;
            continue;
        }
        if let (Some(section), Some(name)) = (section, section_heading(line)) {
            selected = name == section;
            if selected && found {
                return Err(format!("{location}: duplicate section {section}"));
            }
            found |= selected;
        }
        if selected {
            entries.extend(parse_entry(line, location)?);
        }
    }
    if !found {
        return Err(format!(
            "{path}: missing section {}",
            section.unwrap_or_default()
        ));
    }
    Ok(entries)
}

fn validate_manifest_entries(entries: &[Entry]) -> Result<(), String> {
    let mut paths = BTreeMap::<&str, &Entry>::new();
    for entry in entries
        .iter()
        .filter(|e| !matches!(e.content, Content::Archive(_) | Content::RetireArchive(_)))
    {
        if let Some(prior) = paths.insert(&entry.path, entry) {
            return Err(format!(
                "{}: duplicate path {:?}, declared at {}",
                entry.location, entry.path, prior.location
            ));
        }
    }
    for entry in paths.values() {
        for (index, _) in entry.path.match_indices('/').skip(1) {
            let ancestor = &entry.path[..index];
            if let Some(parent) = paths.get(ancestor)
                && !parent.content.is_directory()
                && !matches!(
                    &parent.content,
                    Content::Tree(_)
                        | Content::ImageCopy(image_tree::Declaration {
                            directory: true,
                            ..
                        })
                )
            {
                return Err(format!(
                    "{}: {:?} descends through non-directory {ancestor:?} at {}",
                    entry.location, entry.path, parent.location
                ));
            }
        }
    }
    Ok(())
}

fn build_file(
    entries: &[Entry],
    source_tree: &Path,
    repo: &Path,
    capacity: u64,
    timestamp: u64,
    metadata: &[u8],
    output: &Path,
) -> Result<ImageFile, String> {
    rootfs::set_now(KANDELO_REFERENCE_EPOCH_SECONDS as i64, 0);
    let result = build_tree(entries, source_tree, repo, capacity, timestamp, metadata, output);
    rootfs::reset();
    result
}

#[cfg(test)]
fn build(
    entries: &[Entry],
    source_tree: &Path,
    repo: &Path,
    capacity: u64,
    timestamp: u64,
    metadata: &[u8],
) -> Result<Vec<u8>, String> {
    let output = &repo.join("image");
    build_file(entries, source_tree, repo, capacity, timestamp, metadata, output)
        .map(|image| image.bytes())
}

/// Begin an image with nothing but `/`, in a work file on the disk where
/// `output` will be.
fn begin(output: &Path) -> Result<(), String> {
    rootfs::build_image(work_disk(output)?, 0o755, 0, 0)
        .map_err(|error| format!("begin an image: {error:?}"))
}

fn build_tree(
    entries: &[Entry],
    source_tree: &Path,
    repo: &Path,
    capacity: u64,
    timestamp: u64,
    metadata: &[u8],
    output: &Path,
) -> Result<ImageFile, String> {
    let archives = archives::plan(entries, repo)?;
    begin(output)?;
    apply_entries(entries, source_tree, repo, None)?;
    archives::install(archives, &mut 0)?;
    export_image(capacity, timestamp, metadata, output)
}

fn apply_entries(
    entries: &[Entry],
    source_tree: &Path,
    repo: &Path,
    overlay: Option<&BTreeSet<String>>,
) -> Result<(), String> {
    let mut dirs: Vec<_> = entries
        .iter()
        .filter(|entry| entry.content.is_directory() && (overlay.is_some() || entry.path != "/"))
        .collect();
    dirs.sort_by_key(|e| e.path.bytes().filter(|b| *b == b'/').count());
    let check = |entry: &Entry, result: Result<(), Errno>| {
        result.map_err(|error| format!("{}: {}: {error:?}", entry.location, entry.path))
    };
    for entry in dirs {
        let path = entry.path.as_bytes();
        if overlay.is_some() {
            check(
                entry,
                rootfs::mkdir_parents_checked(path, 0o755, 0, 0).map(|_| ()),
            )?;
            if rootfs::lstat(path).is_ok() {
                if entry.uid != 0
                    || entry.gid != 0
                    || matches!(entry.content, Content::ImportedDirectory)
                {
                    check(entry, rootfs::chown(path, entry.uid, entry.gid, false))?;
                }
                if entry.chmod || entry.mode != 0o755 || entry.uid != 0 || entry.gid != 0 {
                    check(entry, rootfs::chmod(path, entry.mode))?;
                }
                continue;
            }
        }
        check(entry, rootfs::mkdir(path, entry.mode, entry.uid, entry.gid))?;
    }
    let new_entries = || {
        entries
            .iter()
            .filter(|entry| !overlay.is_some_and(|paths| paths.contains(entry.path.as_str())))
    };
    let mut buffer = Vec::new();
    for entry in new_entries() {
        let path = entry.path.as_bytes();
        let open = |source: PathBuf| {
            let open = || {
                let file = fs::File::open(&source)?;
                Ok((file.metadata()?.len(), Box::new(file) as Box<dyn Read>))
            };
            open().map_err(|error: io::Error| {
                format!("{}: {}: {error}", entry.location, source.display())
            })
        };
        let ((length, mut contents), lazy_url) = match &entry.content {
            Content::File(src) => (
                open(match src {
                    Some(path) => repo.join(path),
                    None => source_tree.join(&entry.path[1..]),
                })?,
                None,
            ),
            Content::Artifact { path, lazy_url, .. } => {
                (open(repo.join(path))?, lazy_url.as_deref())
            }
            Content::Generated(bytes) => {
                ((bytes.len() as u64, Box::new(bytes.as_slice()) as Box<dyn Read>), None)
            }
            Content::Copied(bytes) => ((bytes.length(), Box::new(bytes.clone()) as Box<dyn Read>), None),
            Content::Tree(_) => {
                return Err(format!("{}: unbound staged tree", entry.location));
            }
            Content::Lazy { url, size, digest } => {
                check(
                    entry,
                    insert_standalone(entry, url, *size, digest.as_ref()),
                )?;
                continue;
            }
            Content::ArchiveMemberMetadata { .. } => {
                // chown may clear set-ID bits, so set the declared mode last.
                check(entry, rootfs::chown(path, entry.uid, entry.gid, false))?;
                check(entry, rootfs::chmod(path, entry.mode))?;
                continue;
            }
            _ => continue,
        };
        if entry.mode & 0o111 != 0 && entry.inheritance.is_some() && length == 0 {
            return Err(format!(
                "{}: executable fallback for {} is empty",
                entry.location, entry.path
            ));
        }
        let unreadable =
            |error: io::Error| format!("{}: read {}: {error}", entry.location, entry.path);
        if entry.materialize {
            let mut bytes = Vec::new();
            contents.read_to_end(&mut bytes).map_err(unreadable)?;
            compose::materialize(entry, &bytes)?;
        } else if let Some(url) = lazy_url {
            let (length, digest) = image_file::digest(contents).map_err(unreadable)?;
            check(entry, insert_standalone(entry, url, length, Some(&digest)))?;
        } else {
            if overlay.is_some() {
                check(
                    entry,
                    rootfs::mkdir_parents_checked(path, 0o755, 0, 0).map(|_| ()),
                )?;
            }
            write_resident_file(path, entry.mode, entry.uid, entry.gid, &mut contents, &mut buffer)
                .map_err(|error| format!("{}: {}: {error}", entry.location, entry.path))?;
        }
    }
    for entry in new_entries() {
        if let Content::Link(target) = &entry.content {
            check(
                entry,
                rootfs::symlink(
                    target.as_bytes(),
                    entry.path.as_bytes(),
                    entry.uid,
                    entry.gid,
                ),
            )?;
        }
    }
    Ok(())
}

/// Save the tree as an image of the given size. It is an error when the tree
/// does not fit.
fn export_image(
    capacity: u64,
    timestamp: impl Into<Option<u64>>,
    metadata: &[u8],
    output: &Path,
) -> Result<ImageFile, String> {
    let (image, declared) = write_image(capacity, timestamp.into(), metadata, output)?;
    let block = runtime_core::kifs_v3::BLOCK_BYTES as u64;
    if declared > capacity.next_multiple_of(block) {
        return Err(format!("image does not fit its declared capacity of {capacity} bytes"));
    }
    Ok(image)
}

/// Save the tree as an image of at least the given size.
fn export_growing_image(
    capacity: u64,
    timestamp: Option<u64>,
    metadata: &[u8],
    output: &Path,
) -> Result<ImageFile, String> {
    write_image(capacity, timestamp, metadata, output).map(|(image, _)| image)
}

fn write_image(
    capacity: u64,
    timestamp: Option<u64>,
    metadata: &[u8],
    output: &Path,
) -> Result<(ImageFile, u64), String> {
    rootfs::set_image_options(capacity, timestamp, metadata)
        .map_err(|e| format!("set image options: {e:?}"))?;
    let image = ImageFile::create(output)?;
    let declared = rootfs::export_volume(image.storage(), None)
        .map_err(|e| format!("export image: {e:?}"))?;
    Ok((image, declared))
}

fn insert_standalone(
    entry: &Entry,
    url: &str,
    size: u64,
    digest: Option<&[u8; 32]>,
) -> Result<(), Errno> {
    let path = entry.path.as_bytes();
    rootfs::mkdir_parents_checked(path, 0o755, 0, 0)?;
    rootfs::insert_lazy_file(
        path,
        0,
        b"",
        size,
        entry.mode,
        0,
        0,
        url.as_bytes(),
        digest.map_or(&[], |digest| digest.as_slice()),
        url.as_bytes(),
    )?;
    rootfs::chown(path, entry.uid, entry.gid, false)?;
    rootfs::chmod(path, entry.mode)
}

fn write_resident_file(
    path: &[u8],
    mode: u32,
    uid: u32,
    gid: u32,
    contents: &mut dyn Read,
    buffer: &mut Vec<u8>,
) -> Result<(), String> {
    buffer.resize(1 << 20, 0);
    let mut offset = 0;
    loop {
        let mut filled = 0;
        while filled < buffer.len() {
            match contents.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        // An empty file is written once too.
        if filled != 0 || offset == 0 {
            let written =
                rootfs::write_file_at(path, offset, &buffer[..filled], mode, offset == 0, no_source)
                    .map_err(|error| format!("{error:?}"))?;
            if written != filled {
                return Err("short write".into());
            }
        }
        offset += filled as i64;
        if filled < buffer.len() {
            break;
        }
    }
    rootfs::chown(path, uid, gid, false).map_err(|error| format!("{error:?}"))
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [manifest, source_tree, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let mut manifests = vec![manifest.as_str()];
    let mut repo = Path::new(".");
    let mut output = None;
    let mut sab_size = DEFAULT_SAB_SIZE;
    let mut capacity = None;
    let mut kernel_abi = None;
    let mut snapshot = None;
    let mut base = None;
    let mut selection = None;
    let mut inherited_manifest = None;
    let mut materialize_lazy = None;
    let mut overlay_metadata = None;
    let mut created_by = None;
    let mut shell_derived = false;
    let mut standalone_product = false;
    let mut product_overlay = false;
    let mut eager_overlay = false;
    let mut eager_budget_path = None;
    let mut resolver_artifacts = false;
    let mut resolver_handoffs = false;
    let mut artifacts = BTreeMap::new();
    let mut reuse_inherited = false;
    let mut compress = false;
    let mut seen = BTreeSet::new();
    let mut rest = rest.iter().map(String::as_str);
    while let Some(option) = rest.next() {
        let key = if option == "-o" { "--output" } else { option };
        if !matches!(key, "--manifest-fragment" | "--artifact") && !seen.insert(key) {
            return Err(format!("duplicate option {key}"));
        }
        match key {
            "--compress" => {
                compress = true;
                continue;
            }
            "--resolver-artifacts" => {
                resolver_artifacts = true;
                continue;
            }
            "--resolver-handoffs" => {
                resolver_handoffs = true;
                continue;
            }
            "--reuse-inherited" => {
                reuse_inherited = true;
                continue;
            }
            "--shell-derived" => {
                shell_derived = true;
                continue;
            }
            "--standalone-product" => {
                standalone_product = true;
                continue;
            }
            "--product-overlay" => {
                product_overlay = true;
                continue;
            }
            "--eager-overlay" => {
                eager_overlay = true;
                continue;
            }
            _ => {}
        }
        let value = rest
            .next()
            .ok_or_else(|| format!("{key} requires a value"))?;
        match key {
            "--manifest-fragment" => manifests.push(value),
            "--artifact" => {
                let (name, path) = value
                    .split_once('=')
                    .ok_or("--artifact expects <name>=<path>")?;
                if !valid_name(name, true) || path.is_empty() {
                    return Err("invalid --artifact binding".into());
                }
                let path = fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
                artifact::checked_absolute(&path)?;
                if artifacts.insert(name.to_owned(), path).is_some() {
                    return Err(format!("duplicate --artifact binding for {name}"));
                }
            }
            "--base" => base = Some(Path::new(value)),
            "--selection" => selection = Some(Path::new(value)),
            "--inherited-manifest" => inherited_manifest = Some(Path::new(value)),
            "--materialize-lazy" => materialize_lazy = Some(Path::new(value)),
            "--metadata-json" => overlay_metadata = Some(Path::new(value)),
            "--created-by" => {
                if value.is_empty() || value.chars().any(char::is_control) {
                    return Err("--created-by must be a non-empty label".into());
                }
                created_by = Some(value);
            }
            "--eager-budget" => eager_budget_path = Some(Path::new(value)),
            "--repo-root" => repo = Path::new(value),
            "--output" => output = Some(value),
            "--sab-size" => sab_size = value.parse().map_err(|_| "invalid --sab-size")?,
            "--max-size" => capacity = Some(value.parse().map_err(|_| "invalid --max-size")?),
            "--kernel-abi" => kernel_abi = Some(value.parse().map_err(|_| "invalid --kernel-abi")?),
            "--abi-snapshot-sha256" => {
                digest(value)?;
                snapshot = Some(value);
            }
            _ => return Err(format!("unknown option {option}")),
        }
    }
    let output = output.ok_or("missing -o <output>")?;
    let compress = compress || output.ends_with(".zst");
    let output = Path::new(output);
    if standalone_product && (base.is_some() || kernel_abi.is_some() || overlay_metadata.is_some())
    {
        return Err(
            "--standalone-product builds without --base and supplies the ABI metadata".into(),
        );
    }
    if product_overlay
        && (base.is_none()
            || standalone_product
            || shell_derived
            || overlay_metadata.is_some()
            || kernel_abi.is_some())
    {
        return Err("--product-overlay requires --base and generates its own ABI metadata".into());
    }
    if created_by.is_some() && (!eager_overlay || overlay_metadata.is_some()) {
        return Err("--created-by requires --eager-overlay and supplies its metadata".into());
    }
    let compose_metadata = if eager_overlay {
        if base.is_none() || product_overlay || shell_derived || kernel_abi.is_some() {
            return Err("--eager-overlay requires --base and uses the current kernel ABI".into());
        }
        let metadata = if let Some(path) = overlay_metadata {
            compose::EagerMetadata::Json(path)
        } else {
            compose::EagerMetadata::CreatedBy(created_by.unwrap_or(PRODUCT_IMAGE_CREATOR))
        };
        compose::Metadata::EagerProduct(metadata)
    } else if product_overlay {
        compose::Metadata::ProductOverlay
    } else if shell_derived {
        if base.is_none() || overlay_metadata.is_some() {
            return Err("--shell-derived requires --base and generates its own metadata".into());
        }
        let value = capacity.unwrap_or(derived::STANDARD_CAPACITY);
        if !(derived::STANDARD_CAPACITY..=(1u64 << 53) - 1).contains(&value) {
            return Err("--shell-derived capacity must be at least the standard profile and fit in a safe integer".into());
        }
        capacity = Some(value);
        compose::Metadata::ShellDerived
    } else {
        overlay_metadata.map_or(compose::Metadata::Inherited, compose::Metadata::Json)
    };
    let eager_budget = eager_budget_path
        .map(|path| {
            if base.is_none() || !compress {
                return Err("--eager-budget requires --base and a compressed output".to_owned());
            }
            eager_budget::Budget::load(path).map(|budget| (path, budget))
        })
        .transpose()?;
    let eager_budget = eager_budget.as_ref().map(|(path, budget)| (*path, budget));
    if resolver_handoffs && !resolver_artifacts {
        return Err("--resolver-handoffs requires --resolver-artifacts".into());
    }
    if inherited_manifest.is_some() && !(resolver_artifacts && reuse_inherited) {
        return Err(
            "--inherited-manifest requires --resolver-artifacts and --reuse-inherited".into(),
        );
    }
    if snapshot.is_some() && kernel_abi.is_none() {
        return Err("--abi-snapshot-sha256 requires --kernel-abi".into());
    }
    if overlay_metadata.is_some() && kernel_abi.is_some() {
        return Err(
            "--metadata-json supplies the ABI and cannot be combined with --kernel-abi".into(),
        );
    }
    let metadata = standalone_product
        .then_some(wasm_posix_shared::ABI_VERSION)
        .or(kernel_abi)
        .map(|kernel_abi| {
            serde_json::to_vec(&Metadata {
                version: 1,
                kernel_abi,
                abi_snapshot_sha256: snapshot,
                created_by: if standalone_product {
                    PRODUCT_IMAGE_CREATOR
                } else {
                    "mkrootfs build"
                },
            })
        })
        .transpose()
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let epoch = match std::env::var("SOURCE_DATE_EPOCH") {
        Ok(value)
            if shell_derived
                && value != "0"
                && (value.starts_with('0') || !value.bytes().all(|byte| byte.is_ascii_digit())) =>
        {
            return Err("SOURCE_DATE_EPOCH must be a non-negative whole second".into());
        }
        Ok(value) => value
            .parse::<u64>()
            .map_err(|_| "invalid SOURCE_DATE_EPOCH")?,
        Err(std::env::VarError::NotPresent) => KANDELO_REFERENCE_EPOCH_SECONDS,
        Err(error) => return Err(error.to_string()),
    };
    if epoch > MAX_TIMESTAMP_SECONDS {
        return Err("SOURCE_DATE_EPOCH exceeds the supported range".into());
    }
    let standalone_capacity = || {
        let capacity = match capacity {
            Some(value) => value,
            None => sab_size
                .checked_mul(4)
                .ok_or("default capacity overflows")?,
        };
        if sab_size == 0 || capacity < sab_size || capacity > i64::MAX as u64 {
            return Err("capacity must cover a positive --sab-size and fit in i64");
        }
        Ok(capacity)
    };
    if base.is_none() {
        for flag in [
            "--selection",
            "--resolver-handoffs",
            "--inherited-manifest",
            "--reuse-inherited",
            "--materialize-lazy",
        ] {
            if seen.contains(flag) {
                return Err(format!("{flag} requires --base"));
            }
        }
    }
    let staged_product = standalone_product && manifests.iter().any(|path| path.contains('#'));
    let (image, eager_content) = if base.is_some() || staged_product {
        if base.is_some() && (kernel_abi.is_some() || seen.contains("--sab-size")) {
            return Err(
                "--base inherits ABI metadata and uses --max-size to override capacity".into(),
            );
        }
        let (capacity, compose_metadata) = if staged_product {
            (
                Some(standalone_capacity()?),
                compose::Metadata::Standalone(&metadata),
            )
        } else {
            (capacity, compose_metadata)
        };
        compose::run(
            base,
            &manifests,
            compose::Inputs {
                source_tree: Path::new(source_tree),
                repo,
                resolver_artifacts,
                resolver_handoffs,
                reuse_inherited,
                inherited_manifest,
                materialize_lazy,
            },
            compose::Export {
                capacity,
                metadata: compose_metadata,
                eager_budget,
                timestamp: epoch * 1000,
                output,
            },
            selection,
            &artifacts,
        )?
    } else {
        let capacity = standalone_capacity()?;
        let entries = staged_tree::bind(read_manifest(&manifests)?, &artifacts)?;
        let mut entries = image_tree::bind(entries, &artifacts)?;
        if resolver_artifacts {
            let inherited = BTreeMap::new();
            for entry in &mut entries {
                compose::bind_artifact(entry, None, &inherited)
                    .map_err(|error| format!("{}: {error}", entry.location))?;
            }
        }
        validate_manifest_entries(&entries)?;
        let metadata = match overlay_metadata {
            Some(path) => compose::standalone_metadata(path)?,
            None => metadata,
        };
        let image = build_file(
            &entries,
            Path::new(source_tree),
            repo,
            capacity,
            epoch * 1000,
            &metadata,
            output,
        )?;
        (image, None)
    };
    if standalone_product {
        validate_product_image(&image, Some(standalone_capacity()?))?;
    }
    image.save(output, compress, |stored| match (eager_budget, eager_content) {
        (Some((path, budget)), Some(content)) => budget.check(path, &content, Some(stored)),
        _ => Ok(()),
    })
}

fn validate_product_image(image: &ImageFile, capacity: Option<u64>) -> Result<(), String> {
    use runtime_core::{
        image_policy::{self, PolicyViolation},
        image_reader::ImageReader,
    };
    let fs = ImageReader::open(image)
        .map_err(|error| format!("inspect product image: {error:?}"))?;
    if let Some(capacity) = capacity {
        if image.length()? > capacity {
            return Err(format!(
                "product image does not fit its {capacity}-byte profile"
            ));
        }
        image_policy::check_capacity(&fs, capacity)
            .map_err(|error| format!("validate product image capacity: {error:?}"))?;
    }
    let abi = wasm_posix_shared::ABI_VERSION;
    let contract = crate::local_abi_identity::local_abi_contract_digest(&crate::repo_root(), abi)?;
    image_policy::check_wasm_artifacts(&fs, abi, Some(&contract), &[]).map_err(
        |violation| match violation {
            PolicyViolation::StaleWasmArtifacts { failures } => {
                format!(
                    "product image has invalid Wasm artifacts:\n{}",
                    failures.join("\n")
                )
            }
            error => format!("validate product image Wasm artifacts: {error:?}"),
        },
    )
}

#[cfg(test)]
fn compress_image(image: &[u8]) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    image_file::compress_image(image, image.len() as u64, &mut output)?;
    Ok(output)
}

// Image commands normally run in separate processes. Tests share the one
// process-wide rootfs, so hold a guard across each test's resets and exports.
#[cfg(test)]
pub(super) fn lock_image_state_for_test() -> std::sync::MutexGuard<'static, ()> {
    static IMAGE_STATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    IMAGE_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resolved_lazy_file_with_url_fragment() {
        let line = format!(
            "/bin/tool f 4755 10 20 lazy_url=https://example.invalid/tool#v1 lazy_size=42 lazy_sha256={} # comment",
            "01".repeat(32),
        );
        let entry = parse_entry(&line, "packages line 3".into())
            .unwrap()
            .unwrap();
        assert_eq!((entry.mode, entry.uid, entry.gid), (0o4755, 10, 20));
        let Content::Lazy { url, size, digest } = entry.content else {
            panic!("expected a deferred file");
        };
        assert_eq!(url, "https://example.invalid/tool#v1");
        assert_eq!(size, 42);
        assert_eq!(digest, Some([1; 32]));
    }

    #[test]
    fn rejects_an_unverified_set_id_file() {
        let Err(error) = parse_entry(
            "/bin/tool f 4755 lazy_url=kandelo-lazy:programs/tool.wasm lazy_size=42",
            "packages line 3".into(),
        ) else {
            panic!("expected an error for a set-ID file without a digest");
        };
        assert_eq!(
            error,
            "packages line 3: a set-ID lazy file requires lazy_sha256="
        );
    }

    /// The grammar contract the TypeScript parser's tests covered, against
    /// the one parser that remains.
    #[test]
    fn parses_the_manifest_grammar() {
        let parse = |line: &str| parse_entry(line, "test line 1".into());
        let ok = |line: &str| parse(line).unwrap().expect("a declaration");
        let err = |line: &str, expected: &str| {
            let Err(error) = parse(line) else {
                panic!("{line:?} was accepted")
            };
            assert!(error.contains(expected), "{line:?}: {error}");
            assert!(error.starts_with("test line 1: "), "{error}");
        };

        // Nodes, owners and modes.
        let dir = ok("/home/maker d 0700 1000 1000");
        assert!(matches!(dir.content, Content::Directory));
        assert_eq!((dir.mode, dir.uid, dir.gid), (0o700, 1000, 1000));
        let file = ok("/etc/passwd f 644");
        assert!(matches!(file.content, Content::File(None)));
        assert_eq!((file.mode, file.uid, file.gid), (0o644, 0, 0));
        assert_eq!(ok("/x f 0644 7").gid, 0);
        assert!(matches!(
            ok("/x f 0644 src=a/b").content,
            Content::File(Some(_))
        ));
        assert!(matches!(ok("/x l 0777 target=/y").content, Content::Link(ref t) if t == "/y"));
        for (line, expected) in [
            ("/x f 0844", "invalid octal mode"),
            ("/x f rw", "invalid octal mode"),
            ("/x d", "expected an octal mode"),
            ("/x", "expected a node type"),
            ("/x q 0644", "unsupported node type"),
            ("/dev/null c 0666 major=1 minor=3", "unsupported node type"),
            ("/dev/sda b 0660 major=8 minor=0", "unsupported node type"),
            ("/x f 0644 bogus=1", "unsupported field"),
            ("/x f 0644 7 8 nonsense", "expected key=value"),
            ("/x d 0755 abc", "invalid numeric owner"),
            ("x d 0755", "canonical absolute POSIX path"),
            ("/x l 0777", "symlink requires target="),
            ("/x l 0777 target=", "empty or duplicate field"),
            ("/x f 0644 src=a src=b", "empty or duplicate field"),
        ] {
            err(line, expected);
        }

        // Comments and whitespace; `#` inside a value is part of the value.
        assert!(parse("").unwrap().is_none());
        assert!(parse("# a comment").unwrap().is_none());
        assert!(parse("   # indented").unwrap().is_none());
        assert_eq!(ok("/etc d 0755 # trailing").mode, 0o755);
        assert_eq!(ok("/etc\td \t 0750").mode, 0o750);
        assert!(matches!(ok("/x l 0777 target=/a#b").content, Content::Link(ref t) if t == "/a#b"));
        assert!(
            matches!(ok("/x f 0644 src=a#b").content, Content::File(Some(ref p)) if p == Path::new("a#b"))
        );

        // Lazy files and set-ID bits.
        let digest = "ab".repeat(32);
        assert!(matches!(
            ok("/x f 0755 lazy_url=kandelo-lazy:x lazy_size=3").content,
            Content::Lazy {
                size: 3,
                digest: None,
                ..
            }
        ));
        ok(&format!(
            "/x f 4755 lazy_url=u lazy_size=3 lazy_sha256={digest}"
        ));
        assert_eq!(ok("/x f 4755").mode, 0o4755);
        for (line, expected) in [
            ("/x f 0755 lazy_url=u", "lazy_url= requires lazy_size="),
            ("/x f 0755 lazy_size=3", "unsupported field"),
            (
                "/x f 0755 lazy_url=u lazy_size=3 src=s",
                "unsupported field",
            ),
            (
                "/x f 4755 lazy_url=u lazy_size=3",
                "set-ID lazy file requires lazy_sha256=",
            ),
            (
                "/x f 2755 lazy_url=u lazy_size=3",
                "set-ID lazy file requires lazy_sha256=",
            ),
            (
                "/x f 0755 lazy_url=u lazy_size=3 lazy_sha256=ABC",
                "64-character lowercase SHA-256",
            ),
            ("/x f 0755 lazy_url=u lazy_size=-3", "invalid lazy_size="),
        ] {
            err(line, expected);
        }

        // Artifacts, overlays and package ownership.
        assert!(matches!(
            ok("/bin/app f 4755 artifact=programs/app.wasm lazy_url=kandelo-lazy:programs/app.wasm package=app").content,
            Content::Artifact { lazy_url: Some(_), .. }
        ));
        let tree = ok(
            "/usr/share/tool d 0750 12 34 artifact=runtime artifact_src=share/tool package=tool",
        );
        assert!(matches!(tree.content, Content::Tree(_)));
        assert_eq!((tree.uid, tree.gid), (12, 34));
        let named = ok("/bin/tool f 0755 src=t id=tool replaces=/bin/tool,/bin/alias");
        assert_eq!(named.replaces, ["/bin/tool", "/bin/alias"]);
        assert_eq!(
            ok("/rule f 0644 src=r package=importer requires=python,unzip").requires,
            ["python", "unzip"]
        );
        for (line, expected) in [
            (
                "/x f 0644 src=t materialize=always",
                "expected materialize=in-place",
            ),
            (
                "/bin/app f 0755 artifact=app src=other",
                "unsupported field",
            ),
            (
                "/bin/app l 0777 target=/bin/other artifact=app",
                "unsupported field",
            ),
            (
                "/bin/app f 0755 artifact=app package=../app",
                "invalid package",
            ),
            (
                "/bin/tool f 0755 replaces=/usr/../bin/tool",
                "unique canonical absolute paths",
            ),
            (
                "/target d 0755 artifact_src=share/tool package=tool",
                "unsupported field",
            ),
            (
                "/target d 0755 artifact=runtime artifact_src=share/tool",
                "staged tree requires package=",
            ),
            (
                "/target d 0755 artifact=runtime lazy_url=kandelo-lazy:r package=tool",
                "unsupported field",
            ),
            (
                "/rule f 0644 src=r requires=python",
                "requires= needs an owning package=",
            ),
            (
                "/rule f 0644 src=r package=i requires=",
                "empty or duplicate field",
            ),
            (
                "/rule f 0644 src=r package=i requires=python,python",
                "unique package names",
            ),
            (
                "/rule f 0644 src=r package=i requires=python,../unzip",
                "unique package names",
            ),
        ] {
            err(line, expected);
        }
        for source in [
            "/usr/share",
            "../share",
            "share//tool",
            "share/./tool",
            "share/tool/",
            "share\\tool",
        ] {
            err(
                &format!("/target d 0755 artifact=runtime artifact_src={source} package=tool"),
                "canonical relative artifact path",
            );
        }
    }

    #[test]
    fn parses_archive_directives() {
        let archive = |line: &str| match parse_entry(line, "test line 1".into()) {
            Ok(Some(Entry {
                content: Content::Archive(archive),
                ..
            })) => Ok(archive),
            Ok(_) => panic!("{line:?} is not an archive"),
            Err(error) => Err(error),
        };
        let eager = archive("archive url=./runtime.zip").unwrap();
        let mut out = serde_json::Map::new();
        eager.describe(&mut out);
        assert_eq!(
            serde_json::Value::Object(out),
            serde_json::json!({ "url": "./runtime.zip", "base": "/", "fmode": 0o644,
                "dmode": 0o755, "fmodePolicy": "fixed", "uid": 0, "gid": 0 })
        );
        let full = archive("archive url=x.zip base=/usr fmode=0640 dmode=0750 uid=3 gid=4 fmode_policy=preserve-executable package=p id=A").unwrap();
        assert_eq!((full.base.as_str(), full.uid, full.gid), ("/usr", 3, 4));
        // `=` and `#` inside the URL are part of it.
        let mut out = serde_json::Map::new();
        archive("archive url=./x.zip?a=b#frag")
            .unwrap()
            .describe(&mut out);
        assert_eq!(out["url"], "./x.zip?a=b#frag");
        let lazy = archive("lazy-archive url=https://example.test/tool.zip src=programs/tool.zip base=/usr fmode=0750 dmode=0755 uid=3 gid=4 package=tool").unwrap();
        assert_eq!(lazy.source(), "programs/tool.zip");
        assert!(
            archive("lazy-archive url=x.zst format=zstd member=bin/x")
                .unwrap()
                .is_zstd()
        );
        for (line, expected) in [
            ("archive base=/usr", "archive requires url="),
            ("archive url=", "empty or duplicate archive field"),
            ("archive url=x.zip fmode=0844", "invalid fmode="),
            ("archive url=x.zip dmode=rw", "invalid dmode="),
            ("archive url=x.zip uid=+1", "invalid uid="),
            ("archive url=x.zip uid=x", "invalid uid="),
            (
                "archive url=x.zip base=usr",
                "canonical absolute POSIX path",
            ),
            (
                "archive url=x.zip base=",
                "empty or duplicate archive field",
            ),
            ("archive url=x.zip bogus=1", "unsupported archive field"),
            ("archive url=x.zip nonsense", "expected archive key=value"),
            (
                "archive url=x.zip fmode_policy=loose",
                "invalid archive fmode_policy=",
            ),
            (
                "lazy-archive url=app.zip required=x",
                "unsupported archive field",
            ),
            (
                "archive url=app.zip required=x",
                "unsupported archive field",
            ),
            (
                "lazy-archive url=app.zip url=other.zip",
                "empty or duplicate archive field",
            ),
            ("lazy-archive url=x.zst format=zstd", "member="),
            (
                "lazy-archive url=x.zst member=../x format=zstd",
                "canonical relative",
            ),
            ("lazy-archive url=x.zip member=x format=zstd", ".zst URL"),
            ("lazy-archive url=x.zip member=x", "only it takes member="),
            (
                "archive url=x.zip member=x",
                "member= requires a lazy archive",
            ),
            (
                "lazy-archive url=x.tar format=tar",
                "unsupported archive field",
            ),
            (
                "lazy-archive url=x.zip lazy_sha256=123",
                "unsupported archive field",
            ),
            (
                "lazy-archive url=x.zip fmode_policy=preserve-executable",
                "preserve-executable requires fmode=",
            ),
        ] {
            let Err(error) = archive(line) else {
                panic!("{line:?} was accepted")
            };
            assert!(error.contains(expected), "{line:?}: {error}");
        }
    }

    #[test]
    fn reports_the_file_and_line_of_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.kandelo-manifest");
        fs::write(&path, "/etc d 0755\n\n# comment\n/x q 0644\n").unwrap();
        let Err(error) = read_manifest(&[path.to_str().unwrap()]) else {
            panic!("bad type accepted");
        };
        assert!(
            error.starts_with(&format!("{} line 4: ", path.display())),
            "{error}"
        );
    }

    #[test]
    fn checks_cross_fragment_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        let fragment = dir.path().join("fragment");
        fs::write(&base, "/opt l 0777 target=/usr/share\n").unwrap();
        let paths = [base.to_str().unwrap(), fragment.to_str().unwrap()];

        fs::write(&fragment, "/opt d 0755\n").unwrap();
        let Err(error) = read_manifest(&paths) else {
            panic!("duplicate accepted")
        };
        assert!(error.contains("duplicate path"));
        assert!(paths.iter().all(|path| error.contains(path)));

        fs::write(&fragment, "/opt/tool f 0755\n").unwrap();
        let Err(error) = read_manifest(&paths) else {
            panic!("symlink ancestor accepted")
        };
        assert!(error.contains("descends through non-directory"));
        assert!(paths.iter().all(|path| error.contains(path)));
    }

    #[test]
    fn records_the_digest_of_a_lazy_artifact_from_its_resolved_bytes() {
        let _image_state = lock_image_state_for_test();
        let work = tempfile::tempdir().unwrap();
        let entries: Vec<_> = [
            "/bin d 0755",
            "/bin/tool f 0755 artifact=tool.wasm lazy_url=kandelo-lazy:programs/wasm32/tool.wasm",
        ]
        .iter()
        .map(|line| parse_entry(line, "fixture".into()).unwrap().unwrap())
        .collect();
        for bytes in [
            &b"\0asm\x01\0\0\0resolved tool"[..],
            b"other resolved bytes",
        ] {
            fs::write(work.path().join("tool.wasm"), bytes).unwrap();
            rootfs::reset();
            apply_entries(&entries, work.path(), work.path(), None).unwrap();
            let (deferred, _, size, archive) = rootfs::lazy_info(b"/bin/tool").unwrap();
            let (uri, digest) = rootfs::deferred_source(b"/bin/tool").unwrap();
            rootfs::reset();
            assert!(deferred);
            assert_eq!((size, archive), (bytes.len() as u64, 0));
            assert_eq!(uri, b"kandelo-lazy:programs/wasm32/tool.wasm");
            assert_eq!(digest.as_slice(), Sha256::digest(bytes).as_slice());
        }
    }

    #[test]
    fn shell_derived_images_take_at_least_the_standard_capacity() {
        let _image_state = lock_image_state_for_test();
        let work = tempfile::tempdir().unwrap();
        let dir = work.path();
        fs::write(dir.join("login"), b"#!/bin/sh\n").unwrap();
        fs::write(
            dir.join("session.json"),
            r#"{"version":1,"kind":"kandelo-experimental-terminal-session","initial":{"path":"/bin/login","argv":["login"],"uid":0,"gid":0}}"#,
        )
        .unwrap();
        let shell_manifest = dir.join("shell.kandelo-manifest");
        fs::write(
            &shell_manifest,
            concat!(
                "/bin d 0755\n",
                "/bin/login f 0755 src=login\n",
                "/etc d 0755\n",
                "/etc/kandelo d 0755\n",
                "/etc/kandelo/experimental-terminal-session.json f 0644 src=session.json\n",
            ),
        )
        .unwrap();
        let metadata = format!(
            r#"{{"version":1,"kernelAbi":{},"createdBy":"build-source-rootfs-shell-image","shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}}}}"#,
            wasm_posix_shared::ABI_VERSION
        );
        let shell = build(
            &read_manifest(&[shell_manifest.to_str().unwrap()]).unwrap(),
            dir,
            dir,
            4 << 20,
            wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS,
            metadata.as_bytes(),
        )
        .unwrap();
        let base = dir.join("shell.kandelo-disk");
        fs::write(&base, shell).unwrap();
        let overlay = dir.join("overlay.kandelo-manifest");
        fs::write(&overlay, "/home d 0755\n").unwrap();
        let derive = |capacity: Option<u64>, output: &str| {
            let mut args = vec![
                overlay.to_str().unwrap().to_owned(),
                dir.to_str().unwrap().to_owned(),
                "--base".to_owned(),
                base.to_str().unwrap().to_owned(),
                "--shell-derived".to_owned(),
                "-o".to_owned(),
                dir.join(output).to_str().unwrap().to_owned(),
            ];
            if let Some(capacity) = capacity {
                args.extend(["--max-size".to_owned(), capacity.to_string()]);
            }
            run(&args)?;
            let image = fs::read(dir.join(output)).unwrap();
            let container = crate::vfs_image_describe::describe_container(&image, output)
                .unwrap()
                .container;
            let metadata: serde_json::Value =
                serde_json::from_str(container.metadata.as_deref().unwrap()).unwrap();
            Ok::<_, String>((container.growth_ceiling_bytes, metadata))
        };

        for capacity in [derived::STANDARD_CAPACITY - 1, 4 << 20, 1 << 53] {
            let error = derive(Some(capacity), "refused.kandelo-disk").unwrap_err();
            assert_eq!(
                error,
                "--shell-derived capacity must be at least the standard profile and fit in a safe integer",
                "{capacity}"
            );
            assert!(!dir.join("refused.kandelo-disk").exists());
        }

        for (requested, expected) in [
            (None, derived::STANDARD_CAPACITY),
            (
                Some(derived::STANDARD_CAPACITY + (1 << 20)),
                derived::STANDARD_CAPACITY + (1 << 20),
            ),
        ] {
            let (ceiling, metadata) = derive(requested, "derived.kandelo-disk").unwrap();
            fs::remove_file(dir.join("derived.kandelo-disk")).unwrap();
            assert_eq!(ceiling, expected);
            assert_eq!(metadata["capacity"]["maxByteLength"], expected);
            assert_eq!(
                metadata["createdBy"],
                "images/vfs/scripts/savePackageShellDerivedVfsImage"
            );
        }
    }
}
