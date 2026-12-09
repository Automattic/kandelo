//! Compose the package-backed shell from the rootfs and ordered manifest sections.

use super::{
    Content, Entry, MAX_TIMESTAMP_SECONDS, artifact,
    compose::{self, Selection},
    compress_image,
    eager_budget::Budget,
    ordered_json::{Object, Value},
    parse_entry, read_sectioned_manifest, scummvm, shell_demo, shell_sdk, validate_manifest_entries,
};
use runtime_core::kandelo_image_fs::{KandeloImageFs, kandelo_image_span};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use wasm_posix_shared::{ABI_VERSION, Errno, KANDELO_REFERENCE_EPOCH_SECONDS};

const USAGE: &str = "usage: xtask vfs-image build-shell -o <output> [--selection <json>]";
const INODE_CAPACITY: u32 = 64 * 1024;
const MIN_FREE_INODES: u64 = 32 * 1024;

pub(super) fn image_metadata(
    inherited: &[u8],
    selection: Option<&Selection>,
) -> Result<Vec<u8>, String> {
    let mut metadata: Object = serde_json::from_slice(inherited)
        .map_err(|error| format!("rootfs dependency has invalid metadata: {error}"))?;
    if !matches!(
        metadata.get("kernelAbi"),
        Some(Value::Number(abi)) if abi.as_u64() == Some(u64::from(ABI_VERSION))
    ) {
        return Err(format!(
            "rootfs dependency must explicitly declare kernel ABI {ABI_VERSION}"
        ));
    }
    let one = || Value::Number(1.into());
    metadata.insert("version".into(), one());
    metadata.insert(
        "createdBy".into(),
        Value::String("build-source-rootfs-shell-image".into()),
    );
    metadata.insert(
        "shellComposition".into(),
        Value::Object(Object(vec![
            ("schema".into(), one()),
            ("kind".into(), Value::String("package-rootfs-shell".into())),
        ])),
    );
    if let Some(selection) = selection {
        metadata.insert(
            "partialSelection".into(),
            Value::Object(Object(vec![
                ("schema".into(), one()),
                (
                    "packages".into(),
                    Value::Array(
                        selection
                            .packages
                            .iter()
                            .cloned()
                            .map(Value::String)
                            .collect(),
                    ),
                ),
            ])),
        );
    }
    serde_json::to_vec(&metadata).map_err(|error| error.to_string())
}

fn stage_generated(entries: &mut [Entry], artifact: &str, bytes: Vec<u8>) -> Result<(), String> {
    let mut generated = Some(bytes);
    for entry in entries {
        if let Content::Artifact {
            path,
            source_path,
            lazy_url,
        } = &entry.content
        {
            if path != Path::new(artifact) || source_path.is_some() || lazy_url.is_some() {
                return Err(format!(
                    "{}: expected a resident artifact={artifact} declaration",
                    entry.location
                ));
            }
            let bytes = generated
                .take()
                .ok_or_else(|| format!("{}: duplicate artifact={artifact}", entry.location))?;
            entry.content = Content::Generated(bytes);
        }
    }
    if generated.is_some() {
        return Err(format!("shell manifest is missing artifact={artifact}"));
    }
    Ok(())
}

#[derive(Default)]
struct ShellPlan {
    stages: Vec<Vec<Entry>>,
    omitted: BTreeMap<String, String>,
}

