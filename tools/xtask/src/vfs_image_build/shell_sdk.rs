//! Derive the installed Rust SDK identity from the selected shell artifacts.

use super::{Content, Entry, archives::copy_zstd_member, artifact, compose::Selection, read_entries, rootfs_packages};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;

const USAGE: &str =
    "usage: xtask vfs-image prepare-shell-sdk <shell-manifest> [--selection <json>]";
const SCHEMA: &str = include_str!("../../../../crates/kandelo-rustc/src/sdk-components.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Schema {
    schema: u32,
    domain: String,
    required: Vec<String>,
    optional: Vec<String>,
}

#[derive(Serialize)]
struct Identity<'a> {
    components: &'a BTreeMap<String, String>,
    identity: String,
    schema: u32,
}

fn serialize(schema: &Schema, components: &BTreeMap<String, String>) -> Result<Vec<u8>, String> {
    let mut hash = Sha256::new();
    hash.update(schema.domain.as_bytes());
    hash.update([0]);
    for (name, digest) in components {
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(digest.as_bytes());
        hash.update([0]);
    }
    let mut bytes = serde_json::to_vec_pretty(&Identity {
        components,
        identity: format!("{:x}", hash.finalize()),
        schema: schema.schema,
    })
    .map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn prepare<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    selection: Option<&Selection>,
) -> Result<Option<Vec<u8>>, String> {
    let schema: Schema = serde_json::from_str(SCHEMA)
        .map_err(|error| format!("invalid Rust SDK component schema: {error}"))?;
    let mut declarations = BTreeMap::new();
    for entry in entries {
        let Some(name) = &entry.id else {
            continue;
        };
        if !(schema.required.contains(name) || schema.optional.contains(name))
            || selection.is_some_and(|selection| !selection.includes(entry))
        {
            continue;
        }
        if declarations.insert(name, entry).is_some() {
            return Err(format!(
                "{}: duplicate Rust SDK component {name}",
                entry.location
            ));
        }
    }
    // A partial image need not contain the complete SDK. Keep the identity
    // absent until every required component belongs to the selection.
    if !schema
        .required
        .iter()
        .all(|name| declarations.contains_key(name))
    {
        return Ok(None);
    }
    let mut components = BTreeMap::new();
    for (name, entry) in declarations {
        let (path, override_path) = match &entry.content {
            Content::Artifact {
                path,
                source_path,
                lazy_url: Some(_),
            } => (path.as_path(), source_path.as_deref()),
            Content::Archive(archive) => (Path::new(archive.source()), None),
            _ => {
                return Err(format!(
                    "{}: invalid Rust SDK component {name}",
                    entry.location
                ));
            }
        };
        let owner = entry.package.as_deref().ok_or_else(|| {
            format!(
                "{}: Rust SDK component {name} requires package=",
                entry.location
            )
        })?;
        let source = artifact::resolve(path, override_path, owner, |key| std::env::var_os(key))
            .map_err(|error| format!("{}: Rust SDK component {name}: {error}", entry.location))?;
        let bytes = crate::local_build::read_stable_file(
            &source,
            1,
            rootfs_packages::MAX_ARTIFACT,
            "Rust SDK component",
        )?;
        let is_zstd = matches!(&entry.content, Content::Archive(archive) if archive.is_zstd());
        let digest = component_digest(&bytes, is_zstd)
            .map_err(|error| format!("{}: Rust SDK component {name}: {error}", entry.location))?;
        components.insert(name.clone(), digest);
    }
    serialize(&schema, &components).map(Some)
}

fn component_digest(bytes: &[u8], is_zstd: bool) -> Result<String, String> {
    // A single-file wrapper changes the download, but the component identity
    // records the bytes installed at the executable's guest path.
    let mut digest = Sha256::new();
    if is_zstd {
        copy_zstd_member(bytes, &mut digest)?;
    } else {
        digest.update(bytes);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [manifest, rest @ ..] = args else {
        return Err(USAGE.into());
    };
    let selection = match rest {
        [] => None,
        [flag, path] if flag == "--selection" => Some(Selection::load(Path::new(path))?),
        _ => return Err(USAGE.into()),
    };
    if let Some(bytes) = prepare(&read_entries(manifest, None)?, selection.as_ref())? {
        io::stdout()
            .lock()
            .write_all(&bytes)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs_image_build::parse_entry;

    #[test]
    fn matches_the_identity_generated_for_the_guest_sdk() {
        let fixture = include_str!("../../../../crates/kandelo-rustc/tests/fixtures/sdk-manifest.json");
        let schema: Schema = serde_json::from_str(SCHEMA).unwrap();
        let fixture_json: serde_json::Value = serde_json::from_str(fixture).unwrap();
        let components = serde_json::from_value(fixture_json["components"].clone()).unwrap();
        assert_eq!(serialize(&schema, &components).unwrap(), fixture.as_bytes());
    }

    #[test]
    fn zstd_tool_download_uses_the_installed_bytes_for_identity() {
        let tool = b"instrumented wasm";
        let compressed = zstd::bulk::compress(tool, 9).unwrap();
        assert_eq!(
            component_digest(&compressed, true).unwrap(),
            component_digest(tool, false).unwrap(),
        );
        assert!(component_digest(b"truncated download", true).is_err());
    }

    #[test]
    fn ignores_unselected_components_and_rejects_duplicate_selected_ids() {
        let entries: Vec<_> = [
            "/usr/bin/cargo f 0755 artifact=cargo.wasm lazy_url=cargo.wasm package=cargo id=cargo",
            "/usr/bin/alias f 0755 artifact=cargo.wasm lazy_url=cargo.wasm package=cargo id=cargo",
        ]
        .map(|line| parse_entry(line, "shell".into()).unwrap().unwrap())
        .into();
        let selection = serde_json::from_str(r#"{"schema":1,"packages":["less"]}"#).unwrap();
        assert!(prepare(&entries, Some(&selection)).unwrap().is_none());
        assert!(
            prepare(&entries, None)
                .unwrap_err()
                .contains("duplicate Rust SDK component cargo")
        );
    }
}
