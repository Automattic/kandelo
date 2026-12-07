//! Resolve generated image entries from the same producer-owned handoffs
//! used by the resolver's TypeScript image clients.

use super::{Content, Entry, archives::Archive, artifact, digest, rootfs_packages, valid_name};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) struct ResolverInputs {
    pub(super) originals: Option<rootfs_packages::Handoff>,
    pub(super) shared_memory: Vec<Entry>,
}

impl ResolverInputs {
    pub(super) fn load() -> Result<Self, String> {
        let originals = std::env::var_os("WASM_POSIX_DEP_ORIGINAL_INPUTS");
        let shared_memory = std::env::var_os("WASM_POSIX_DEP_SHARED_MEMORY_OUTPUTS");
        if originals.is_none() && shared_memory.is_none() {
            return Ok(Self {
                originals: None,
                shared_memory: Vec::new(),
            });
        }
        let consumer = std::env::var("WASM_POSIX_DEP_NAME")
            .map_err(|error| format!("resolver handoffs require WASM_POSIX_DEP_NAME: {error}"))?;
        Ok(Self {
            originals: originals
                .map(|path| rootfs_packages::Handoff::read(Path::new(&path), &consumer))
                .transpose()?,
            shared_memory: shared_memory
                .map(|path| shared_memory_entries(Path::new(&path), &consumer))
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedMemoryHandoff {
    schema: u32,
    kind: String,
    consumer_package: String,
    outputs: Vec<SharedMemoryOutput>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedMemoryOutput {
    package_name: String,
    source_sha256: String,
    archive: SharedMemoryArchive,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedMemoryArchive {
    path: PathBuf,
    resolver_path: PathBuf,
    bytes: usize,
    sha256: String,
}

fn shared_memory_entries(path: &Path, consumer: &str) -> Result<Vec<Entry>, String> {
    artifact::checked_absolute(path)?;
    let bytes = crate::local_build::read_stable_file(path, 1, 4 << 20, "shared-memory handoff")?;
    let handoff: SharedMemoryHandoff = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid shared-memory handoff: {error}"))?;
    if handoff.schema != 1
        || handoff.kind != "kandelo-dependency-shared-memory-outputs"
        || handoff.consumer_package != consumer
        || handoff.outputs.len() > 4096
    {
        return Err("unsupported shared-memory handoff or wrong consumer".into());
    }
    let mut seen = BTreeMap::new();
    let mut entries = Vec::new();
    for output in handoff.outputs {
        let archive = output.archive;
        digest(&output.source_sha256)?;
        let sha256 = digest(&archive.sha256)?;
        let resolver_path = artifact::portable(&archive.resolver_path)?;
        artifact::checked_absolute(&archive.path)?;
        if !valid_name(&output.package_name, false)
            || archive.bytes == 0
            || archive.bytes > rootfs_packages::MAX_ARTIFACT
            || !resolver_path.starts_with("programs/wasm32/")
            || resolver_path.contains(['%', '?', '#'])
        {
            return Err(format!(
                "invalid shared-memory output for {}",
                output.package_name
            ));
        }
        if let Some(previous) = seen.insert(output.source_sha256.clone(), (archive.bytes, sha256)) {
            if previous != (archive.bytes, sha256) {
                return Err(format!(
                    "conflicting shared-memory variants for {}",
                    output.source_sha256
                ));
            }
            continue;
        }
        let base = format!("/usr/libexec/kandelo/memory-group/{}", output.source_sha256);
        entries.push(Entry {
            location: format!("{}: {}", path.display(), resolver_path),
            path: base.clone(),
            mode: 0,
            uid: 0,
            gid: 0,
            package: Some(output.package_name.clone()),
            requires: Vec::new(),
            replaces: Vec::new(),
            materialize: false,
            content: Content::Archive(Archive::shared_memory(
                base,
                output.package_name,
                format!("kandelo-lazy:{resolver_path}"),
                artifact::text_path(&archive.path)?.into(),
                archive.bytes,
                sha256,
            )),
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::Write;

    #[test]
    fn verifies_shared_memory_archive_against_the_resolver_handoff() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let file = root.join("variant.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&file).unwrap());
        zip.start_file("program.wasm", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"fixture program").unwrap();
        zip.finish().unwrap();
        let zip = fs::read(&file).unwrap();
        let bytes = zip.len();
        let source = format!("{:x}", Sha256::digest(b"fixture source executable"));
        let hash = format!("{:x}", Sha256::digest(&zip));
        let handoff = root.join("handoff.json");
        let output = serde_json::json!({
            "packageName": "producer",
            "sourceSha256": source,
            "archive": {
                "path": file,
                "resolverPath": "programs/wasm32/producer/variant.zip",
                "bytes": bytes,
                "sha256": hash
            }
        });
        fs::write(
            &handoff,
            serde_json::to_vec(&serde_json::json!({
                "schema": 1,
                "kind": "kandelo-dependency-shared-memory-outputs",
                "consumerPackage": "shell",
                "outputs": [output.clone(), output]
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(shared_memory_entries(&handoff, "wrong-consumer").is_err());
        let entries = shared_memory_entries(&handoff, "shell").unwrap();
        assert_eq!(entries.len(), 1);
        let archive = super::super::archives::plan(&entries, &root).unwrap();
        let paths: Vec<_> = archive[0].paths().collect();
        let path = format!("/usr/libexec/kandelo/memory-group/{source}/program.wasm");
        assert_eq!(paths, [(path.as_str(), false)]);
        let mut tampered = zip;
        tampered[0] ^= 1;
        fs::write(&file, tampered).unwrap();
        assert!(
            super::super::archives::plan(&entries, &root)
                .err()
                .unwrap()
                .contains("differs from the resolver digest")
        );
    }
}