fn optional_archives(
    repo: &Path,
    selection: Option<&Selection>,
    dependencies: &BTreeSet<&str>,
) -> Result<Vec<Entry>, String> {
    let Some(selection) = selection else {
        return Ok(Vec::new());
    };
    let mut entries = Vec::new();
    for spec in crate::partial_image::read_optional_package_specs(repo, |name| {
        dependencies.contains(name)
    })? {
        if !selection.packages.contains(&spec.name) {
            continue;
        }
        if let Some(missing) = spec.requires.difference(&selection.packages).next() {
            return Err(format!(
                "{} needs {missing} in the partial shell selection",
                spec.name
            ));
        }
        let base = spec.mount_prefix.strip_suffix('/').unwrap_or(&spec.mount_prefix);
        let base = if base.is_empty() { "/" } else { base };
        let line = format!(
            "lazy-archive url=kandelo-lazy:{} base={base} required={} package={} id={}",
            spec.resolver_path, spec.required_member, spec.name, spec.id,
        );
        let location = format!("optional-packages.json: {}", spec.name);
        entries.push(parse_entry(&line, location)?.expect("archive declaration"));
    }
    Ok(entries)
}

fn prepare_stages(repo: &Path, selection: Option<&Selection>) -> Result<ShellPlan, String> {
    let manifest = repo.join("images/vfs/manifests/shell/shell.kandelo-manifest");
    let config = repo.join("packages/registry/shell");
    let mut sections = read_sectioned_manifest(&manifest)?;
    let recipe = crate::pkg_manifest::DepsManifest::load(&config.join("package.toml"))?;
    let dependencies = recipe
        .depends_on
        .iter()
        .map(|dep| dep.name.as_str())
        .collect::<BTreeSet<_>>();
    let optional = optional_archives(repo, selection, &dependencies)?;
    if !optional.is_empty() {
        let archives = sections
            .iter_mut()
            .find(|(section, _)| section == "archives")
            .ok_or("shell manifest is missing its archives section")?;
        archives.1.extend(optional);
    }
    for (_, entries) in &sections {
        validate_manifest_entries(entries)?;
    }
    let mut demo = Some(shell_demo::prepare_files(
        &config.join("source-rootfs-shell-demo.json"),
        &config.join("source-rootfs-shell-demo-profiles.json"),
        selection,
        Some(&dependencies),
    )?);
    let mut sdk = shell_sdk::prepare(sections.iter().flat_map(|(_, entries)| entries), selection)?;
    let mut catalog = None;
    if selection.is_none_or(|selection| selection.packages.contains("scummvm")) {
        let scummvm = scummvm::Catalog::load(&config.join("scummvm-freeware-games.json"))?;
        scummvm.verify_demo_menu(demo.as_deref().expect("prepared demo"))?;
        catalog = Some(scummvm.tsv().into_bytes());
    }
    let mut plan = ShellPlan::default();
    for (section, mut entries) in sections {
        if let Some(selection) = selection {
            entries.retain(|entry| {
                let include = selection.includes(entry)
                    || (matches!(section.as_str(), "demo" | "rust-sdk")
                        && entry.package.as_deref() == Some("shell"));
                if !include {
                    let paths = match &entry.content {
                        Content::Archive(archive) => archive.required_deferred_paths().collect(),
                        Content::Artifact {
                            lazy_url: Some(_), ..
                        }
                        | Content::Lazy { .. } => {
                            vec![entry.path.clone()]
                        }
                        _ => Vec::new(),
                    };
                    for path in paths {
                        if !entry.replaces.contains(&path) {
                            plan.omitted.insert(path, entry.location.clone());
                        }
                    }
                }
                include
            });
        }
        match section.as_str() {
            "demo" => stage_generated(
                &mut entries,
                "demo-config",
                demo.take().expect("one demo section"),
            )?,
            "rust-sdk" => {
                let Some(bytes) = sdk.take() else { continue };
                stage_generated(&mut entries, "rust-sdk-identity", bytes)?;
            }
            "scummvm-data" => {
                let Some(bytes) = catalog.take() else {
                    continue;
                };
                stage_generated(&mut entries, "catalog", bytes)?;
            }
            _ => {}
        }
        plan.stages.push(entries);
    }
    if demo.is_some() || sdk.is_some() || catalog.is_some() {
        return Err("shell manifest is missing a section for its generated files".into());
    }
    for id in ["bash", "terminfo", "ca-certificates"] {
        if !plan
            .stages
            .iter()
            .flatten()
            .any(|entry| entry.id.as_deref() == Some(id))
        {
            return Err(format!("shell build requires the manifest entry id={id}"));
        }
    }
    Ok(plan)
}

