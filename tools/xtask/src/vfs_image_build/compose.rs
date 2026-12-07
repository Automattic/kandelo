use super::{
    Content, Entry, apply_entries, archives, artifact, export_image, read_entries, section_name,
    valid_name, validate_manifest_entries,
};
use runtime_core::rootfs::{self, ByteReq};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use wasm_posix_shared::{Errno, KANDELO_REFERENCE_EPOCH_SECONDS, mode};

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
    capacity: Option<u64>,
    timestamp: u64,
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
    let result = compose(
        &disk,
        &stages,
        inputs.source_tree,
        inputs.repo,
        capacity,
        timestamp,
    );
    rootfs::reset();
    result
}

fn compose(
    disk: &[u8],
    stages: &[Vec<Entry>],
    source_tree: &Path,
    repo: &Path,
    capacity: Option<u64>,
    timestamp: u64,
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
    let capacity = capacity
        .or_else(rootfs::loaded_image_capacity_bytes)
        .filter(|capacity| *capacity != 0 && *capacity <= i64::MAX as u64)
        .ok_or("image capacity must be positive and fit in i64")?;
    let metadata_error = |error| format!("read base image metadata: {error:?}");
    let mut metadata = vec![0; rootfs::copy_image_metadata(None).map_err(metadata_error)?];
    rootfs::copy_image_metadata(Some(&mut metadata)).map_err(metadata_error)?;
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
        let archives = archives::plan(stage, repo)?;
        check_stage(stage, &archives, &mut installed)?;
        apply_entries(stage, source_tree, repo, true, &mut lazy_inode)?;
        archives::install(archives, &mut lazy_inode, &mut archive_id)?;
    }
    export_image(capacity, timestamp, &metadata, source)
}

fn check_stage<'a>(
    stage: &'a [Entry],
    archives: &[archives::PlannedArchive<'a>],
    installed: &mut BTreeSet<String>,
) -> Result<(), String> {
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

    let declared = nodes
        .iter()
        .map(|node| {
            (
                node.path.as_str(),
                matches!(node.content, Content::Directory),
                node.location.as_str(),
            )
        })
        .chain(archives.iter().flat_map(|archive| {
            archive
                .paths()
                .map(|(path, dir)| (path, dir, archive.location()))
        }));
    let mut to_unlink = Vec::new();
    let mut checked_parents = BTreeSet::new();
    for (path, dir, location) in declared {
        // Check from the root down. lstat does not follow the final component,
        // but it could follow an intermediate symlink if we started at the leaf.
        for (end, _) in path.match_indices('/').skip(1) {
            let parent = &path[..end];
            if checked_parents.insert(parent) {
                existing(parent, true, location)?;
            }
        }
        if existing(path, dir, location)? && !dir {
            if !replacements.contains(path) || installed.contains(path) {
                return Err(format!(
                    "{location}: overlay collides with existing {path:?}"
                ));
            }
            to_unlink.push(path);
        }
        if !dir {
            installed.insert(path.into());
        }
    }
    for path in to_unlink {
        rootfs::unlink(path.as_bytes()).map_err(|error| format!("replace {path:?}: {error:?}"))?;
    }
    Ok(())
}

fn existing(path: &str, directory: bool, location: &str) -> Result<bool, String> {
    match rootfs::lstat(path.as_bytes()) {
        Ok(stat) if (stat.st_mode & mode::S_IFMT == mode::S_IFDIR) == directory => Ok(true),
        Ok(_) => Err(format!(
            "{location}: overlay collides with the type of {path:?}"
        )),
        Err(Errno::ENOENT) => Ok(false),
        Err(error) => Err(format!("{location}: stat {path:?}: {error:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs_image_build::{build, compress_image, read_manifest};
    use crate::vfs_image_describe::describe_container;
    use sha2::{Digest, Sha256};
    use wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS;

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
                },
                None,
                KANDELO_REFERENCE_EPOCH_MILLIS,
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
