use super::{
    Content, Entry, apply_entries, archives, artifact, export_image, read_entries, section_name,
    valid_name, validate_manifest_entries,
};
use runtime_core::rootfs::{self, ByteReq};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use wasm_posix_shared::{Errno, KANDELO_REFERENCE_EPOCH_SECONDS, WasmStat, mode};

#[derive(Deserialize)]
struct Selection {
    schema: u32,
    packages: BTreeSet<String>,
}

impl Selection {
    fn load(path: &Path) -> Result<Self, String> {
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

    fn includes(&self, entry: &Entry) -> bool {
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

fn read_disk(path: &Path) -> Result<Vec<u8>, String> {
    fn read(path: &Path) -> std::io::Result<Vec<u8>> {
        // Same expanded limit as the host's image transport.
        const MAX_BYTES: u64 = (1 << 30) + 3 * (16 << 20) + (64 << 10) + 32;
        let file = fs::File::open(path)?;
        let mut input = std::io::BufReader::new(file);
        let compressed =
            std::io::BufRead::fill_buf(&mut input)?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
        let mut bytes = Vec::new();
        if compressed {
            let mut decoder = zstd::stream::Decoder::with_buffer(input)?;
            decoder.window_log_max(30)?;
            decoder.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        } else {
            input.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        }
        if bytes.len() as u64 > MAX_BYTES {
            return Err(std::io::Error::other(
                "base image exceeds the expanded size limit",
            ));
        }
        Ok(bytes)
    }
    read(path).map_err(|error| format!("{}: {error}", path.display()))
}

pub(super) struct Inputs<'a> {
    pub(super) source_tree: &'a Path,
    pub(super) repo: &'a Path,
    pub(super) resolver_artifacts: bool,
    pub(super) reuse_inherited: bool,
}

pub(super) struct Export<'a> {
    pub(super) capacity: Option<u64>,
    pub(super) inode_capacity: Option<u32>,
    pub(super) metadata: Option<&'a Path>,
    pub(super) timestamp: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AbiMetadata {
    kernel_abi: Option<u32>,
    abi_snapshot_sha256: Option<String>,
}

fn export_metadata(source: Option<&Path>) -> Result<Vec<u8>, String> {
    let read_error = |error| format!("read base image metadata: {error:?}");
    let mut inherited = vec![0; rootfs::copy_image_metadata(None).map_err(read_error)?];
    rootfs::copy_image_metadata(Some(&mut inherited)).map_err(read_error)?;
    let Some(path) = source else {
        return Ok(inherited);
    };
    let output = crate::local_build::read_stable_file(path, 1, 64 << 10, "output image metadata")?;
    if !output.trim_ascii_start().starts_with(b"{") {
        return Err(format!(
            "{}: image metadata must be a JSON object",
            path.display()
        ));
    }
    let abi = serde_json::from_slice::<AbiMetadata>(&output)
        .map_err(|error| format!("{}: invalid ABI metadata: {error}", path.display()))?;
    if abi.kernel_abi != Some(wasm_posix_shared::ABI_VERSION) {
        return Err(format!(
            "{}: output metadata must declare kernel ABI {}",
            path.display(),
            wasm_posix_shared::ABI_VERSION
        ));
    }
    if let Some(snapshot) = &abi.abi_snapshot_sha256 {
        super::digest(snapshot)
            .map_err(|error| format!("{}: ABI snapshot: {error}", path.display()))?;
    }
    if !inherited.is_empty() {
        let base = serde_json::from_slice::<AbiMetadata>(&inherited)
            .map_err(|error| format!("invalid inherited image metadata: {error}"))?;
        if base.kernel_abi.is_some() && base.kernel_abi != abi.kernel_abi {
            return Err(format!(
                "{}: output metadata changes inherited kernelAbi",
                path.display()
            ));
        }
        if base.abi_snapshot_sha256.is_some() && base.abi_snapshot_sha256 != abi.abi_snapshot_sha256
        {
            return Err(format!(
                "{}: output metadata changes inherited abiSnapshotSha256",
                path.display()
            ));
        }
    }
    Ok(output)
}

fn bind_artifact(entry: &mut Entry) -> Result<(), String> {
    let package = || {
        entry
            .package
            .as_deref()
            .ok_or("resolver artifacts require package=")
    };
    match &mut entry.content {
        Content::Artifact {
            path, source_path, ..
        } => {
            *path = artifact::resolve(path, source_path.as_deref(), package()?, |key| {
                std::env::var_os(key)
            })?;
        }
        Content::Archive(archive) => archive.bind_source(package()?)?,
        _ => {}
    }
    Ok(())
}

pub(super) fn run(
    base: &Path,
    manifests: &[&str],
    inputs: Inputs<'_>,
    output: Export<'_>,
    selection: Option<&Path>,
) -> Result<Vec<u8>, String> {
    let disk = read_disk(base)?;
    let selection = selection.map(Selection::load).transpose()?;
    let mut stages = Vec::new();
    for manifest in manifests {
        let (path, section) = match manifest.rsplit_once('#') {
            Some((path, section)) if !path.is_empty() && section_name(section) => {
                (path, Some(section))
            }
            Some(_) => return Err(format!("{manifest}: expected path#section")),
            None => (*manifest, None),
        };
        let mut entries = read_entries(path, section)?;
        validate_manifest_entries(&entries)?;
        if let Some(selection) = &selection {
            entries.retain(|entry| selection.includes(entry));
        }
        if inputs.resolver_artifacts {
            for entry in &mut entries {
                bind_artifact(entry).map_err(|error| format!("{}: {error}", entry.location))?;
            }
        }
        stages.push(entries);
    }
    rootfs::set_now(KANDELO_REFERENCE_EPOCH_SECONDS, 0);
    let result = compose(&disk, &stages, inputs, output);
    rootfs::reset();
    result
}

fn compose(
    disk: &[u8],
    stages: &[Vec<Entry>],
    inputs: Inputs<'_>,
    output: Export<'_>,
) -> Result<Vec<u8>, String> {
    let source = |request, out: &mut [u8]| {
        let ByteReq::Image { offset } = request else {
            return Err(Errno::EIO);
        };
        let offset = usize::try_from(offset).map_err(|_| Errno::EIO)?;
        let tail = disk.get(offset..).ok_or(Errno::EIO)?;
        let count = tail.len().min(out.len());
        out[..count].copy_from_slice(&tail[..count]);
        Ok(count)
    };
    rootfs::load_image_for_composition(disk.len() as u64, source)
        .map_err(|error| format!("load base image: {error:?}"))?;
    let capacity = output
        .capacity
        .or_else(rootfs::loaded_image_capacity_bytes)
        .filter(|capacity| *capacity != 0 && *capacity <= i64::MAX as u64)
        .ok_or("image capacity must be positive and fit in i64")?;
    let metadata = export_metadata(output.metadata)?;
    if let Some(inodes) = output.inode_capacity {
        rootfs::set_export_inode_capacity(inodes)
            .map_err(|error| format!("set image inode capacity: {error:?}"))?;
    }
    let inherited_archives = rootfs::archive_payloads()
        .map_err(|error| format!("list base image archives: {error:?}"))?;
    let mut archive_id = inherited_archives
        .iter()
        .map(|(id, _)| *id)
        .max()
        .unwrap_or(0);
    let mut lazy_inode = 0x7fff_0000;
    let mut installed = BTreeSet::new();
    for stage in stages {
        let archives = archives::plan(stage, inputs.repo)?;
        let reused = check_stage(stage, &archives, &mut installed, &inputs)?;
        apply_entries(
            stage,
            inputs.source_tree,
            inputs.repo,
            Some(&reused),
            &mut lazy_inode,
        )?;
        archives::install(archives, &mut lazy_inode, &mut archive_id)?;
    }
    export_image(capacity, output.timestamp, &metadata, source)
}

fn check_stage<'a>(
    stage: &'a [Entry],
    archives: &[archives::PlannedArchive<'a>],
    installed: &mut BTreeSet<String>,
    inputs: &Inputs<'_>,
) -> Result<BTreeSet<String>, String> {
    let nodes: Vec<_> = stage
        .iter()
        .filter(|entry| !matches!(entry.content, Content::Archive(_)))
        .collect();
    let mut replacements = BTreeSet::new();
    for node in &nodes {
        for path in &node.replaces {
            let own_path = path == &node.path && !matches!(node.content, Content::Directory);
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
            if !archive.paths().any(|(member, dir)| path == member && !dir) {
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
                matches!(node.content, Content::Directory),
                Some(*node),
                node.location.as_str(),
            )
        })
        .chain(archives.iter().flat_map(|archive| {
            archive
                .paths()
                .map(|(path, dir)| (path, dir, None, archive.location()))
        }))
        .collect();
    let declared_paths: BTreeSet<_> = declared.iter().map(|(path, ..)| *path).collect();
    let mut materialized_inodes = BTreeSet::new();
    let mut to_unlink = Vec::new();
    let mut reused = BTreeSet::new();
    let mut checked_parents = BTreeSet::new();
    for (path, dir, node, location) in declared {
        // Check from the root down. lstat does not follow the final component,
        // but it could follow an intermediate symlink if we started at the leaf.
        for (end, _) in path.match_indices('/').skip(1) {
            let parent = &path[..end];
            if checked_parents.insert(parent) {
                existing(parent, true, location)?;
            }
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
        if let Some(stat) = existing(path, dir, location)?
            && !dir
        {
            if !installed.contains(path) && replacements.contains(path) {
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
        if !dir {
            installed.insert(path.into());
        }
    }
    for path in to_unlink {
        rootfs::unlink(path.as_bytes()).map_err(|error| format!("replace {path:?}: {error:?}"))?;
    }
    Ok(reused)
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
    let (_, digest) = rootfs::deferred_source(path).map_err(error)?;
    Ok(size == expected_size
        && digest == expected_digest
        && digest != runtime_core::sdef::DIGEST_NONE)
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
    use super::*;
    use crate::vfs_image_build::{build, compress_image, read_manifest};
    use crate::vfs_image_describe::describe_container;
    use runtime_core::kandelo_image_fs::{KandeloImageFs, kandelo_image_span};
    use sha2::{Digest, Sha256};
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

    #[test]
    fn materializes_a_verified_lazy_inode_through_its_alias() {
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
        rootfs::reset();
        rootfs::insert_base_dir(b"/", 0o755, 0, 0, 1).unwrap();
        apply_entries(&entries, repo, repo, None, &mut 0x7fff_0000).unwrap();
        rootfs::link(b"/bin/program", b"/bin/hardlink").unwrap();
        let disk = export_image(4 << 20, timestamp, b"", |_, _| Err(Errno::EIO)).unwrap();
        rootfs::reset();
        let base = repo.join("base.raw");
        fs::write(&base, disk).unwrap();
        let overlay = repo.join("overlay.kandelo-manifest");
        let materialize = "/bin/runner f 0755 12 34 src=program materialize=in-place";
        fs::write(&overlay, materialize).unwrap();
        let apply = || {
            run(
                &base,
                &[overlay.to_str().unwrap()],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    reuse_inherited: false,
                },
                Export {
                    capacity: None,
                    inode_capacity: None,
                    metadata: None,
                    timestamp,
                },
                None,
            )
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
    fn exports_exact_product_metadata_and_inode_capacity() {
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
                &base,
                &[manifest.to_str().unwrap()],
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    reuse_inherited: false,
                },
                Export {
                    capacity: None,
                    inode_capacity: Some(65_536),
                    metadata: Some(&file),
                    timestamp,
                },
                None,
            )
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
        let (offset, length) = kandelo_image_span(&image).unwrap();
        let fs =
            KandeloImageFs::mount(&image[offset as usize..(offset + length) as usize]).unwrap();
        assert_eq!(fs.statfs().unwrap().f_files, 65_536);
    }

    #[test]
    fn composes_sections_with_existing_partial_selection() {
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
                "lazy-archive url=kandelo-lazy:bundle.zst base=/bin required=base format=zstd\n",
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
                "lazy-archive url=kandelo-lazy:bundle.zst base=/bin required=overlay format=zstd package=keep replaces=/bin/overlay\n",
                "lazy-archive url=kandelo-lazy:missing.zip base=/bin required=missing package=skip\n",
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
                &base,
                stages,
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    reuse_inherited: false,
                },
                Export {
                    capacity: None,
                    inode_capacity: None,
                    metadata: None,
                    timestamp: KANDELO_REFERENCE_EPOCH_MILLIS,
                },
                Some(&selection),
            )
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
                &base,
                manifests,
                Inputs {
                    source_tree: repo,
                    repo,
                    resolver_artifacts: false,
                    reuse_inherited,
                },
                Export {
                    capacity: None,
                    inode_capacity: None,
                    metadata: None,
                    timestamp,
                },
                None,
            )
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
}
