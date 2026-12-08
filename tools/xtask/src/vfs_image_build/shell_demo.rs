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
