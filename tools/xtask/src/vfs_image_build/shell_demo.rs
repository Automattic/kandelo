//! Merge the shell's tracked demo profiles and apply its package selection.
//! The existing browser contract validates profile behavior. Preserve field
//! order here because the serialized document is part of the disk artifact.

use super::{
    compose::Selection,
    ordered_json::{Object, Value},
    valid_name,
};
use std::collections::BTreeSet;
use std::path::Path;

const MAX_DEMO_BYTES: usize = 256 * 1024;
const USAGE: &str = "usage: xtask vfs-image prepare-shell-demo <base.json> <profiles.json> <output.json> [--selection <selection.json>]";

fn load(path: &Path) -> Result<Object, String> {
    let bytes =
        crate::local_build::read_stable_file(path, 1, MAX_DEMO_BYTES, "shell demo document")?;
    let document: Object = serde_json::from_slice(&bytes)
        .map_err(|error| format!("{}: invalid demo document: {error}", path.display()))?;
    if !matches!(document.get("version"), Some(Value::Number(version)) if version.as_u64() == Some(1))
    {
        return Err(format!(
            "{}: demo document must declare version 1",
            path.display()
        ));
    }
    Ok(document)
}

fn take_profiles(document: &mut Object) -> Result<Object, String> {
    // Replace the value without changing the field's position.
    let Some(profiles) = document.get_mut("profiles") else {
        return Ok(Object::default());
    };
    match std::mem::replace(profiles, Value::Null) {
        Value::Object(profiles) => Ok(profiles),
        _ => Err("demo profiles must be a JSON object".into()),
    }
}

fn requirements<'a>(id: &str, profile: &'a Value) -> Result<BTreeSet<&'a str>, String> {
    let Value::Object(fields) = profile else {
        return Err(format!("demo profile {id:?} must be an object"));
    };
    let Some(requires) = fields.get("requires") else {
        return Ok(BTreeSet::new());
    };
    let Value::Array(requires) = requires else {
        return Err(format!(
            "demo profile {id:?} must list its required packages"
        ));
    };
    let mut names = BTreeSet::new();
    for package in requires {
        let Value::String(package) = package else {
            return Err(format!("demo profile {id:?} contains a non-string package"));
        };
        if !valid_name(package, false) || !names.insert(package.as_str()) {
            return Err(format!(
                "demo profile {id:?} contains an invalid or duplicate package {package:?}"
            ));
        }
    }
    Ok(names)
}

fn prepare(
    mut base: Object,
    mut overlay: Object,
    selection: Option<&Selection>,
    shell_dependencies: Option<&BTreeSet<&str>>,
) -> Result<Vec<u8>, String> {
    if overlay
        .0
        .iter()
        .any(|(key, _)| !matches!(key.as_str(), "version" | "profiles"))
    {
        return Err("demo overlay can only declare named profiles".into());
    }
    let additional = take_profiles(&mut overlay)?;
    if additional.0.is_empty() {
        return Err("demo overlay contains no profiles".into());
    }
    let mut profiles = take_profiles(&mut base)?;
    for (id, profile) in additional.0 {
        if let Some(existing) = profiles.get(&id) {
            if existing != &profile {
                return Err(format!("demo overlay differs from existing profile {id:?}"));
            }
        } else {
            profiles.insert(id, profile);
        }
    }
    let mut selected = Object::default();
    for (id, profile) in profiles.0 {
        let requires = requirements(&id, &profile)?;
        if let Some(known) = shell_dependencies
            && let Some(package) = requires.difference(known).next()
        {
            return Err(format!(
                "demo profile {id:?} requires {package}, which is not a direct shell dependency"
            ));
        }
        if selection.is_none_or(|selection| {
            requires
                .iter()
                .all(|name| selection.packages.contains(*name))
        }) {
            selected.insert(id, profile);
        }
    }
    if let Some(default) = base.get("defaultProfile") {
        let Value::String(default) = default else {
            return Err("demo defaultProfile must name a profile".into());
        };
        if selected.get(default).is_none() {
            return Err(format!(
                "demo default profile {default:?} is missing from this selection"
            ));
        }
    }
    base.insert("profiles".into(), Value::Object(selected));
    let mut bytes = serde_json::to_vec_pretty(&base).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_DEMO_BYTES {
        return Err("composed demo document exceeds 256 KiB".into());
    }
    Ok(bytes)
}

pub(super) fn prepare_files(
    base: &Path,
    overlay: &Path,
    selection: Option<&Selection>,
    shell_dependencies: Option<&BTreeSet<&str>>,
) -> Result<Vec<u8>, String> {
    prepare(load(base)?, load(overlay)?, selection, shell_dependencies)
}

/// What a built partial image says about itself, for `xtask partial-image`.
#[derive(Debug, PartialEq)]
pub(crate) struct PartialDescription {
    /// The package selection the image metadata records.
    pub selection: Vec<String>,
    /// The demo profiles the image's own demo document lists.
    pub activities: Vec<String>,
    /// Each shell profile the selection leaves out, with the selected-out
    /// packages it requires, in profile and `requires` order.
    pub excluded: Vec<(String, Vec<String>)>,
    /// The image's demo document, byte for byte.
    pub demo_config: Vec<u8>,
}

