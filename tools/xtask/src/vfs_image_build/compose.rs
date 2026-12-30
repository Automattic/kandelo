use super::{
    Content, Entry, apply_entries, archives, artifact, derived, export_image, read_entries,
    read_manifest, read_sectioned_manifest, resolver_inputs::ResolverInputs, rootfs_packages,
    section_name, valid_name, validate_manifest_entries,
};
use super::{
    eager_budget::{Budget, EagerContent},
    image_file::{ImageFile, no_source, work_disk},
    lazy_state::LazyState,
};
use runtime_core::rootfs::{self, ByteReq};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use wasm_posix_shared::{Errno, KANDELO_REFERENCE_EPOCH_SECONDS, WasmStat, mode};

#[derive(Deserialize)]
pub(super) struct Selection {
    schema: u32,
    pub(super) packages: BTreeSet<String>,
}

impl Selection {
    pub(super) fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|error| error.to_string());
        let selection = bytes.and_then(|bytes| {
            serde_json::from_slice::<Self>(&bytes).map_err(|error| error.to_string())
        });
        let selection = selection.map_err(|error| format!("{}: {error}", path.display()))?;
        if selection.schema != 1
            || !selection
                .packages
                .iter()
                .all(|name| valid_name(name, false))
        {
            return Err(format!("{}: invalid package selection", path.display()));
        }
        Ok(selection)
    }

    pub(super) fn includes(&self, entry: &Entry) -> bool {
        entry
            .package
            .as_ref()
            .is_none_or(|owner| self.packages.contains(owner))
            && entry
                .requires
                .iter()
                .all(|name| self.packages.contains(name))
    }
}

// Same limit as the host's image transport.
const MAX_IMAGE_BYTES: u64 = (1 << 30) + 3 * (16 << 20) + (64 << 10) + 32;

pub(super) struct Inputs<'a> {
    pub(super) source_tree: &'a Path,
    pub(super) repo: &'a Path,
    pub(super) resolver_artifacts: bool,
    pub(super) resolver_handoffs: bool,
    pub(super) reuse_inherited: bool,
    pub(super) inherited_manifest: Option<&'a Path>,
    /// A program mirror that serves every deferred file the base inherits;
    /// the output must then defer nothing (`materialize.rs`).
    pub(super) materialize_lazy: Option<&'a Path>,
}

pub(super) struct Export<'a> {
    pub(super) capacity: Option<u64>,
    pub(super) metadata: Metadata<'a>,
    pub(super) eager_budget: Option<(&'a Path, &'a Budget)>,
    pub(super) timestamp: u64,
    /// Where the image will be. Work files are made on the same disk.
    pub(super) output: &'a Path,
}

