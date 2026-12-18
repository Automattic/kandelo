//! Compose the package-backed shell from the rootfs and ordered manifest sections.

use super::{
    Content, Entry, MAX_TIMESTAMP_SECONDS, artifact,
    compose::{self, Selection},
    compress_image,
    eager_budget::{Budget, EagerContent},
    ordered_json::{Object, Value},
    parse_entry, read_sectioned_manifest, scummvm, shell_demo, shell_sdk, validate_manifest_entries,
};
use runtime_core::kandelo_image_fs::{KandeloImageFs, kandelo_image_span};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use wasm_posix_shared::{ABI_VERSION, Errno, KANDELO_REFERENCE_EPOCH_SECONDS};

const USAGE: &str = "usage: xtask vfs-image build-shell -o <output> \
     [--selection <json> | --optional-packages <name,...>]";
const INODE_CAPACITY: u32 = 64 * 1024;
const MIN_FREE_INODES: u64 = 32 * 1024;

pub(super) fn image_metadata(
    inherited: &[u8],
    selection: Option<&Selection>,
    optional: &BTreeSet<String>,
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
    // Likewise only a shell with optional packages added records them, so it
    // can never pass for the standard shell; without them the standard
    // shell's metadata is unchanged.
    if !optional.is_empty() {
        metadata.insert(
            "optionalPackages".into(),
            Value::Object(Object(vec![
                ("schema".into(), one()),
                (
                    "packages".into(),
                    Value::Array(optional.iter().cloned().map(Value::String).collect()),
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
    /// Lazy files of unselected packages, by path, with their manifest location.
    omitted: BTreeMap<String, String>,
    /// Lazy archives of unselected packages, by address, with their manifest
    /// location.
    omitted_archives: BTreeMap<String, String>,
}

/// The lazy archives of the optional packages this shell carries: those a
/// partial `selection` names, or the `optional` ones added to the standard
/// shell. Each needs the shell packages it requires at run time; an image
/// that carried it without them would ship a tool that cannot run.
fn optional_archives(
    repo: &Path,
    selection: Option<&Selection>,
    optional: &BTreeSet<String>,
    dependencies: &BTreeSet<&str>,
) -> Result<Vec<Entry>, String> {
    if selection.is_none() && optional.is_empty() {
        return Ok(Vec::new());
    }
    if selection.is_some() && !optional.is_empty() {
        return Err("--optional-packages extends the standard shell; \
             a partial --selection names its optional packages itself"
            .into());
    }
    let list = crate::shell_optional::OptionalPackages::read(repo)?;
    list.require_outside_shell(|name| dependencies.contains(name))?;
    if let Some(unknown) = optional
        .iter()
        .find(|name| !list.specs.iter().any(|spec| &spec.name == *name))
    {
        return Err(format!(
            "{unknown} is not an optional shell package ({})",
            crate::shell_optional::OPTIONAL_PACKAGES
        ));
    }
    let mut entries = Vec::new();
    for spec in list.specs {
        if let Some(selection) = selection {
            if !selection.packages.contains(&spec.name) {
                continue;
            }
            if let Some(missing) = spec.requires.difference(&selection.packages).next() {
                return Err(format!(
                    "{} needs {missing} in the partial shell selection",
                    spec.name
                ));
            }
        } else {
            if !optional.contains(&spec.name) {
                continue;
            }
            if let Some(missing) = spec.requires.iter().find(|dep| !dependencies.contains(dep.as_str())) {
                return Err(format!(
                    "{} needs {missing}, which the standard shell does not carry",
                    spec.name
                ));
            }
        }
        let base = spec.mount_prefix.strip_suffix('/').unwrap_or(&spec.mount_prefix);
        let base = if base.is_empty() { "/" } else { base };
        let line = format!(
            "lazy-archive url=kandelo-lazy:{} base={base} package={} id={}",
            spec.resolver_path, spec.name, spec.id,
        );
        let location = format!("optional-packages.json: {}", spec.name);
        entries.push(parse_entry(&line, location)?.expect("archive declaration"));
    }
    Ok(entries)
}

fn prepare_stages(
    repo: &Path,
    selection: Option<&Selection>,
    optional: &BTreeSet<String>,
) -> Result<ShellPlan, String> {
    let manifest = repo.join("images/vfs/manifests/shell/shell.kandelo-manifest");
    let config = repo.join("packages/registry/shell");
    let mut sections = read_sectioned_manifest(&manifest)?;
    let recipe = crate::pkg_manifest::DepsManifest::load(&config.join("package.toml"))?;
    let dependencies = recipe
        .depends_on
        .iter()
        .map(|dep| dep.name.as_str())
        .collect::<BTreeSet<_>>();
    let archives = optional_archives(repo, selection, optional, &dependencies)?;
    if !archives.is_empty() {
        sections
            .iter_mut()
            .find(|(section, _)| section == "archives")
            .ok_or("shell manifest is missing its archives section")?
            .1
            .extend(archives);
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
                    match &entry.content {
                        Content::Archive(archive) => {
                            if let Some(url) = archive.lazy_url() {
                                plan.omitted_archives
                                    .insert(url.to_owned(), entry.location.clone());
                            }
                        }
                        Content::Artifact {
                            lazy_url: Some(_), ..
                        }
                        | Content::Lazy { .. }
                            if !entry.replaces.contains(&entry.path) =>
                        {
                            plan.omitted
                                .insert(entry.path.clone(), entry.location.clone());
                        }
                        _ => {}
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

fn check_image(
    image: &[u8],
    omitted: &BTreeMap<String, String>,
    omitted_archives: &BTreeMap<String, String>,
) -> Result<(), String> {
    let (offset, length) = kandelo_image_span(&image)
        .map_err(|error| format!("inspect shell image container: {error:?}"))?;
    let body = image
        .get(offset as usize..(offset + length) as usize)
        .ok_or("shell image body is outside the container")?;
    let fs = KandeloImageFs::mount(body)
        .map_err(|error| format!("mount shell image for its checks: {error:?}"))?;
    super::layout::check(&fs, "shell image", runtime_core::image_policy::LayoutScope::GeneralPurpose)?;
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
    if !omitted_archives.is_empty() {
        let deferred = fs
            .deferred_section()
            .map_err(|error| format!("read shell image archives: {error:?}"))?;
        for archive in deferred.iter().flat_map(|section| &section.archives) {
            if let Some(location) = std::str::from_utf8(&archive.uri)
                .ok()
                .and_then(|uri| omitted_archives.get(uri))
            {
                return Err(format!(
                    "{location}: partial shell contains unselected archive {}",
                    String::from_utf8_lossy(&archive.uri)
                ));
            }
        }
    }
    Ok(())
}

/// Hold the shell to its eager-content budget. The compressed ceiling is what
/// every visitor of the standard shell downloads. Optional packages are lazy
/// archives, so they add no eager file bytes (those limits still hold), but
/// their path catalogs must be present at boot and so add compressed bytes. A
/// build that names them chose that cost: report it rather than fail.
fn check_budget(
    budget: &Budget,
    path: &Path,
    eager: &EagerContent,
    compressed: u64,
    optional: &BTreeSet<String>,
) -> Result<Option<String>, String> {
    let Some(over) = budget.compressed_overage(compressed).filter(|_| !optional.is_empty()) else {
        budget.check(path, eager, Some(compressed))?;
        return Ok(None);
    };
    budget.check(path, eager, None)?;
    Ok(Some(format!(
        "Optional packages ({}) take the compressed image to {compressed} bytes, \
         {over} over the standard shell's {}-byte ceiling, which they do not change.",
        optional.iter().cloned().collect::<Vec<_>>().join(", "),
        compressed - over,
    )))
}

fn build_shell(
    repo: &Path,
    output: &Path,
    selection: Option<&Selection>,
    optional: &BTreeSet<String>,
) -> Result<(), String> {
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
    let ShellPlan {
        stages,
        omitted,
        omitted_archives,
    } = prepare_stages(repo, selection, optional)?;
    if !optional.is_empty() {
        println!(
            "Adding optional packages to the standard shell: {}",
            optional.iter().cloned().collect::<Vec<_>>().join(", ")
        );
    }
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
            materialize_lazy: None,
        },
        compose::Export {
            capacity: None,
            inode_capacity: Some(INODE_CAPACITY),
            metadata: compose::Metadata::Shell(selection, optional),
            eager_budget: Some((&budget_path, &budget)),
            timestamp: epoch * 1000,
        },
    )?;
    check_image(&image, &omitted, &omitted_archives)?;
    let bytes = compress_image(&image).map_err(|error| format!("compress shell image: {error}"))?;
    let eager = eager.expect("measured shell content");
    if let Some(report) = check_budget(&budget, &budget_path, &eager, bytes.len() as u64, optional)? {
        println!("{report}");
    }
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
    let (selection, optional) = match rest {
        [] => (None, BTreeSet::new()),
        [flag, path] if flag == "--selection" => (Some(Selection::load(Path::new(path))?), BTreeSet::new()),
        [flag, names] if flag == "--optional-packages" => (None, parse_optional_packages(names)?),
        _ => return Err(USAGE.into()),
    };
    build_shell(&crate::repo_root(), Path::new(output), selection.as_ref(), &optional)
}

/// `--optional-packages a,b`: distinct package names. Whether each is an
/// optional shell package is checked against the list when the shell is
/// planned.
fn parse_optional_packages(value: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for name in value.split(',') {
        if !crate::shell_optional::is_name(name) || !names.insert(name.to_string()) {
            return Err(format!(
                "--optional-packages must list distinct package names: {value:?}"
            ));
        }
    }
    Ok(names)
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
        let plan = prepare_stages(&crate::repo_root(), Some(&selection), &BTreeSet::new()).unwrap();
        let entries: Vec<_> = plan.stages.iter().flatten().collect();
        assert_eq!(entries[0].path, "/bin/bash");
        assert!(entries[0].materialize);
        assert!(entries.iter().any(|entry| entry.path == "/usr/bin/less"));
        assert!(
            plan.omitted_archives
                .contains_key("kandelo-lazy:programs/wasm32/vim.zip")
        );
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

    fn has_archive(plan: &ShellPlan, owner: &str, url: &str) -> bool {
        plan.stages.iter().flatten().any(|entry| {
            entry.package.as_deref() == Some(owner)
                && matches!(&entry.content, Content::Archive(archive)
                    if archive.lazy_url() == Some(url))
        })
    }

    #[test]
    fn plans_selected_optional_archives_only_with_their_requirements() {
        let repo = crate::repo_root();
        assert!(optional_archives(&repo, None, &BTreeSet::new(), &BTreeSet::new()).unwrap().is_empty());
        let mut selection: Selection = serde_json::from_str(
            r#"{"schema":1,"packages":["bash","ca-certificates","ncurses","rootfs","flang-browser-bundle"]}"#,
        )
        .unwrap();
        let error = prepare_stages(&repo, Some(&selection), &BTreeSet::new()).err().unwrap();
        assert!(error.contains("flang-browser-bundle needs kandelo-sdk-browser-bundle"));

        selection.packages.insert("kandelo-sdk-browser-bundle".into());
        let partial = prepare_stages(&repo, Some(&selection), &BTreeSet::new()).unwrap();
        assert!(has_archive(&partial, "flang-browser-bundle", "kandelo-lazy:programs/wasm32/flang.zip"));
        assert!(!has_archive(&partial, "zig-browser-bundle", "kandelo-lazy:programs/wasm32/zig.zip"));

        selection.packages.extend(["zig-browser-bundle".into(), "wasm-fork-instrument".into()]);
        let partial = prepare_stages(&repo, Some(&selection), &BTreeSet::new()).unwrap();
        assert!(has_archive(&partial, "zig-browser-bundle", "kandelo-lazy:programs/wasm32/zig.zip"));
    }

    #[test]
    fn preserves_shell_metadata_order_and_adds_only_selected_packages() {
        let inherited = format!(
            r#"{{"version":1,"kernelAbi":{ABI_VERSION},"createdBy":"mkrootfs build","extra":true}}"#
        );
        let expected = format!(
            r#"{{"version":1,"kernelAbi":{ABI_VERSION},"createdBy":"build-source-rootfs-shell-image","extra":true,"shellComposition":{{"schema":1,"kind":"package-rootfs-shell"}}"#
        );
        let none = BTreeSet::new();
        let canonical = image_metadata(inherited.as_bytes(), None, &none).unwrap();
        assert_eq!(canonical, format!("{expected}}}").as_bytes());
        let selection = serde_json::from_str(r#"{"schema":1,"packages":["less","bash"]}"#).unwrap();
        let partial = image_metadata(inherited.as_bytes(), Some(&selection), &none).unwrap();
        assert_eq!(
            partial,
            format!(r#"{expected},"partialSelection":{{"schema":1,"packages":["bash","less"]}}}}"#)
                .as_bytes()
        );
        let optional = ["zig-browser-bundle".to_string(), "d-browser-bundle".to_string()].into();
        let extended = image_metadata(inherited.as_bytes(), None, &optional).unwrap();
        assert_eq!(
            extended,
            format!(
                r#"{expected},"optionalPackages":{{"schema":1,"packages":["d-browser-bundle","zig-browser-bundle"]}}}}"#
            )
            .as_bytes()
        );
        assert!(image_metadata(br#"{"version":1}"#, None, &none).is_err());
    }

    #[test]
    fn refuses_a_rootfs_built_for_another_kernel_abi() {
        let none = BTreeSet::new();
        for abi in [
            (ABI_VERSION - 1).to_string(),
            (ABI_VERSION + 1).to_string(),
            format!("\"{ABI_VERSION}\""),
            format!("{ABI_VERSION}.5"),
            "null".to_string(),
        ] {
            let inherited =
                format!(r#"{{"version":1,"kernelAbi":{abi},"createdBy":"mkrootfs build"}}"#);
            let error = image_metadata(inherited.as_bytes(), None, &none).unwrap_err();
            assert_eq!(
                error,
                format!("rootfs dependency must explicitly declare kernel ABI {ABI_VERSION}"),
                "{abi}"
            );
        }
    }

    #[test]
    fn adds_optional_archives_to_the_standard_shell() {
        let repo = crate::repo_root();
        let recipe =
            crate::pkg_manifest::DepsManifest::load(&repo.join("packages/registry/shell/package.toml"))
                .unwrap();
        let dependencies = recipe.depends_on.iter().map(|dep| dep.name.as_str()).collect();
        let archives = |optional: &[&str]| {
            let optional = optional.iter().map(|name| name.to_string()).collect();
            optional_archives(&repo, None, &optional, &dependencies)
        };
        let paths = |entries: Vec<Entry>| {
            entries
                .into_iter()
                .map(|entry| match entry.content {
                    Content::Archive(archive) => (
                        entry.package.unwrap(),
                        archive.lazy_url().unwrap().to_owned(),
                    ),
                    _ => panic!("optional package is not an archive"),
                })
                .collect::<Vec<_>>()
        };
        assert!(archives(&[]).unwrap().is_empty());
        assert_eq!(
            paths(archives(&["zig-browser-bundle", "flang-browser-bundle"]).unwrap()),
            [
                ("flang-browser-bundle".to_string(), "kandelo-lazy:programs/wasm32/flang.zip".to_string()),
                ("zig-browser-bundle".to_string(), "kandelo-lazy:programs/wasm32/zig.zip".to_string()),
            ]
        );
        let error = archives(&["ffmpeg"]).err().unwrap();
        assert!(error.contains("ffmpeg is not an optional shell package"), "{error}");
        let error = archives(&["zig-browser-bundle"])
            .and(optional_archives(&repo, None, &["zig-browser-bundle".into()].into(), &BTreeSet::new()))
            .err()
            .unwrap();
        assert!(error.contains("which the standard shell does not carry"), "{error}");

        let selection: Selection = serde_json::from_str(
            r#"{"schema":1,"packages":["bash","ca-certificates","ncurses","rootfs"]}"#,
        )
        .unwrap();
        let error = optional_archives(&repo, Some(&selection), &["zig-browser-bundle".into()].into(), &dependencies)
            .err()
            .unwrap();
        assert!(error.contains("a partial --selection names its optional packages"), "{error}");
    }

    #[test]
    fn reports_only_an_extended_shell_over_the_compressed_ceiling() {
        let path = crate::repo_root().join("packages/registry/shell/eager-budget.json");
        let budget = Budget::load(&path).unwrap();
        let small = EagerContent {
            bytes: 5,
            files: vec![("/usr/bin/example".into(), 5)],
        };
        let ceiling = budget.compressed_overage(u64::MAX).map(|over| u64::MAX - over).unwrap();
        let none = BTreeSet::new();
        let optional = ["zig-browser-bundle".to_string()].into();
        assert_eq!(check_budget(&budget, &path, &small, ceiling, &optional).unwrap(), None);
        assert!(check_budget(&budget, &path, &small, ceiling + 10, &none).is_err());
        let report = check_budget(&budget, &path, &small, ceiling + 10, &optional)
            .unwrap()
            .unwrap();
        assert!(report.contains("(zig-browser-bundle)"), "{report}");
        assert!(report.contains(&format!("10 over the standard shell's {ceiling}-byte ceiling")), "{report}");
        // The eager limits still hold.
        let large = EagerContent {
            bytes: u64::MAX,
            files: vec![],
        };
        assert!(check_budget(&budget, &path, &large, ceiling + 10, &optional).is_err());
    }

    #[test]
    fn parses_the_optional_package_flag() {
        assert_eq!(
            parse_optional_packages("zig-browser-bundle,d-browser-bundle").unwrap(),
            ["d-browser-bundle".to_string(), "zig-browser-bundle".to_string()].into()
        );
        for bad in ["", "a,,b", "a,a", "Bad"] {
            assert!(parse_optional_packages(bad).is_err(), "{bad}");
        }
    }
}