const DEMO_CONFIG_PATH: &str = "/etc/kandelo/demo.json";

/// Describe a built partial image from its own bytes, so what the browser
/// and Node are told comes from the artifact rather than from what the build
/// was asked to do.
///
/// The demo document was validated against the browser's demo contract by
/// the recipe that built the image (`scripts/check-shell-image.ts` or
/// `scripts/check-image-layout.ts --require-demo-config`), so this only
/// reads it. The left-out activities are the shell's own profiles
/// (`shell_dir`'s demo documents) whose packages the selection lacks: an
/// image derived from the shell bakes its own demo document.
pub(crate) fn describe_partial_image(
    image_path: &Path,
    shell_dir: &Path,
) -> Result<PartialDescription, String> {
    let label = image_path.display();
    let (image, demo_config) = {
        let read = super::edit::load_checked(image_path).and_then(|image| {
            let demo = super::edit::read_resident_file(&image, DEMO_CONFIG_PATH, MAX_DEMO_BYTES as u64)?;
            Ok((image, demo))
        });
        runtime_core::rootfs::reset();
        read?
    };
    let bytes = image.as_slice();
    let reader = runtime_core::image_reader::ImageReader::open(&bytes)
        .map_err(|error| format!("{label}: read image metadata: {error:?}"))?;
    let metadata: serde_json::Value = match reader.metadata() {
        Some(bytes) => serde_json::from_slice(bytes)
            .map_err(|error| format!("{label}: invalid image metadata: {error}"))?,
        None => serde_json::Value::Null,
    };
    let selection = metadata
        .get("partialSelection")
        .and_then(|value| value.get("packages"))
        .and_then(serde_json::Value::as_array)
        .and_then(|packages| {
            packages
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| format!("{label} records no partial selection; it is not a partial image"))?;

    let document: Object = serde_json::from_slice(&demo_config)
        .map_err(|error| format!("{label}: {DEMO_CONFIG_PATH} is not a demo document: {error}"))?;
    if !matches!(document.get("version"), Some(Value::Number(version)) if version.as_u64() == Some(1)) {
        return Err(format!("{label}: {DEMO_CONFIG_PATH} has an unsupported version"));
    }
    let activities = match document.get("profiles") {
        None => Vec::new(),
        Some(Value::Object(profiles)) => profiles.0.iter().map(|(id, _)| id.clone()).collect(),
        Some(_) => return Err(format!("{label}: {DEMO_CONFIG_PATH} profiles must be an object")),
    };

    let shell = prepare_files(
        &shell_dir.join("source-rootfs-shell-demo.json"),
        &shell_dir.join("source-rootfs-shell-demo-profiles.json"),
        None,
        None,
    )?;
    let excluded = excluded_profiles(&shell, &selection)?;
    Ok(PartialDescription { selection, activities, excluded, demo_config })
}

/// The profiles of a composed demo document that require a package outside
/// `selection`, each with the packages it lacks.
fn excluded_profiles(
    document: &[u8],
    selection: &[String],
) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut document: Object =
        serde_json::from_slice(document).map_err(|error| error.to_string())?;
    let mut excluded = Vec::new();
    for (id, profile) in take_profiles(&mut document)?.0 {
        requirements(&id, &profile)?;
        let Value::Object(fields) = &profile else { unreachable!("checked by requirements") };
        let Some(Value::Array(requires)) = fields.get("requires") else { continue };
        let missing: Vec<String> = requires
            .iter()
            .filter_map(|package| match package {
                Value::String(package) if !selection.contains(package) => Some(package.clone()),
                _ => None,
            })
            .collect();
        if !missing.is_empty() {
            excluded.push((id, missing));
        }
    }
    Ok(excluded)
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [base, overlay, output, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let selection = match rest {
        [] => None,
        [flag, path] if flag == "--selection" => Some(Selection::load(Path::new(path))?),
        _ => return Err(USAGE.into()),
    };
    let bytes = prepare_files(
        Path::new(base),
        Path::new(overlay),
        selection.as_ref(),
        None,
    )?;
    std::fs::write(output, bytes).map_err(|error| format!("{output}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_ordered_profiles_and_filters_by_their_packages() {
        let base = r#"{"version":1,"defaultProfile":"shell","profiles":{"shell":{"requires":[],"guide":{"title":"First","summary":"Second"}}}}"#;
        let overlay = r#"{"version":1,"profiles":{"shell":{"guide":{"summary":"Second","title":"First"},"requires":[]},"less":{"requires":["less"]},"vim":{"requires":["vim"]}}}"#;
        let selection = serde_json::from_str(r#"{"schema":1,"packages":["less"]}"#).unwrap();
        let output = prepare(
            serde_json::from_str(base).unwrap(),
            serde_json::from_str(overlay).unwrap(),
            Some(&selection),
            Some(&BTreeSet::from(["less", "vim"])),
        )
        .unwrap();
        let expected = "{\n  \"version\": 1,\n  \"defaultProfile\": \"shell\",\n  \"profiles\": {\n    \"shell\": {\n      \"requires\": [],\n      \"guide\": {\n        \"title\": \"First\",\n        \"summary\": \"Second\"\n      }\n    },\n    \"less\": {\n      \"requires\": [\n        \"less\"\n      ]\n    }\n  }\n}\n";
        assert_eq!(output, expected.as_bytes());
    }

    #[test]
    fn refuses_profile_drift_and_an_unavailable_default() {
        let base = r#"{"version":1,"defaultProfile":"editor","profiles":{"editor":{"requires":["editor"]}}}"#;
        let drift = r#"{"version":1,"profiles":{"editor":{"requires":["less"]}}}"#;
        let another = r#"{"version":1,"profiles":{"shell":{}}}"#;
        let select_none = serde_json::from_str(r#"{"schema":1,"packages":[]}"#).unwrap();
        assert!(
            prepare(
                serde_json::from_str(base).unwrap(),
                serde_json::from_str(drift).unwrap(),
                None,
                None,
            )
            .unwrap_err()
            .contains("differs from existing profile")
        );
        assert!(
            prepare(
                serde_json::from_str(base).unwrap(),
                serde_json::from_str(another).unwrap(),
                Some(&select_none),
                None,
            )
            .unwrap_err()
            .contains("missing from this selection")
        );
    }

    #[test]
    fn lists_each_left_out_profile_with_the_packages_it_lacks() {
        let document = br#"{"version":1,"profiles":{"shell":{"requires":[]},"web":{"requires":["php","nginx","curl"]},"less":{"requires":["less"]},"plain":{}}}"#;
        let selection = ["curl".to_string(), "less".to_string()];
        assert_eq!(
            excluded_profiles(document, &selection).unwrap(),
            vec![("web".to_string(), vec!["php".to_string(), "nginx".to_string()])],
        );
    }

    #[test]
    fn describes_a_partial_image_from_its_own_bytes() {
        use crate::vfs_image_build::{build, lock_image_state_for_test, read_manifest};
        let _image_state = lock_image_state_for_test();
        let workspace = tempfile::tempdir().unwrap();
        let repo = workspace.path();
        let shell = repo.join("shell");
        std::fs::create_dir(&shell).unwrap();
        std::fs::write(
            shell.join("source-rootfs-shell-demo.json"),
            r#"{"version":1,"defaultProfile":"shell","profiles":{"shell":{}}}"#,
        )
        .unwrap();
        std::fs::write(
            shell.join("source-rootfs-shell-demo-profiles.json"),
            r#"{"version":1,"profiles":{"less":{"requires":["less"]},"vim":{"requires":["vim","ncurses"]}}}"#,
        )
        .unwrap();
        let demo = "{\n  \"version\": 1,\n  \"profiles\": {\"shell\": {}, \"less\": {}}\n}\n";
        std::fs::write(repo.join("demo.json"), demo).unwrap();
        let manifest = repo.join("image.kandelo-manifest");
        std::fs::write(
            &manifest,
            "/etc d 0755\n/etc/kandelo d 0755\n/etc/kandelo/demo.json f 0644 src=demo.json\n",
        )
        .unwrap();
        let entries = read_manifest(&[manifest.to_str().unwrap()]).unwrap();
        let metadata = br#"{"partialSelection":{"packages":["less","ncurses"]}}"#;
        let bytes = build(
            &entries,
            repo,
            repo,
            8 << 20,
            wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS,
            metadata,
        )
        .unwrap();
        let image = repo.join("partial.kandelo-disk");
        std::fs::write(&image, bytes).unwrap();

        assert_eq!(
            describe_partial_image(&image, &shell).unwrap(),
            PartialDescription {
                selection: vec!["less".into(), "ncurses".into()],
                activities: vec!["shell".into(), "less".into()],
                excluded: vec![("vim".into(), vec!["vim".into()])],
                demo_config: demo.as_bytes().to_vec(),
            },
        );

        let plain = build(&entries, repo, repo, 8 << 20, wasm_posix_shared::KANDELO_REFERENCE_EPOCH_MILLIS, b"{}").unwrap();
        std::fs::write(&image, plain).unwrap();
        assert!(
            describe_partial_image(&image, &shell)
                .unwrap_err()
                .contains("records no partial selection")
        );
    }

    #[test]
    fn checks_requirements_even_for_omitted_profiles() {
        let selection = serde_json::from_str(r#"{"schema":1,"packages":["less"]}"#).unwrap();
        let result = prepare(
            serde_json::from_str(
                r#"{"version":1,"defaultProfile":"shell","profiles":{"shell":{}}}"#,
            )
            .unwrap(),
            serde_json::from_str(
                r#"{"version":1,"profiles":{"unused":{"requires":["obsolete"]}}}"#,
            )
            .unwrap(),
            Some(&selection),
            Some(&BTreeSet::from(["less"])),
        );
        assert!(
            result
                .unwrap_err()
                .contains("obsolete, which is not a direct shell dependency")
        );
    }
}