pub(super) enum Metadata<'a> {
    Inherited,
    Json(&'a Path),
    Standalone(&'a [u8]),
    ProductOverlay,
    EagerProduct(EagerMetadata<'a>),
    Shell(Option<&'a Selection>, &'a BTreeSet<String>),
    ShellDerived,
}

pub(super) enum EagerMetadata<'a> {
    Json(&'a Path),
    CreatedBy(&'a str),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AbiMetadata {
    kernel_abi: Option<u32>,
    abi_snapshot_sha256: Option<String>,
}

fn read_metadata(path: &Path) -> Result<Vec<u8>, String> {
    crate::local_build::read_stable_file(path, 1, 64 << 10, "output image metadata")
}

fn validate_metadata(bytes: &[u8], label: &str) -> Result<AbiMetadata, String> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(format!("{label}: image metadata must be a JSON object"));
    }
    let abi: AbiMetadata = serde_json::from_slice(bytes)
        .map_err(|error| format!("{label}: invalid ABI metadata: {error}"))?;
    if abi.kernel_abi != Some(wasm_posix_shared::ABI_VERSION) {
        return Err(format!(
            "{label}: output metadata must declare kernel ABI {}",
            wasm_posix_shared::ABI_VERSION
        ));
    }
    if let Some(snapshot) = &abi.abi_snapshot_sha256 {
        super::digest(snapshot).map_err(|error| format!("{label}: ABI snapshot: {error}"))?;
    }
    Ok(abi)
}

pub(super) fn standalone_metadata(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = read_metadata(path)?;
    validate_metadata(&metadata, &path.display().to_string())?;
    Ok(metadata)
}

fn export_metadata(
    source: &Metadata<'_>,
    inherited_disk: Option<&derived::BaseImage>,
    capacity: u64,
) -> Result<Vec<u8>, String> {
    if let Metadata::Standalone(bytes) = source {
        return Ok(bytes.to_vec());
    }
    let read_error = |error| format!("read base image metadata: {error:?}");
    let mut inherited = vec![0; rootfs::copy_image_metadata(None).map_err(read_error)?];
    rootfs::copy_image_metadata(Some(&mut inherited)).map_err(read_error)?;
    if matches!(source, Metadata::EagerProduct(_)) {
        validate_metadata(&inherited, "eager overlay base")?;
    }
    let label;
    let output = match source {
        Metadata::Inherited => return Ok(inherited),
        Metadata::Standalone(_) => unreachable!("handled without a base image"),
        Metadata::ProductOverlay => {
            label = "product overlay".into();
            serde_json::to_vec(&super::Metadata {
                version: 1,
                kernel_abi: wasm_posix_shared::ABI_VERSION,
                abi_snapshot_sha256: None,
                created_by: super::PRODUCT_IMAGE_CREATOR,
            })
            .map_err(|error| error.to_string())?
        }
        Metadata::Json(path) | Metadata::EagerProduct(EagerMetadata::Json(path)) => {
            label = path.display().to_string();
            read_metadata(path)?
        }
        Metadata::EagerProduct(EagerMetadata::CreatedBy(created_by)) => {
            label = "eager product overlay".into();
            serde_json::to_vec(&super::Metadata {
                version: 1,
                kernel_abi: wasm_posix_shared::ABI_VERSION,
                abi_snapshot_sha256: None,
                created_by,
            })
            .map_err(|error| error.to_string())?
        }
        Metadata::Shell(selection, optional) => {
            label = "shell".to_owned();
            super::shell::image_metadata(&inherited, *selection, optional)?
        }
        Metadata::ShellDerived => {
            label = "shell-derived image".to_owned();
            derived::metadata(
                &inherited,
                inherited_disk.ok_or("missing exact base shell identity")?,
                capacity,
            )?
        }
    };
    let abi = validate_metadata(&output, &label)?;
    if !inherited.is_empty() {
        let base = serde_json::from_slice::<AbiMetadata>(&inherited)
            .map_err(|error| format!("invalid inherited image metadata: {error}"))?;
        if base.kernel_abi.is_some() && base.kernel_abi != abi.kernel_abi {
            return Err(format!(
                "{}: output metadata changes inherited kernelAbi",
                label
            ));
        }
        if base.abi_snapshot_sha256.is_some() && base.abi_snapshot_sha256 != abi.abi_snapshot_sha256
        {
            return Err(format!(
                "{}: output metadata changes inherited abiSnapshotSha256",
                label
            ));
        }
    }
    Ok(output)
}

fn inherited_artifact_url(entry: &Entry, inherited: &Entry) -> Result<String, String> {
    let Content::Artifact {
        path,
        lazy_url: Some(_),
        ..
    } = &entry.content
    else {
        return Err("only standalone lazy artifacts can use an inherited package".into());
    };
    let Content::Artifact {
        path: base_path,
        lazy_url: Some(url),
        ..
    } = &inherited.content
    else {
        return Err("base manifest does not declare a standalone lazy artifact here".into());
    };
    let base_path = artifact::portable(base_path)?;
    let path = artifact::portable(path)?;
    let legacy = base_path
        .strip_prefix("programs/wasm32/")
        .or_else(|| base_path.strip_prefix("programs/wasm64/"));
    if entry.package != inherited.package
        || !entry.replaces.is_empty()
        || (path != base_path
            && !legacy.is_some_and(|suffix| path.strip_prefix("programs/") == Some(suffix)))
    {
        return Err("artifact identity differs from the base manifest".into());
    }
    Ok(url.clone())
}

pub(super) fn bind_artifact(
    entry: &mut Entry,
    handoffs: Option<&ResolverInputs>,
    inherited: &BTreeMap<&str, &Entry>,
) -> Result<Option<Entry>, String> {
    let package = || {
        entry
            .package
            .as_deref()
            .ok_or("resolver artifacts require package=")
    };
    if matches!(
        &entry.content,
        Content::Artifact {
            lazy_url: Some(_),
            ..
        }
    ) && let Some(base) = inherited.get(entry.path.as_str())
        && std::env::var_os(artifact::dependency_key(package()?)).is_none()
    {
        entry.content = Content::InheritedLazy {
            url: inherited_artifact_url(entry, base)?,
        };
        return Ok(None);
    }
    match &mut entry.content {
        Content::Artifact {
            path,
            source_path,
            lazy_url,
        } => {
            let owner = package()?;
            let resolved = artifact::resolve(path, source_path.as_deref(), owner, |key| {
                std::env::var_os(key)
            })?;
            let original = if let Some(handoffs) = handoffs
                && lazy_url.is_some()
            {
                rootfs_packages::retained_original(
                    handoffs.originals.as_ref(),
                    owner,
                    path,
                    &resolved,
                    &entry.location,
                )?
            } else {
                None
            };
            *path = resolved;
            return Ok(original);
        }
        Content::Archive(archive) => archive.bind_source(package()?)?,
        _ => {}
    }
    Ok(None)
}

pub(super) fn run(
    base: Option<&Path>,
    manifests: &[&str],
    inputs: Inputs<'_>,
    output: Export<'_>,
    selection: Option<&Path>,
    artifacts: &BTreeMap<String, std::path::PathBuf>,
) -> Result<(ImageFile, Option<EagerContent>), String> {
    let selection = selection.map(Selection::load).transpose()?;
    let mut stages = Vec::new();
    for manifest in manifests {
        let sections = match manifest.rsplit_once('#') {
            Some((path, "*")) if !path.is_empty() => read_sectioned_manifest(Path::new(path))?
                .into_iter()
                .map(|(_, entries)| entries)
                .collect(),
            Some((path, section)) if !path.is_empty() && section_name(section) => {
                vec![read_entries(path, Some(section))?]
            }
            Some(_) => return Err(format!("{manifest}: expected path#section")),
            None => vec![read_entries(manifest, None)?],
        };
        for mut entries in sections {
            validate_manifest_entries(&entries)?;
            if let Some(selection) = &selection {
                entries.retain(|entry| selection.includes(entry));
            }
            if matches!(output.metadata, Metadata::EagerProduct(_)) {
                for entry in &mut entries {
                    match &mut entry.content {
                        Content::Artifact { lazy_url, .. } => *lazy_url = None,
                        Content::Archive(archive) => archive
                            .make_eager()
                            .map_err(|error| format!("{}: {error}", entry.location))?,
                        Content::Lazy { .. } => {
                            return Err(format!(
                                "{}: eager overlays require a local artifact for {}",
                                entry.location, entry.path
                            ));
                        }
                        _ => {}
                    }
                }
            }
            let entries = super::staged_tree::bind(entries, artifacts)?;
            let entries = super::image_tree::bind(entries, artifacts)?;
            validate_manifest_entries(&entries)?;
            stages.push(entries);
        }
    }
    assemble(base, stages, inputs, output)
}

pub(super) fn assemble(
    base: Option<&Path>,
    mut stages: Vec<Vec<Entry>>,
    inputs: Inputs<'_>,
    output: Export<'_>,
) -> Result<(ImageFile, Option<EagerContent>), String> {
    let derived = matches!(output.metadata, Metadata::ShellDerived);
    if base.is_none() && has_archive_replacement(&stages) {
        return Err("replaces_archive= requires an imported base image".into());
    }
    if base.is_none()
        && stages
            .iter()
            .flatten()
            .any(|entry| matches!(entry.content, Content::Remove))
    {
        return Err("remove requires an imported base image".into());
    }
    let base = base.map(|path| Ok::<_, String>((path, ImageFile::open(path)?))).transpose()?;
    let identity = base
        .as_ref()
        .filter(|_| derived)
        .map(|(path, _)| derived::BaseImage::of(path))
        .transpose()?;
    rootfs::set_now(KANDELO_REFERENCE_EPOCH_SECONDS as i64, 0);
    let budget = rootfs::io_budget_usage().1;
    if derived {
        rootfs::set_io_budget_bytes(derived::IO_BUDGET)
            .map_err(|error| format!("set derived image I/O budget: {error:?}"))?;
    }
    let result = (|| {
        if let Some((_, image)) = base {
            rootfs::build_from_image(work_disk(output.output)?, image.storage())
                .map_err(|error| format!("load base image: {error:?}"))?;
            // Before inheritance rules and overlay checks, which then judge
            // the base as the resident tree it becomes.
            if let Some(mirror) = inputs.materialize_lazy {
                let (files, bytes) = super::materialize::run(mirror)?;
                eprintln!(
                    "vfs-image build: made {files} inherited deferred files resident ({bytes} bytes) from {}",
                    mirror.display()
                );
            }
        } else {
            super::begin(output.output)?;
        }
        super::inherit::resolve(&mut stages)?;
        bind_stages(&mut stages, &inputs)?;
        compose(&mut stages, inputs, output, identity.as_ref())
    })();
    rootfs::reset();
    if derived {
        rootfs::set_io_budget_bytes(budget)
            .map_err(|error| format!("restore image I/O budget: {error:?}"))?;
    }
    result
}

fn bind_stages(stages: &mut Vec<Vec<Entry>>, inputs: &Inputs<'_>) -> Result<(), String> {
    let handoffs = inputs
        .resolver_handoffs
        .then(ResolverInputs::load)
        .transpose()?;
    let declarations = inputs
        .inherited_manifest
        .map(|path| read_manifest(&[artifact::text_path(path)?]))
        .transpose()?
        .unwrap_or_default();
    let inherited = declarations
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let mut originals: BTreeMap<String, Entry> = BTreeMap::new();
    for entries in stages.iter_mut() {
        if inputs.resolver_artifacts {
            for entry in entries {
                if let Some(original) = bind_artifact(entry, handoffs.as_ref(), &inherited)
                    .map_err(|error| format!("{}: {error}", entry.location))?
                {
                    use std::collections::btree_map::Entry as MapEntry;
                    match originals.entry(original.path.clone()) {
                        MapEntry::Vacant(slot) => {
                            slot.insert(original);
                        }
                        MapEntry::Occupied(slot) => {
                            let previous = slot.get();
                            let size = |original: &Entry| match original.content {
                                Content::Lazy { size, .. } => size,
                                _ => unreachable!("retained originals are lazy files"),
                            };
                            if previous.mode != original.mode || size(previous) != size(&original) {
                                return Err(format!(
                                    "conflicting retained original {}",
                                    original.path
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(handoffs) = handoffs {
        stages.push(originals.into_values().collect());
        stages.push(handoffs.runtime_side_modules);
        stages.push(handoffs.shared_memory);
    }
    Ok(())
}

fn compose(
    stages: &mut [Vec<Entry>],
    inputs: Inputs<'_>,
    output: Export<'_>,
    base_image: Option<&derived::BaseImage>,
) -> Result<(ImageFile, Option<EagerContent>), String> {
    let source = no_source;
    let materialized = inputs.materialize_lazy.is_some();
    let product_overlay = matches!(output.metadata, Metadata::ProductOverlay);
    let eager_product = matches!(output.metadata, Metadata::EagerProduct(_));
    let inherited_capacity = rootfs::image_capacity_bytes();
    let capacity = if product_overlay {
        output.capacity.max(inherited_capacity)
    } else {
        output.capacity.or(inherited_capacity)
    }
    .filter(|capacity| *capacity != 0 && *capacity <= i64::MAX as u64)
    .ok_or("image capacity must be positive and fit in i64")?;
    let metadata = export_metadata(&output.metadata, base_image, capacity)?;
    if eager_product {
        LazyState::require_eager()?;
    }
    let shell = matches!(output.metadata, Metadata::Shell(..));
    let derived = matches!(output.metadata, Metadata::ShellDerived);
    if derived {
        super::shell_checks::check_terminal(source)?;
    }
    let inherits_shell = shell || derived;
    let inherited_lazy = (inherits_shell || product_overlay || has_archive_replacement(stages))
        .then(|| LazyState::inherited(stages))
        .transpose()?;
    let inherited_programs = if shell {
        super::shell_checks::check_base(source)?;
        Some(EagerContent::measure()?.wasm_programs(source)?)
    } else {
        None
    };
    let inherited_archives = rootfs::archive_payloads()
        .map_err(|error| format!("list base image archives: {error:?}"))?;
    let mut archive_id = inherited_archives
        .iter()
        .map(|(id, _)| *id)
        .max()
        .unwrap_or(0);
    let mut installed = BTreeSet::new();
    let mut updated_members = BTreeSet::new();
    let mut reused_files = BTreeSet::new();
    for stage in stages.iter_mut() {
        resolve_groups(stage, source)?;
        if shell {
            super::shell_checks::bind_sessions(stage, inputs.repo)?;
        }
        for entry in stage.iter() {
            if matches!(entry.content, Content::ArchiveMemberMetadata { .. })
                && !updated_members.insert(entry.path.clone())
            {
                return Err(format!(
                    "{}: duplicate metadata overlay for {}",
                    entry.location, entry.path
                ));
            }
        }
        let archives = archives::plan(stage, inputs.repo)?;
        if shell {
            super::shell_checks::check_stage(stage, &archives, inputs.repo, source)?;
        }
        let reused = check_stage(stage, &archives, &mut installed, &inputs)?;
        apply_entries(
            stage,
            inputs.source_tree,
            inputs.repo,
            Some(&reused),
        )?;
        archives::install(archives, &mut archive_id)?;
        if inherited_lazy.is_some() {
            reused_files.extend(reused);
        }
    }
    if shell {
        super::shell_checks::check_result(source)?;
    }
    if derived {
        super::shell_checks::check_terminal(source)?;
    }
    let composed_lazy = if let Some(inherited) = inherited_lazy {
        let mut composed = LazyState::capture()?;
        inherited.check_preserved(&composed)?;
        inherited.confirm_archive_replacements(&mut composed)?;
        composed.check_standalone(stages, &reused_files)?;
        Some(composed)
    } else {
        None
    };
    let timestamp = (!product_overlay).then_some(output.timestamp);
    // Eager build images inherit a growth floor. When a caller declares a
    // profile explicitly, its capacity is also the upper bound.
    let grows = eager_product && output.capacity.is_none();
    let image = if grows {
        let image = super::export_growing_image(capacity, timestamp, &metadata, output.output)?;
        if image.length()? > MAX_IMAGE_BYTES {
            return Err(format!("image exceeds its export limit of {MAX_IMAGE_BYTES} bytes"));
        }
        image
    } else {
        export_image(capacity, timestamp, &metadata, output.output)?
    };
    if derived {
        derived::check_headroom()?;
    }
    if eager_product {
        LazyState::require_eager()?;
    }
    if derived || product_overlay || eager_product {
        super::validate_product_image(&image, (!grows).then_some(capacity))?;
    }
    if composed_lazy.is_some() || output.eager_budget.is_some() || materialized {
        rootfs::open_image(image.storage())
            .map_err(|error| format!("verify exported image: {error:?}"))?;
    }
    if materialized {
        super::materialize::check_resident()?;
    }
    if let Some(expected) = composed_lazy {
        expected.check_export(LazyState::capture()?)?;
    }
    // The serialized filesystem assigns final inode identities and deferred
    // state. Count resident files once per exported inode.
    let eager_content = output
        .eager_budget
        .map(|(path, budget)| {
            let content = EagerContent::measure()?;
            budget.check(path, &content, None)?;
            Ok::<_, String>(content)
        })
        .transpose()?;
    if let Some(inherited) = inherited_programs {
        let eager = eager_content
            .as_ref()
            .ok_or("shell export requires an eager-content budget")?;
        let current = eager.wasm_programs(source)?;
        super::shell_checks::check_eager_programs(&inherited, &current)?;
    }
    Ok((image, eager_content))
}

fn has_archive_replacement(stages: &[Vec<Entry>]) -> bool {
    stages
        .iter()
        .flatten()
        .any(|entry| entry.replaced_archive().is_some())
}

pub(super) fn read_resident(
    path: &str,
    limit: usize,
    source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(WasmStat, Vec<u8>), String> {
    let stat = rootfs::lstat(path.as_bytes()).map_err(|error| format!("stat {path}: {error:?}"))?;
    let deferred = rootfs::lazy_info(path.as_bytes())
        .map_err(|error| format!("inspect {path}: {error:?}"))?
        .0;
    if deferred || stat.st_mode & mode::S_IFMT != mode::S_IFREG || stat.st_size > limit as u64 {
        return Err(format!(
            "{path} must be a resident regular file of at most {limit} bytes"
        ));
    }
    let mut bytes = vec![0; stat.st_size as usize];
    let read = rootfs::read_file_at(path.as_bytes(), 0, &mut bytes, source)
        .map_err(|error| format!("read {path}: {error:?}"))?;
    if read != bytes.len() {
        return Err(format!("short read of {path}"));
    }
    Ok((stat, bytes))
}

fn resolve_groups(
    stage: &mut [Entry],
    source: impl FnMut(ByteReq, &mut [u8]) -> Result<usize, Errno>,
) -> Result<(), String> {
    if !stage.iter().any(|entry| entry.group.is_some()) {
        return Ok(());
    }
    let (_, bytes) = read_resident("/etc/group", 64 << 10, source)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "/etc/group is not UTF-8")?;
    for entry in stage {
        if let Some(name) = &entry.group {
            entry.gid = text
                .lines()
                .find_map(|line| {
                    let mut fields = line.split(':');
                    if fields.next()? != name {
                        return None;
                    }
                    let gid = fields.nth(1)?;
                    gid.parse()
                        .ok()
                        .filter(|_| gid.bytes().all(|b| b.is_ascii_digit()))
                })
                .ok_or_else(|| {
                    format!("{}: /etc/group has no valid {name} group", entry.location)
                })?;
        }
    }
    Ok(())
}

fn check_stage<'a>(
    stage: &'a [Entry],
    archives: &[archives::PlannedArchive<'a>],
    installed: &mut BTreeSet<String>,
    inputs: &Inputs<'_>,
) -> Result<BTreeSet<String>, String> {
    let nodes: Vec<_> = stage
        .iter()
        .filter(|entry| {
            !matches!(
                entry.content,
                Content::Archive(_) | Content::RetireArchive(_)
            )
        })
        .collect();
    let replaced_archives: Vec<_> = stage
        .iter()
        .filter_map(|entry| match &entry.content {
            Content::RetireArchive(url) => Some(url.as_str()),
            _ => None,
        })
        .collect();
    let mut replacements = BTreeSet::new();
    for node in &nodes {
        for path in &node.replaces {
            let own_path = path == &node.path && !node.content.is_directory();
            let own_alias = matches!(
                node.content,
                Content::File(_) | Content::Artifact { .. } | Content::Lazy { .. }
            ) && nodes.iter().any(|alias| {
                path == &alias.path
                    && alias.package == node.package
                    && matches!(&alias.content, Content::Link(target) if target == &node.path)
            });
            if !own_path && !own_alias {
                return Err(format!(
                    "{}: replaces= names an undeclared path {path:?}",
                    node.location
                ));
            }
            replacements.insert(path.as_str());
        }
    }
    for archive in archives {
        for path in archive.replacements() {
            let names_member = |member: &str| {
                let rest = member.strip_prefix(path.as_str());
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            if !archive
                .paths()
                .any(|(member, dir)| !dir && names_member(member))
            {
                return Err(format!(
                    "{}: replaces= names an undeclared member {path:?}",
                    archive.location()
                ));
            }
            replacements.insert(path.as_str());
        }
    }

    let declared: Vec<_> = nodes
        .iter()
        .map(|node| {
            (
                node.path.as_str(),
                node.content.is_directory(),
                Some(*node),
                node.location.as_str(),
                None,
            )
        })
        .chain(archives.iter().flat_map(|archive| {
            archive.paths().map(|(path, dir)| {
                (
                    path,
                    dir,
                    None,
                    archive.location(),
                    archive.replaced_archive(),
                )
            })
        }))
        .collect();
    let declared_paths: BTreeSet<_> = declared.iter().map(|(path, ..)| *path).collect();
    let mut materialized_inodes = BTreeSet::new();
    let mut to_unlink = Vec::new();
    let mut to_rmdir = Vec::new();
    let mut reused = BTreeSet::new();
    let mut checked_parents = BTreeSet::new();
    // Files of the base that become directories of a replacing archive.
    let mut new_directories = BTreeSet::new();
    for (path, dir, node, location, replaced_archive) in declared {
        // Check from the root down. lstat does not follow the final component,
        // but it could follow an intermediate symlink if we started at the leaf.
        for (end, _) in path.match_indices('/').skip(1) {
            let parent = &path[..end];
            if new_directories.contains(parent) {
                break;
            }
            if checked_parents.insert(parent) {
                if replacements.contains(parent)
                    && existing(parent, false, location).is_ok_and(|stat| stat.is_some())
                {
                    to_unlink.push(parent);
                    new_directories.insert(parent);
                    break;
                }
                existing(parent, true, location)?;
            }
        }
        if path
            .match_indices('/')
            .any(|(end, _)| new_directories.contains(&path[..end]))
        {
            if !dir && !installed.insert(path.into()) {
                return Err(format!("{location}: {path:?} collides with another stage"));
            }
            continue;
        }
        if !dir && node.is_none() && replacements.contains(path) && is_empty_directory(path) {
            if !installed.insert(path.into()) {
                return Err(format!("{location}: {path:?} collides with another stage"));
            }
            to_rmdir.push(path);
            continue;
        }
        if let Some(Entry {
            content: Content::ArchiveMemberMetadata { url },
            ..
        }) = node
        {
            check_archive_member(path, url)
                .map_err(|error| format!("{location}: {path}: {error}"))?;
            installed.insert(path.into());
            continue;
        }
        if let Some(entry) = node.filter(|node| node.materialize) {
            let (target, stat) = inherited_deferred_target(entry)?;
            if installed.contains(path)
                || installed.contains(&target)
                || (target != path && declared_paths.contains(target.as_str()))
                || !materialized_inodes.insert(stat.st_ino)
            {
                return Err(format!(
                    "{location}: materialization collides with another declaration of {target:?}"
                ));
            }
            installed.insert(path.into());
            installed.insert(target);
            continue;
        }
        let inherited = existing(path, dir, location)?;
        if node.is_some_and(|node| matches!(node.content, Content::Remove)) {
            let Some(stat) = inherited else {
                return Err(format!("{location}: cannot remove missing {path:?}"));
            };
            let resident = match stat.st_mode & mode::S_IFMT {
                mode::S_IFREG => {
                    rootfs::lazy_info(path.as_bytes()).is_ok_and(|(deferred, ..)| !deferred)
                }
                mode::S_IFLNK => true,
                _ => false,
            };
            if !resident || !installed.insert(path.into()) {
                return Err(format!(
                    "{location}: remove requires an inherited resident leaf at {path:?}"
                ));
            }
            to_unlink.push(path);
            continue;
        }
        if node.is_some_and(|n| matches!(n.content, Content::InheritedResident)) {
            if inherited.is_none() || !installed.insert(path.into()) {
                return Err(format!(
                    "{location}: inherited file {path:?} collides with another stage"
                ));
            }
            reused.insert(path.into());
            continue;
        }
        if inherited.is_none()
            && node.is_some_and(|n| matches!(n.content, Content::InheritedLazy { .. }))
        {
            return Err(format!(
                "{location}: base image is missing inherited file {path:?}"
            ));
        }
        if let Some(stat) = inherited
            && !dir
        {
            if !installed.contains(path)
                && (replacements.contains(path)
                    || (node.is_some_and(|entry| {
                        matches!(
                            entry.content,
                            Content::File(_)
                                | Content::Generated(_)
                                | Content::Copied(_)
                                | Content::Link(_)
                                | Content::Artifact { lazy_url: None, .. }
                        )
                    }) && replaced_archives
                        .iter()
                        .any(|url| is_deferred_member(path, url)))
                    || replaced_archive.is_some_and(|url| is_deferred_member(path, url)))
            {
                to_unlink.push(path);
            } else if !installed.contains(path)
                && inputs.reuse_inherited
                && let Some(node) = node
                && matches_inherited(node, &stat, inputs.repo)?
            {
                reused.insert(path.into());
            } else {
                return Err(format!(
                    "{location}: overlay collides with existing {path:?}"
                ));
            }
        }
        if !dir && !installed.insert(path.into()) {
            return Err(format!("{location}: {path:?} collides with another stage"));
        }
    }
    for path in to_unlink {
        rootfs::unlink(path.as_bytes()).map_err(|error| format!("replace {path:?}: {error:?}"))?;
    }
    for path in to_rmdir {
        rootfs::rmdir(path.as_bytes()).map_err(|error| format!("replace {path:?}: {error:?}"))?;
    }
    Ok(reused)
}

fn check_archive_member(path: &str, url: &str) -> Result<(), String> {
    let failure = || format!("expected a deferred regular member of {url}");
    let stat = rootfs::lstat(path.as_bytes()).map_err(|_| failure())?;
    if stat.st_mode & mode::S_IFMT != mode::S_IFREG || !is_deferred_member(path, url) {
        return Err(failure());
    }
    Ok(())
}

fn is_deferred_member(path: &str, url: &str) -> bool {
    rootfs::lazy_info(path.as_bytes()).is_ok_and(|(deferred, _, _, archive)| {
        deferred
            && rootfs::archive_source(archive).is_some_and(|(uri, digest)| {
                uri == url.as_bytes() && digest != runtime_core::sdef::DIGEST_NONE
            })
    })
}

fn matches_inherited(entry: &Entry, stat: &WasmStat, repo: &Path) -> Result<bool, String> {
    if (stat.st_mode & 0o7777, stat.st_uid, stat.st_gid) != (entry.mode, entry.uid, entry.gid) {
        return Ok(false);
    }
    let path = entry.path.as_bytes();
    let file_type = stat.st_mode & mode::S_IFMT;
    let error = |error| {
        format!(
            "{}: inspect inherited {}: {error:?}",
            entry.location, entry.path
        )
    };
    if let Content::Link(target) = &entry.content {
        if file_type != mode::S_IFLNK || stat.st_size != target.len() as u64 {
            return Ok(false);
        }
        let mut inherited = vec![0; target.len()];
        let read = rootfs::readlink(path, &mut inherited).map_err(error)?;
        return Ok(read == inherited.len() && inherited == target.as_bytes());
    }
    if file_type != mode::S_IFREG {
        return Ok(false);
    }
    let (deferred, _, size, archive) = rootfs::lazy_info(path).map_err(error)?;
    if !deferred || archive != 0 {
        return Ok(false);
    }
    let (url, digest) = rootfs::deferred_source(path).map_err(error)?;
    if digest == runtime_core::sdef::DIGEST_NONE {
        return Ok(false);
    }
    if let Content::InheritedLazy { url: expected_url } = &entry.content {
        return Ok(url == expected_url.as_bytes());
    }
    let (expected_size, expected_digest) = match &entry.content {
        Content::Lazy {
            size,
            digest: Some(digest),
            ..
        } => (*size, *digest),
        Content::Artifact {
            path,
            lazy_url: Some(_),
            ..
        } => {
            let source = repo.join(path);
            let bytes = fs::read(&source)
                .map_err(|error| format!("{}: {}: {error}", entry.location, source.display()))?;
            (bytes.len() as u64, Sha256::digest(&bytes).into())
        }
        _ => return Ok(false),
    };
    // Shell declarations may use a different resolver address for the same
    // bytes. Keep the inherited address when the file identity matches.
    Ok(size == expected_size && digest == expected_digest)
}

fn inherited_deferred_target(entry: &Entry) -> Result<(String, WasmStat), String> {
    let error = |error| {
        format!(
            "{}: {} requires an inherited standalone lazy file: {error:?}",
            entry.location, entry.path
        )
    };
    let target = rootfs::resolve_read_symlinks(entry.path.as_bytes()).map_err(error)?;
    let target = String::from_utf8(target)
        .map_err(|_| format!("{}: resolved path is not UTF-8", entry.location))?;
    let stat = rootfs::lstat(target.as_bytes()).map_err(error)?;
    let (deferred, _, _, archive) = rootfs::lazy_info(target.as_bytes()).map_err(error)?;
    if !deferred || archive != 0 || stat.st_mode & mode::S_IFMT != mode::S_IFREG {
        return Err(format!(
            "{}: {} requires an inherited standalone lazy file",
            entry.location, entry.path
        ));
    }
    Ok((target, stat))
}

pub(super) fn materialize(entry: &Entry, bytes: &[u8]) -> Result<(), String> {
    let (target, before) = inherited_deferred_target(entry)?;
    let path = target.as_bytes();
    let error = |error| format!("{}: materialize {}: {error:?}", entry.location, entry.path);
    let (_, expected_hash) = rootfs::deferred_source(path).map_err(error)?;
    let hash: [u8; 32] = Sha256::digest(bytes).into();
    if before.st_size != bytes.len() as u64 || expected_hash != hash {
        return Err(format!(
            "{}: {} source differs from the inherited lazy file's size or SHA-256",
            entry.location, entry.path
        ));
    }
    if (before.st_mode & 0o7777, before.st_uid, before.st_gid) != (entry.mode, entry.uid, entry.gid)
    {
        return Err(format!(
            "{}: {} mode or owner differs from the inherited lazy file",
            entry.location, entry.path
        ));
    }
    let written = rootfs::write_file_at(path, 0, bytes, entry.mode, true, |_, _| Err(Errno::EIO))
        .map_err(error)?;
    let after = rootfs::lstat(path).map_err(error)?;
    let (deferred, _, _, _) = rootfs::lazy_info(path).map_err(error)?;
    if written != bytes.len()
        || deferred
        || (after.st_ino, after.st_nlink) != (before.st_ino, before.st_nlink)
    {
        return Err(format!(
            "{}: {} did not materialize in its inherited inode",
            entry.location, entry.path
        ));
    }
    Ok(())
}

fn is_empty_directory(path: &str) -> bool {
    let Ok(handle) = rootfs::opendir(path.as_bytes()) else {
        return false;
    };
    let mut name = [0; 256];
    let mut empty = true;
    while let Ok(Some((_, _, length))) = rootfs::readdir(handle, &mut name) {
        empty &= matches!(&name[..length], b"." | b"..");
    }
    rootfs::closedir(handle).is_ok() && empty
}

fn existing(path: &str, directory: bool, location: &str) -> Result<Option<WasmStat>, String> {
    match rootfs::lstat(path.as_bytes()) {
        Ok(stat) if (stat.st_mode & mode::S_IFMT == mode::S_IFDIR) == directory => Ok(Some(stat)),
        Ok(_) => Err(format!(
            "{location}: overlay collides with the type of {path:?}"
        )),
        Err(Errno::ENOENT) => Ok(None),
        Err(error) => Err(format!("{location}: stat {path:?}: {error:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{run as run_to_file, *};
    use crate::vfs_image_build::{build, compress_image, read_manifest};
    use crate::vfs_image_describe::describe_container;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

    /// The image's bytes: most checks here look for some.
    fn run(
        base: Option<&Path>,
        manifests: &[&str],
        inputs: Inputs<'_>,
        output: Export<'_>,
        selection: Option<&Path>,
        artifacts: &BTreeMap<String, std::path::PathBuf>,
    ) -> Result<(Vec<u8>, Option<EagerContent>), String> {
        let (image, eager) = run_to_file(base, manifests, inputs, output, selection, artifacts)?;
        Ok((image.bytes(), eager))
    }

    #[test]
    fn applies_named_groups_to_verified_archive_members_and_state() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let timestamp = KANDELO_REFERENCE_EPOCH_MILLIS;
        let manifest = repo.join("base.kandelo-manifest");
        let mut archive = zip::ZipWriter::new(fs::File::create(repo.join("game.zip")).unwrap());
        archive
            .start_file(
                "game",
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
        archive.write_all(b"the guest executable").unwrap();
        archive.finish().unwrap();
        fs::write(repo.join("group"), "games:x:142:\n").unwrap();
        fs::write(
            &manifest,
            concat!(
                "/etc d 0755\n",
                "/etc/group f 0644 src=group\n",
                "lazy-archive url=kandelo-lazy:game.zip base=/usr/bin\n"
            ),
        )
        .unwrap();
        let base = repo.join("base.kandelo-disk");
        let disk = build(
            &read_manifest(&[manifest.to_str().unwrap()]).unwrap(),
            repo,
            repo,
            4 << 20,
            timestamp,
            b"",
        )
        .unwrap();
        fs::write(&base, disk).unwrap();
        let overlay = repo.join("overlay.kandelo-manifest");
        let apply = |copies| {
            run(
                Some(&base),
                &vec![overlay.to_str().unwrap(); copies],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        let entry =
            "/usr/bin/game f 2755 0 group=games archive_member=kandelo-lazy:game.zip package=game";
        fs::write(&overlay, entry.replace("games", "missing")).unwrap();
        assert!(apply(1).unwrap_err().contains("no valid missing group"));
        fs::write(&overlay, entry.replace("game.zip", "other.zip")).unwrap();
        assert!(
            apply(1)
                .unwrap_err()
                .contains("expected a deferred regular member")
        );
        fs::write(
            &overlay,
            format!("{entry}\n/var/games/game d 2775 0 group=games package=game\n"),
        )
        .unwrap();
        assert!(apply(2).unwrap_err().contains("duplicate metadata overlay"));
        let bytes = apply(1).unwrap();
        let image = describe_container(&bytes, "game image").unwrap();
        for (path, mode) in [("/usr/bin/game", 0o2755), ("/var/games/game", 0o2775)] {
            let node = image.entries.iter().find(|e| e.path == path).unwrap();
            assert_eq!((node.mode & 0o7777, node.uid, node.gid), (mode, 0, 142));
        }
        assert!(image.deferred.iter().any(|e| e.path == "/usr/bin/game"));
    }

    #[test]
    fn materializes_a_verified_lazy_inode_through_its_alias() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let timestamp = KANDELO_REFERENCE_EPOCH_MILLIS;
        let content = b"the exact deferred program";
        let hash = Sha256::digest(content);
        let manifest = repo.join("base.kandelo-manifest");
        fs::write(&manifest, format!(
            "/bin d 0755\n/bin/program f 0755 12 34 lazy_url=kandelo-lazy:program lazy_size={} lazy_sha256={hash:x}\n/bin/runner l 0777 target=program\n",
            content.len()
        )).unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        super::super::begin(&repo.join("image")).unwrap();
        apply_entries(&entries, repo, repo, None).unwrap();
        rootfs::link(b"/bin/program", b"/bin/hardlink").unwrap();
        let disk = export_image(4 << 20, timestamp, b"", &repo.join("image")).unwrap().bytes();
        rootfs::reset();
        let base = repo.join("base.raw");
        fs::write(&base, disk).unwrap();
        let overlay = repo.join("overlay.kandelo-manifest");
        let materialize = "/bin/runner f 0755 12 34 src=program materialize=in-place";
        fs::write(&overlay, materialize).unwrap();
        let apply = || {
            run(
                Some(&base),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        fs::write(repo.join("program"), vec![0; content.len()]).unwrap();
        assert!(apply().unwrap_err().contains("size or SHA-256"));
        fs::write(repo.join("program"), content).unwrap();

        fs::write(
            &overlay,
            format!("{materialize}\n/bin/program f 0755 src=program replaces=/bin/program\n"),
        )
        .unwrap();
        assert!(apply().unwrap_err().contains("materialization collides"));
        fs::write(
            &overlay,
            format!("{materialize}\n/bin/hardlink f 0755 12 34 src=program materialize=in-place\n"),
        )
        .unwrap();
        assert!(apply().unwrap_err().contains("materialization collides"));
        fs::write(&overlay, materialize).unwrap();
        assert!(
            read_manifest(&[overlay.to_str().unwrap()])
                .err()
                .unwrap()
                .contains("requires an imported base image")
        );
        let bytes = apply().unwrap();
        let image = describe_container(&bytes, "materialized image").unwrap();
        assert!(image.deferred.is_empty());
        let entry = |path| {
            image
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap()
        };
        let program = entry("/bin/program");
        assert_eq!(program.mode & 0o7777, 0o755);
        assert_eq!((program.uid, program.gid, program.nlink), (12, 34, 2));
        assert_eq!(program.ino, entry("/bin/hardlink").ino);
        assert_eq!(
            program.content_sha256.as_deref(),
            Some(format!("{hash:x}").as_str())
        );
        assert_eq!(
            entry("/bin/runner").symlink_target.as_deref(),
            Some("program")
        );
    }

    #[test]
    fn exports_exact_product_metadata() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let timestamp = KANDELO_REFERENCE_EPOCH_MILLIS;
        let abi = wasm_posix_shared::ABI_VERSION;
        let hash = format!("{:x}", Sha256::digest(b"fixture ABI snapshot"));
        let base_metadata = format!(r#"{{"kernelAbi":{abi},"abiSnapshotSha256":"{hash}"}}"#);
        let source = build(
            &[],
            repo,
            repo,
            64 << 20,
            timestamp,
            base_metadata.as_bytes(),
        )
        .unwrap();
        let base = repo.join("base.raw");
        fs::write(&base, source).unwrap();
        let manifest = repo.join("overlay.kandelo-manifest");
        fs::write(&manifest, "/etc d 0755").unwrap();
        let file = repo.join("metadata.json");
        let apply = || {
            run(
                Some(&base),
                &[manifest.to_str().unwrap()],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Json(&file),
                    eager_budget: None,
                    timestamp,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        fs::write(&file, format!(r#"{{"kernelAbi":{abi}}}"#)).unwrap();
        assert!(
            apply()
                .unwrap_err()
                .contains("changes inherited abiSnapshotSha256")
        );
        fs::write(
            &file,
            format!(
                r#"{{"kernelAbi":{},"abiSnapshotSha256":"{hash}"}}"#,
                abi + 1
            ),
        )
        .unwrap();
        assert!(apply().unwrap_err().contains("must declare kernel ABI"));
        let metadata = format!(
            r#"{{"version":1,"kernelAbi":{abi},"abiSnapshotSha256":"{hash}","createdBy":"fixture product"}}"#
        );
        fs::write(&file, &metadata).unwrap();
        let image = apply().unwrap();
        let container = describe_container(&image, "product").unwrap().container;
        assert_eq!(container.metadata.as_deref(), Some(metadata.as_str()));
    }

    #[test]
    fn composes_sections_with_existing_partial_selection() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        fs::write(repo.join("resident"), b"inherited bytes").unwrap();
        fs::write(
            repo.join("bundle.zst"),
            zstd::bulk::compress(b"a deferred archive", 3).unwrap(),
        )
        .unwrap();
        let base_manifest = repo.join("base.kandelo-manifest");
        fs::write(
            &base_manifest,
            concat!(
                "/bin d 0750 12 34\n",
                "/bin/alias l 0777 target=/bin/old\n",
                "/bin/old f 0644 src=resident\n",
                "/bin/overlay f 0644 src=resident\n",
                "/bin/foreign l 0777 target=/tmp\n",
                "lazy-archive url=kandelo-lazy:bundle.zst base=/bin member=base format=zstd\n",
            ),
        )
        .unwrap();
        let base = repo.join("base.kandelo-disk");
        let metadata = format!(r#"{{"kernelAbi":{}}}"#, wasm_posix_shared::ABI_VERSION);
        let base_image = build(
            &read_manifest(&[base_manifest.to_str().unwrap()]).unwrap(),
            repo,
            repo,
            4 << 20,
            KANDELO_REFERENCE_EPOCH_MILLIS,
            metadata.as_bytes(),
        )
        .unwrap();
        fs::write(&base, compress_image(&base_image).unwrap()).unwrap();
        let base_description = describe_container(&base_image, "base image").unwrap();
        let manifest = repo.join("overlay.kandelo-manifest");
        fs::write(
            &manifest,
            concat!(
                "# @section programs\n",
                "/bin d 0755\n",
                "/bin/new f 0755 package=keep lazy_url=kandelo-lazy:bin/new lazy_size=5 replaces=/bin/alias\n",
                "/bin/alias l 0777 package=keep target=/bin/new\n",
                "/var/lib/demo/file f 0644 package=keep src=resident\n",
                "/bin/missing f 0755 package=skip artifact=missing\n",
                "/bin/missing-dependency f 0755 package=keep requires=skip artifact=missing\n",
                "# @section archives\n",
                "lazy-archive url=kandelo-lazy:bundle.zst base=/bin member=overlay format=zstd package=keep replaces=/bin/overlay\n",
                "lazy-archive url=kandelo-lazy:missing.zip base=/bin package=skip\n",
                "# @section collision\n",
                "/bin/new f 0644 src=resident replaces=/bin/new\n",
                "# @section symlink-ancestor\n",
                "/bin/foreign/tool f 0644 src=resident\n",
            ),
        )
        .unwrap();
        let selection = repo.join("selection.json");
        fs::write(&selection, br#"{"schema":1,"packages":["keep"]}"#).unwrap();
        let section = |name| format!("{}#{name}", manifest.display());
        let programs = section("programs");
        let archives = section("archives");
        let collision = section("collision");
        let overlay = |stages: &[&str]| {
            run(
                Some(&base),
                stages,
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &repo.join("image"),
                },
                Some(&selection),
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        let image = overlay(&[&programs, &archives]).unwrap();
        let out = describe_container(&image, "overlay image").unwrap();
        assert_eq!(out.container.metadata, base_description.container.metadata);
        assert_eq!(out.container.growth_ceiling_bytes, 4 << 20);
        let inherited_lazy = |image: &crate::vfs_image_describe::ImageDescription| {
            image
                .deferred
                .iter()
                .find(|node| node.path == "/bin/base")
                .unwrap()
                .payload_sha256
                .clone()
        };
        assert_eq!(inherited_lazy(&out), inherited_lazy(&base_description));
        assert!(out.deferred.iter().any(|node| node.path == "/bin/overlay"));
        assert_eq!(out.archives.len(), 2);
        let node = |path| out.entries.iter().find(|node| node.path == path).unwrap();
        assert_eq!(node("/bin").mode & 0o7777, 0o750);
        assert_eq!((node("/bin").uid, node("/bin").gid), (12, 34));
        assert_eq!(
            node("/bin/alias").symlink_target.as_deref(),
            Some("/bin/new")
        );
        assert_eq!(
            node("/bin/old").content_sha256.as_deref(),
            Some(format!("{:x}", Sha256::digest(b"inherited bytes")).as_str())
        );
        assert_eq!(
            node("/var/lib/demo/file").content_sha256,
            node("/bin/old").content_sha256
        );
        assert!(
            out.entries
                .iter()
                .all(|node| !node.path.starts_with("/bin/missing"))
        );
        assert!(
            overlay(&[&programs, &collision])
                .unwrap_err()
                .contains("collides with existing")
        );
        let symlink_ancestor = section("symlink-ancestor");
        assert!(
            overlay(&[&symlink_ancestor])
                .unwrap_err()
                .contains("collides with the type of \"/bin/foreign\"")
        );
    }

    #[test]
    fn reuses_only_equivalent_inherited_entries() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let timestamp = KANDELO_REFERENCE_EPOCH_MILLIS;
        let program = b"shared program";
        let hash = Sha256::digest(program);
        let manifest = repo.join("base.kandelo-manifest");
        fs::write(&manifest, format!(
            "/bin d 0755\n/bin/program f 0755 lazy_url=original.wasm lazy_size={} lazy_sha256={hash:x}\n/bin/alias l 0777 target=/bin/program\n",
            program.len(),
        )).unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        let original = build(&entries, repo, repo, 8 << 20, timestamp, b"").unwrap();
        let base = repo.join("base.raw");
        fs::write(&base, &original).unwrap();
        let overlay = repo.join("overlay.kandelo-manifest");
        fs::write(repo.join("program.wasm"), program).unwrap();
        let program_entry =
            "/bin/program f 0755 artifact=program.wasm lazy_url=kandelo-lazy:program.wasm";
        let alias = "/bin/alias l 0777 target=/bin/program";
        fs::write(&overlay, format!("{program_entry}\n{alias}\n")).unwrap();
        let overlay_path = overlay.to_str().unwrap();
        let apply = |reuse_inherited, manifests: &[&str]| {
            run(
                Some(&base),
                manifests,
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        assert!(
            apply(false, &[overlay_path])
                .unwrap_err()
                .contains("collides")
        );
        assert_eq!(apply(true, &[overlay_path]).unwrap(), original);
        assert!(
            apply(true, &[overlay_path, overlay_path])
                .unwrap_err()
                .contains("collides")
        );
        fs::write(repo.join("program.wasm"), vec![0; program.len()]).unwrap();
        assert!(
            apply(true, &[overlay_path])
                .unwrap_err()
                .contains("collides")
        );
        fs::write(&overlay, "/bin/alias l 0777 target=/bin/other").unwrap();
        assert!(
            apply(true, &[overlay_path])
                .unwrap_err()
                .contains("collides")
        );
    }

    #[test]
    fn checks_section_names_and_preserves_source_locations() {
        let workspace = tempfile::tempdir().unwrap();
        let manifest = workspace.path().join("image.kandelo-manifest");
        fs::write(
            &manifest,
            "ignored\n #  @section chosen\n/bin d 0755\n# @section other\nignored\n",
        )
        .unwrap();
        let path = manifest.to_str().unwrap();
        let entries = read_entries(path, Some("chosen")).unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].location.ends_with("line 3"));
        assert!(
            read_entries(path, Some("absent"))
                .err()
                .unwrap()
                .contains("missing section absent")
        );
        fs::write(&manifest, "# @section chosen\n# @section chosen\n").unwrap();
        assert!(
            read_entries(path, Some("chosen"))
                .err()
                .unwrap()
                .contains("line 2: duplicate section")
        );
    }

    #[test]
    fn ordered_overlays_reuse_a_complete_resident_set_and_check_collisions() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path().canonicalize().unwrap();
        let base_manifest = repo.join("base.kandelo-manifest");
        let base = repo.join("base.kandelo-disk");
        let snippet = repo.join("shared.kandelo-manifest");
        let manifest = repo.join("image.kandelo-manifest");
        fs::write(repo.join("resident"), b"owned by the base").unwrap();
        fs::write(
            &snippet,
            concat!(
                "# @section binaries\n",
                "/sbin/first f 0755 src=absent inherit=set:init\n",
                "/sbin/second f 0755 src=absent inherit=set:init\n",
                "# @section other\n/bin/unused f 0755 src=absent\n",
            ),
        )
        .unwrap();
        let sections = concat!(
            "# @section base\n/sbin d 0755 chmod=always\n",
            "# @include shared.kandelo-manifest#binaries\n",
            "# @section last\n/sbin/first f 0755 inherit=required\n",
        );
        let prepare = |entries: &str| {
            fs::write(&base_manifest, format!("/sbin d 0700\n{entries}")).unwrap();
            let disk = build(
                &read_manifest(&[base_manifest.to_str().unwrap()]).unwrap(),
                &repo,
                &repo,
                4 << 20,
                KANDELO_REFERENCE_EPOCH_MILLIS,
                b"",
            )
            .unwrap();
            fs::write(&base, disk).unwrap();
        };
        let apply = || {
            run(
                Some(&base),
                &[&format!("{}#*", manifest.display())],
                Inputs {
                    source_tree: &repo,
                    repo: &repo,
                    resolver_artifacts: true,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
        };
        let first = "/sbin/first f 0755 src=resident\n";
        let second = "/sbin/second f 0755 src=resident\n";
        fs::write(&manifest, sections).unwrap();
        prepare(first);
        assert!(
            apply()
                .err()
                .unwrap()
                .contains("incomplete resident init set")
        );
        prepare(&format!("{first}{second}"));
        assert!(
            apply()
                .err()
                .unwrap()
                .contains("collides with another stage")
        );
        fs::write(
            &manifest,
            sections.replace(
                "/sbin/first f 0755 inherit=required",
                "/sbin/second-alias l 0777 target=/sbin/second",
            ),
        )
        .unwrap();
        let (image, _) = apply().unwrap();
        let described = describe_container(&image, "overlaid image").unwrap();
        let dir = described
            .entries
            .iter()
            .find(|entry| entry.path == "/sbin")
            .unwrap();
        assert_eq!(dir.mode & 0o7777, 0o755);
        assert!(
            described
                .entries
                .iter()
                .any(|entry| entry.path == "/sbin/second-alias")
        );
        assert!(
            !described
                .entries
                .iter()
                .any(|entry| entry.path == "/bin/unused")
        );
    }

    #[test]
    fn rejects_missing_required_files_and_invalid_imports() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("image.kandelo-manifest");
        fs::write(&path, "# @include ../shared.kandelo-manifest#files\n").unwrap();
        assert!(
            read_sectioned_manifest(&path)
                .err()
                .unwrap()
                .contains("canonical relative")
        );
        fs::write(
            &path,
            "# @section files\n/bin/tool f 0644 inherit=required\n",
        )
        .unwrap();
        assert!(
            read_manifest(&[path.to_str().unwrap()])
                .err()
                .unwrap()
                .contains("requires an imported base image")
        );
        rootfs::reset();
        let mut stages = vec![read_entries(path.to_str().unwrap(), Some("files")).unwrap()];
        assert!(
            super::super::inherit::resolve(&mut stages)
                .unwrap_err()
                .contains("base image must provide /bin/tool")
        );
        for entry in [
            "/bin/tool f 0644 inherit=prefer",
            "/bin/tool f 0644 inherit=required src=other",
            "/bin/tool f 0644 inherit=set:../escape src=other",
            "/bin/tool f 0644 chmod=always",
        ] {
            assert!(super::super::parse_entry(entry, "fixture".into()).is_err());
        }
    }

    #[test]
    fn removes_only_declared_resident_base_leaves() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let manifest = repo.join("base.kandelo-manifest");
        let base = repo.join("base.kandelo-disk");
        let overlay = repo.join("overlay.kandelo-manifest");
        let timestamp = KANDELO_REFERENCE_EPOCH_MILLIS;
        fs::write(repo.join("file"), b"resident contents").unwrap();
        fs::write(
            &manifest,
            "/bin d 0755\n/bin/tool f 0644 src=file\n/bin/alias l 0777 target=tool\n/bin/lazy f 0755 lazy_url=kandelo-lazy:program lazy_size=4\n",
        )
        .unwrap();
        let disk = super::super::build(
            &read_manifest(&[manifest.to_str().unwrap()]).unwrap(),
            repo,
            repo,
            4 << 20,
            timestamp,
            b"",
        )
        .unwrap();
        fs::write(&base, disk).unwrap();
        let apply = |declarations: &str, has_base: bool| {
            fs::write(&overlay, declarations).unwrap();
            run(
                has_base.then_some(base.as_path()),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: Some(4 << 20),
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        for declaration in [
            "remove /",
            "remove /bin/../bin/tool",
            "remove /bin/tool package=tools unexpected",
            "remove /missing",
            "remove /bin",
            "remove /bin/lazy",
            "remove /bin/tool\n/bin/tool f 0644 src=file\n",
        ] {
            assert!(apply(declaration, true).is_err(), "{declaration}");
        }
        assert!(apply("remove /bin/alias", false).is_err());
        let image = apply("remove /bin/alias package=tools", true).unwrap();
        let described = describe_container(&image, "removed alias").unwrap();
        assert!(
            !described
                .entries
                .iter()
                .any(|entry| entry.path == "/bin/alias")
        );
        assert!(
            described
                .entries
                .iter()
                .any(|entry| entry.path == "/bin/tool")
        );
        assert!(
            described
                .deferred
                .iter()
                .any(|entry| entry.path == "/bin/lazy")
        );
    }

    #[test]
    fn product_overlay_preserves_base_timestamps_and_capacity() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let manifest = repo.join("base.kandelo-manifest");
        let base = repo.join("base.kandelo-disk");
        let overlay = repo.join("overlay.kandelo-manifest");
        let base_timestamp = 315_532_800;
        fs::write(repo.join("file"), b"contents").unwrap();
        fs::write(&manifest, "/inherited f 0644 src=file").unwrap();
        let bytes = super::super::build(
            &read_manifest(&[manifest.to_str().unwrap()]).unwrap(),
            repo,
            repo,
            4 << 20,
            base_timestamp * 1000,
            b"",
        )
        .unwrap();
        fs::write(&base, bytes).unwrap();
        fs::write(&overlay, "/added f 0644 src=file").unwrap();
        let (image, _) = run(
            Some(&base),
            &[overlay.to_str().unwrap()],
            Inputs {
                source_tree: repo,
                repo,
                resolver_artifacts: false,
                resolver_handoffs: false,
                reuse_inherited: false,
                inherited_manifest: None,
                materialize_lazy: None,
            },
            Export {
                capacity: Some(2 << 20),
                metadata: Metadata::ProductOverlay,
                eager_budget: None,
                timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                output: &repo.join("image"),
            },
            None,
            &BTreeMap::new(),
        )
        .unwrap();
        rootfs::open_image(ImageFile::from_bytes(&image).storage()).unwrap();
        assert_eq!(rootfs::image_capacity_bytes(), Some(4 << 20));
        assert_eq!(
            rootfs::lstat(b"/inherited").unwrap().st_mtime_sec,
            base_timestamp as i64
        );
        assert_eq!(
            rootfs::lstat(b"/added").unwrap().st_mtime_sec,
            wasm_posix_shared::KANDELO_REFERENCE_EPOCH_SECONDS as i64,
        );
        rootfs::reset();
    }

    #[test]
    fn eager_overlay_reuses_package_artifacts_and_refuses_a_lazy_base() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path().canonicalize().unwrap();
        let base = repo.join("base.kandelo-disk");
        let metadata = repo.join("metadata.json");
        let overlay = repo.join("overlay.kandelo-manifest");
        let zip = repo.join("tools.zip");
        let program = repo.join("program");
        let mut writer = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
        writer
            .start_file(
                "bin/tool",
                zip::write::SimpleFileOptions::default().unix_permissions(0o755),
            )
            .unwrap();
        writer.write_all(b"package tool").unwrap();
        writer
            .add_symlink(
                "bin/tool-alias",
                "tool",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.finish().unwrap();
        fs::write(&program, b"local program").unwrap();
        fs::write(
            &overlay,
            "/bin/program f 0755 artifact=program lazy_url=kandelo-lazy:program package=demo replaces=/bin/old-program\n\
             /bin/old-program l 0777 package=demo target=/bin/program\n\
             lazy-archive url=kandelo-lazy:tools.zip base=/usr package=demo",
        )
        .unwrap();
        fs::write(
            &metadata,
            format!(r#"{{"kernelAbi":{}}}"#, wasm_posix_shared::ABI_VERSION),
        )
        .unwrap();
        let apply = |base_content: &str, capacity| {
            let entries: Vec<_> = base_content
                .lines()
                .map(|line| {
                    super::super::parse_entry(line, "base".into())
                        .unwrap()
                        .unwrap()
                })
                .collect();
            let raw = super::super::build(
                &entries,
                &repo,
                &repo,
                4 << 20,
                KANDELO_REFERENCE_EPOCH_MILLIS,
                &fs::read(&metadata).unwrap(),
            )
            .unwrap();
            fs::write(&base, raw).unwrap();
            run(
                Some(&base),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: &repo,
                    repo: &repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity,
                    metadata: Metadata::EagerProduct(EagerMetadata::Json(&metadata)),
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::from([("program".into(), program.clone())]),
            )
            .map(|(image, _)| image)
        };
        let raw = apply("/etc d 0755", None).unwrap();
        assert_eq!(raw, apply("/etc d 0755", None).unwrap());
        let image = describe_container(&raw, "eager product").unwrap();
        assert!(image.deferred.is_empty());
        for path in ["/bin/program", "/usr/bin/tool"] {
            let entry = image
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap();
            assert!(entry.content_sha256.is_some());
            assert_eq!(entry.mode & 0o7777, 0o755);
        }
        let link = |image: &crate::vfs_image_describe::ImageDescription, path| {
            image
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap()
                .symlink_target
                .clone()
        };
        assert_eq!(link(&image, "/usr/bin/tool-alias").as_deref(), Some("tool"));
        let replaced = apply("/bin d 0755\n/bin/old-program l 0777 target=/etc", None).unwrap();
        assert_eq!(
            link(
                &describe_container(&replaced, "replacement").unwrap(),
                "/bin/old-program"
            )
            .as_deref(),
            Some("/bin/program")
        );
        assert!(matches!(
            apply("/bin d 0755\n/bin/program l 0777 target=/etc", None),
            Err(error) if error.contains("/bin/program")
        ));
        assert!(matches!(
            apply("/skip f 0644 lazy_url=kandelo-lazy:skip lazy_size=5", None),
            Err(error) if error.contains("without deferred files or archives")
        ));
        assert!(matches!(
            apply("/usr d 0755\n/usr/bin d 0755\n/usr/bin/tool l 0777 target=/etc", None),
            Err(error) if error.contains("/usr/bin/tool")
        ));

        fs::write(&program, vec![b'x'; 5 << 20]).unwrap();
        let grown = apply("/etc d 0755", None).unwrap();
        assert!(grown.len() > 4 << 20);
        assert!(matches!(
            apply("/etc d 0755", Some(4 << 20)),
            Err(error) if error.contains("4194304 bytes")
        ));
    }

    #[test]
    fn standalone_stages_install_fallbacks_and_reject_required_inheritance() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let shared = root.join("shared.kandelo-manifest");
        let manifest = root.join("image.kandelo-manifest");
        let source = root.join("file");
        fs::write(&source, b"staged bytes").unwrap();
        fs::write(
            &manifest,
            "# @include shared.kandelo-manifest#files\n\
             # @section links\n/usr/bin/demo l 0777 target=/usr/bin/tool\n",
        )
        .unwrap();
        let build = || {
            run(
                None,
                &[&format!("{}#*", manifest.display())],
                Inputs {
                    source_tree: &root,
                    repo: &root,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: Some(4 << 20),
                    metadata: Metadata::Standalone(b"{}"),
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &root.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
        };
        fs::write(
            &shared,
            "# @section files\n/usr/bin/tool f 0755 src=file inherit=prefer\n",
        )
        .unwrap();
        let image = build().unwrap().0;
        let described = describe_container(&image, "standalone image").unwrap();
        assert!(
            described
                .entries
                .iter()
                .any(|entry| entry.path == "/usr/bin/tool")
        );
        assert!(
            described
                .entries
                .iter()
                .any(|entry| entry.path == "/usr/bin/demo")
        );

        fs::write(
            &shared,
            "# @section files\n/usr/bin/tool f 0755 inherit=required\n",
        )
        .unwrap();
        assert!(
            matches!(build(), Err(error) if error.contains("base image must provide /usr/bin/tool"))
        );
    }

    #[test]
    fn an_archive_replaces_a_file_with_a_directory_and_an_empty_directory_with_a_link() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path().canonicalize().unwrap();
        let mut zip = zip::ZipWriter::new(fs::File::create(repo.join("new.zip")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for path in ["share/magic/elf", "share/magic/more/zip"] {
            zip.start_file(path, options).unwrap();
            zip.write_all(b"new").unwrap();
        }
        zip.add_symlink("share/keys", "magic/more", options)
            .unwrap();
        zip.finish().unwrap();
        fs::write(repo.join("resident"), b"resident").unwrap();
        let manifest = |name: &str, text: &str| {
            fs::write(repo.join(name), text).unwrap();
            repo.join(name)
        };
        let base = |text: &str| {
            let manifest = manifest("base.kandelo-manifest", text);
            let base = repo.join("base.kandelo-disk");
            let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
            let epoch = KANDELO_REFERENCE_EPOCH_MILLIS;
            fs::write(
                &base,
                build(&entries, &repo, &repo, 4 << 20, epoch, b"").unwrap(),
            )
            .unwrap();
            base
        };
        let output = repo.join("image");
        let apply = |base: &Path, replaces: &str| {
            let overlay = manifest(
                "overlay.kandelo-manifest",
                &format!("lazy-archive url=kandelo-lazy:new.zip base=/usr package=new{replaces}\n"),
            );
            run(
                Some(base),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: &repo,
                    repo: &repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &output,
                },
                None,
                &BTreeMap::new(),
            )
        };
        let both = " replaces=/usr/share/magic,/usr/share/keys";
        let file = "/usr d 0755\n/usr/share d 0755\n/usr/share/magic f 0644 src=resident\n";
        let empty = base(&format!("{file}/usr/share/keys d 0755\n"));
        assert!(apply(&empty, "").is_err());
        assert!(apply(&empty, " replaces=/usr/share/keys").is_err());
        let (image, _) = apply(&empty, both).unwrap();
        let image = describe_container(&image, "image").unwrap();
        let kind = |path: &str| {
            let entry = image.entries.iter().find(|entry| entry.path == path);
            entry.map(|entry| entry.kind)
        };
        assert_eq!(kind("/usr/share/magic"), Some("dir"));
        assert_eq!(kind("/usr/share/magic/more/zip"), Some("file"));
        assert_eq!(kind("/usr/share/keys"), Some("symlink"));

        // A directory with something in it stays.
        let full = base(&format!(
            "{file}/usr/share/keys d 0755\n/usr/share/keys/mine f 0644 src=resident\n"
        ));
        assert!(apply(&full, both).is_err());
    }

    #[test]
    fn replaces_only_the_named_inherited_archive_and_requires_all_members() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path().canonicalize().unwrap();
        let base_manifest = repo.join("base.kandelo-manifest");
        let base = repo.join("base.kandelo-disk");
        let overlay = repo.join("overlay.kandelo-manifest");
        let write_zip = |name, paths: &[&str], content: &[u8]| {
            let mut writer = zip::ZipWriter::new(fs::File::create(repo.join(name)).unwrap());
            for path in paths {
                writer
                    .start_file(*path, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(content).unwrap();
            }
            writer.finish().unwrap();
        };
        write_zip("old.zip", &["first", "second"], b"deferred");
        write_zip("other.zip", &["unrelated"], b"protected");
        fs::write(
            &base_manifest,
            concat!(
                "lazy-archive url=kandelo-lazy:old.zip base=/usr/share\n",
                "lazy-archive url=kandelo-lazy:other.zip base=/usr/share\n",
            ),
        )
        .unwrap();
        let disk = build(
            &read_manifest(&[base_manifest.to_str().unwrap()]).unwrap(),
            &repo,
            &repo,
            4 << 20,
            KANDELO_REFERENCE_EPOCH_MILLIS,
            b"",
        )
        .unwrap();
        fs::write(&base, disk).unwrap();
        fs::write(
            &overlay,
            "archive url=new.zip base=/usr/share replaces_archive=kandelo-lazy:old.zip\n",
        )
        .unwrap();
        let apply = || {
            run(
                Some(&base),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: &repo,
                    repo: &repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: None,
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
        };
        write_zip("new.zip", &["first"], b"resident");
        assert!(matches!(apply(), Err(error) if error.contains("left deferred members")));
        write_zip("new.zip", &["first", "second", "unrelated"], b"resident");
        assert!(
            matches!(apply(), Err(error) if error.contains("collides with existing \"/usr/share/unrelated\""))
        );
        write_zip("new.zip", &["first", "second"], b"resident");
        apply().unwrap();
        assert!(read_manifest(&[overlay.to_str().unwrap()]).is_err());
        fs::write(repo.join("resident"), b"resident").unwrap();
        let replace = "replace-archive kandelo-lazy:old.zip package=example\n";
        let first = "/usr/share/first f 0644 src=resident\n";
        let second = "/usr/share/second f 0644 src=resident\n";
        fs::write(&overlay, format!("{replace}{first}")).unwrap();
        assert!(matches!(apply(), Err(error) if error.contains("left deferred members")));
        fs::write(&overlay, format!("{replace}{first}{second}")).unwrap();
        apply().unwrap();
        fs::write(&overlay, format!("{replace}{first}{second}{replace}")).unwrap();
        assert!(matches!(apply(), Err(error) if error.contains("duplicate replacement")));
        assert!(
            super::super::parse_entry(
                "lazy-archive url=kandelo-lazy:new.zip replaces_archive=kandelo-lazy:old.zip",
                "fixture".into(),
            )
            .is_err()
        );
    }

    #[test]
    fn materializes_every_inherited_deferred_file_from_a_program_mirror() {
        let _image_state = super::super::lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path().canonicalize().unwrap();
        let programs = repo.join("programs/wasm32");
        fs::create_dir_all(&programs).unwrap();
        let mut writer = zip::ZipWriter::new(fs::File::create(programs.join("tools.zip")).unwrap());
        for (name, mode, bytes) in [
            ("bin/tool", 0o755, &b"archive tool"[..]),
            ("share/tool/data", 0o644, &b"archive data"[..]),
            ("share/tool/empty", 0o644, &b""[..]),
        ] {
            writer
                .start_file(
                    name,
                    zip::write::SimpleFileOptions::default().unix_permissions(mode),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer
            .add_symlink(
                "bin/tool-alias",
                "tool",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.finish().unwrap();
        let program = b"the standalone program";
        let setuid = b"a set-user-ID program";
        let declare = |path: &str, mode: &str, name: &str, bytes: &[u8], digest: bool| {
            fs::write(programs.join(name), bytes).unwrap();
            let hash = if digest {
                format!(" lazy_sha256={:x}", Sha256::digest(bytes))
            } else {
                String::new()
            };
            format!(
                "{path} f {mode} lazy_url=kandelo-lazy:programs/wasm32/{name} lazy_size={}{hash}\n",
                bytes.len()
            )
        };
        let base = repo.join("base.kandelo-disk");
        let write_base = |extra: &str| {
            let manifest = format!(
                "/bin d 0755\n/usr d 0755\n/usr/local d 0755\n/usr/local/bin d 0755\n\
                 {}{}/bin/program-alias l 0777 target=program\n\
                 lazy-archive url=kandelo-lazy:programs/wasm32/tools.zip base=/usr\n{extra}",
                declare("/bin/program", "0755 12 34", "program.wasm", program, true),
                declare("/bin/su", "4755", "su.wasm", setuid, true),
            );
            let path = repo.join("base.kandelo-manifest");
            fs::write(&path, manifest).unwrap();
            let entries = read_manifest(&[path.to_str().unwrap()]).unwrap();
            super::super::begin(&repo.join("image")).unwrap();
            let archives = super::super::archives::plan(&entries, &repo).unwrap();
            apply_entries(&entries, &repo, &repo, None).unwrap();
            super::super::archives::install(archives, &mut 0).unwrap();
            rootfs::link(b"/bin/program", b"/bin/program-hardlink").unwrap();
            let disk = export_image(4 << 20, KANDELO_REFERENCE_EPOCH_MILLIS, b"", &repo.join("image"))
                .unwrap()
                .bytes();
            rootfs::reset();
            fs::write(&base, disk).unwrap();
        };
        let overlay = repo.join("overlay.kandelo-manifest");
        let apply = |mirror: &Path| {
            run(
                Some(&base),
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: &repo,
                    repo: &repo,
                    resolver_artifacts: false,
                    resolver_handoffs: false,
                    reuse_inherited: false,
                    inherited_manifest: None,
                    materialize_lazy: Some(mirror),
                },
                Export {
                    capacity: None,
                    metadata: Metadata::Inherited,
                    eager_budget: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                    output: &repo.join("image"),
                },
                None,
                &BTreeMap::new(),
            )
            .map(|(image, _)| image)
        };
        // Inheritance rules judge the materialized base: an archive member is
        // a resident file by then.
        fs::write(
            &overlay,
            "/usr/local d 0755 1000 1000\n/usr/local/bin d 0755 1000 1000\n\
             /usr/share/tool/data f 0644 inherit=required\n",
        )
        .unwrap();
        write_base("");
        let mirror = repo.as_path();

        let missing = tempfile::tempdir().unwrap();
        let error = apply(missing.path()).unwrap_err();
        assert!(
            error.contains("3 lazy resources are not in the program mirror"),
            "{error}"
        );

        fs::write(programs.join("program.wasm"), vec![b'x'; program.len()]).unwrap();
        let error = apply(mirror).unwrap_err();
        assert!(error.contains("materialize /bin/program"), "{error}");
        fs::write(programs.join("program.wasm"), program).unwrap();

        let bytes = apply(mirror).unwrap();
        let image = describe_container(&bytes, "materialized image").unwrap();
        assert!(image.deferred.is_empty());
        assert!(image.archives.is_empty());
        let entry = |path: &str| {
            image
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .unwrap()
        };
        let digest = |bytes: &[u8]| Some(format!("{:x}", Sha256::digest(bytes)));
        let file = entry("/bin/program");
        assert_eq!(
            (file.mode & 0o7777, file.uid, file.gid, file.nlink),
            (0o755, 12, 34, 2)
        );
        assert_eq!(file.ino, entry("/bin/program-hardlink").ino);
        assert_eq!(file.content_sha256, digest(program));
        assert_eq!(
            entry("/bin/program-alias").symlink_target.as_deref(),
            Some("program")
        );
        let su = entry("/bin/su");
        assert_eq!(
            (su.mode & 0o7777, su.content_sha256.clone()),
            (0o4755, digest(setuid))
        );
        for (path, mode, bytes) in [
            ("/usr/bin/tool", 0o755, &b"archive tool"[..]),
            ("/usr/share/tool/data", 0o644, &b"archive data"[..]),
            ("/usr/share/tool/empty", 0o644, &b""[..]),
        ] {
            let member = entry(path);
            assert_eq!(
                (member.mode & 0o7777, member.content_sha256.clone()),
                (mode, digest(bytes))
            );
        }
        assert_eq!(
            entry("/usr/bin/tool-alias").symlink_target.as_deref(),
            Some("tool")
        );
        for path in ["/usr/local", "/usr/local/bin"] {
            assert_eq!((entry(path).uid, entry(path).gid), (1000, 1000));
        }

        // The output may defer nothing, including what an overlay adds.
        fs::write(
            &overlay,
            format!(
                "/bin/late f 0755 lazy_url=kandelo-lazy:programs/wasm32/program.wasm lazy_size={}\n",
                program.len()
            ),
        )
        .unwrap();
        let error = apply(mirror).unwrap_err();
        assert!(error.contains("still defers 1 files"), "{error}");

        // The image's digest makes the mirror's bytes the image's.
        fs::write(&overlay, "").unwrap();
        write_base(&declare(
            "/bin/unhashed",
            "0755",
            "unhashed.wasm",
            b"no digest",
            false,
        ));
        let error = apply(mirror).unwrap_err();
        assert!(
            error.contains("/bin/unhashed declares no SHA-256"),
            "{error}"
        );
    }
}