fn check_image(image: &[u8], omitted: &BTreeMap<String, String>) -> Result<(), String> {
    let (offset, length) = kandelo_image_span(&image)
        .map_err(|error| format!("inspect shell image container: {error:?}"))?;
    let body = image
        .get(offset as usize..(offset + length) as usize)
        .ok_or("shell image body is outside the container")?;
    let fs = KandeloImageFs::mount(body)
        .map_err(|error| format!("mount shell image for headroom check: {error:?}"))?;
    let free = fs
        .statfs()
        .map_err(|error| format!("read shell image headroom: {error:?}"))?
        .f_ffree;
    if free < MIN_FREE_INODES {
        return Err(format!(
            "shell image has {free} free inodes, {MIN_FREE_INODES} required"
        ));
    }
    for (path, location) in omitted {
        match fs.resolve(path.as_bytes(), false) {
            Err(Errno::ENOENT) => {}
            Ok(_) => {
                return Err(format!(
                    "{location}: partial shell contains unselected {path}"
                ));
            }
            Err(error) => return Err(format!("{location}: inspect omitted {path}: {error:?}")),
        }
    }
    Ok(())
}

fn build_shell(repo: &Path, output: &Path, selection: Option<&Selection>) -> Result<(), String> {
    let env = |key: &str| std::env::var_os(key);
    let base = artifact::resolve(Path::new("rootfs.kandelo-disk"), None, "rootfs", env)?;
    let budget_path = repo.join("packages/registry/shell/eager-budget.json");
    let budget = Budget::load(&budget_path)?;
    let epoch = match std::env::var("SOURCE_DATE_EPOCH") {
        Ok(value)
            if value == "0"
                || (!value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit())) =>
        {
            value
                .parse::<u64>()
                .map_err(|_| "invalid SOURCE_DATE_EPOCH")?
        }
        Ok(_) => return Err("invalid SOURCE_DATE_EPOCH".into()),
        Err(std::env::VarError::NotPresent) => KANDELO_REFERENCE_EPOCH_SECONDS,
        Err(error) => return Err(error.to_string()),
    };
    if epoch > MAX_TIMESTAMP_SECONDS {
        return Err("SOURCE_DATE_EPOCH exceeds the supported range".into());
    }
    let ShellPlan { stages, omitted } = prepare_stages(repo, selection)?;
    let (image, eager) = compose::assemble(
        Some(&base),
        stages,
        compose::Inputs {
            source_tree: &repo.join("images/rootfs"),
            repo,
            resolver_artifacts: true,
            resolver_handoffs: true,
            reuse_inherited: true,
            inherited_manifest: Some(&repo.join("images/rootfs/packages.kandelo-manifest")),
        },
        compose::Export {
            capacity: None,
            inode_capacity: Some(INODE_CAPACITY),
            metadata: compose::Metadata::Shell(selection),
            eager_budget: Some((&budget_path, &budget)),
            timestamp: epoch * 1000,
        },
    )?;
    check_image(&image, &omitted)?;
    let bytes = compress_image(&image).map_err(|error| format!("compress shell image: {error}"))?;
    budget.check(
        &budget_path,
        &eager.expect("measured shell content"),
        Some(bytes.len() as u64),
    )?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("stage shell image in {}: {error}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(|error| format!("set shell image permissions: {error}"))?;
    }
    file.write_all(&bytes)
        .map_err(|error| format!("write shell image: {error}"))?;
    file.persist_noclobber(output)
        .map_err(|error| format!("publish {}: {}", output.display(), error.error))?;
    Ok(())
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [flag, output, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    if flag != "-o" {
        return Err(USAGE.into());
    }
    let selection = match rest {
        [] => None,
        [flag, path] if flag == "--selection" => Some(Selection::load(Path::new(path))?),
        _ => return Err(USAGE.into()),
    };
    build_shell(&crate::repo_root(), Path::new(output), selection.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_a_partial_shell_using_the_manifest_sections() {
        let selection = serde_json::from_str(
            r#"{"schema":1,"packages":["bash","ca-certificates","less","ncurses","rootfs"]}"#,
        )
        .unwrap();
        let plan = prepare_stages(&crate::repo_root(), Some(&selection)).unwrap();
        let entries: Vec<_> = plan.stages.iter().flatten().collect();
        assert_eq!(entries[0].path, "/bin/bash");
        assert!(entries[0].materialize);
        assert!(entries.iter().any(|entry| entry.path == "/usr/bin/less"));
        assert!(plan.omitted.contains_key("/usr/bin/vim"));
        assert!(!plan.omitted.contains_key("/usr/bin/less"));
        assert!(!plan.omitted.contains_key("/usr/bin/gettext"));
        assert!(
            !entries
                .iter()
                .any(|entry| entry.package.as_deref() == Some("scummvm"))
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry.path.ends_with("rust-sdk/manifest.json"))
        );
        assert_eq!(entries.last().unwrap().path, "/etc/kandelo/demo.json");
        assert!(matches!(
            entries.last().unwrap().content,
            Content::Generated(_)
        ));
    }

    #[test]
    fn plans_selected_optional_archives_only_with_their_requirements() {
        let repo = crate::repo_root();
        assert!(optional_archives(&repo, None, &BTreeSet::new()).unwrap().is_empty());
        let mut selection: Selection = serde_json::from_str(
            r#"{"schema":1,"packages":["bash","ca-certificates","ncurses","rootfs","flang-browser-bundle"]}"#,
        )
        .unwrap();
        let error = prepare_stages(&repo, Some(&selection)).err().unwrap();
        assert!(error.contains("flang-browser-bundle needs kandelo-sdk-browser-bundle"));

        selection.packages.insert("kandelo-sdk-browser-bundle".into());
        let partial = prepare_stages(&repo, Some(&selection)).unwrap();
        let has_archive = |plan: &ShellPlan, owner: &str, path: &str| {
            plan.stages.iter().flatten().any(|entry| {
                entry.package.as_deref() == Some(owner)
                    && matches!(&entry.content, Content::Archive(archive)
                        if archive.required_deferred_paths().any(|member| member == path))
            })
        };
        assert!(has_archive(&partial, "flang-browser-bundle", "/usr/bin/flang"));
        assert!(!has_archive(&partial, "zig-browser-bundle", "/usr/bin/zig"));

        selection.packages.extend(["zig-browser-bundle".into(), "wasm-fork-instrument".into()]);
        let partial = prepare_stages(&repo, Some(&selection)).unwrap();
        assert!(has_archive(&partial, "zig-browser-bundle", "/usr/bin/zig"));
    }

    #[test]
    fn preserves_shell_metadata_order_and_adds_only_selected_packages() {
        let inherited = format!(
            r#"{{"version":1,"kernelAbi":{ABI_VERSION},"createdBy":"mkrootfs build","extra":true}}"#
        );
        let expected = format!(
            r#"{{"version":1,"kernelAbi":{ABI_VERSION},"createdBy":"build-source-rootfs-shell-image","extra":true,"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}}"#
        );
        let canonical = image_metadata(inherited.as_bytes(), None).unwrap();
        assert_eq!(canonical, format!("{expected}}}").as_bytes());
        let selection = serde_json::from_str(r#"{"schema":1,"packages":["less","bash"]}"#).unwrap();
        let partial = image_metadata(inherited.as_bytes(), Some(&selection)).unwrap();
        assert_eq!(
            partial,
            format!(r#"{expected},"partialSelection":{{"schema":1,"packages":["bash","less"]}}}}"#)
                .as_bytes()
        );
        assert!(image_metadata(br#"{"version":1}"#, None).is_err());
    }
}
