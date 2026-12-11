//! Resolve generated image entries from the same producer-owned handoffs
//! used by the resolver's TypeScript image clients.

use super::{
    Content, Entry, archives::Archive, artifact, canonical_path, digest, rootfs_packages,
    valid_name,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct ResolverInputs {
    pub(super) originals: Option<rootfs_packages::Handoff>,
    pub(super) shared_memory: Vec<Entry>,
    pub(super) runtime_side_modules: Vec<Entry>,
}

impl ResolverInputs {
    pub(super) fn load() -> Result<Self, String> {
        let originals = std::env::var_os("WASM_POSIX_DEP_ORIGINAL_INPUTS");
        let shared_memory = std::env::var_os("WASM_POSIX_DEP_SHARED_MEMORY_OUTPUTS");
        let runtime_side_modules = std::env::var_os("WASM_POSIX_DEP_RUNTIME_SIDE_MODULES");
        if originals.is_none() && shared_memory.is_none() && runtime_side_modules.is_none() {
            return Ok(Self::default());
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
            runtime_side_modules: runtime_side_modules
                .map(|path| runtime_side_module_entries(Path::new(&path), &consumer))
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
    archive: ResolverFile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolverFile {
    path: PathBuf,
    resolver_path: PathBuf,
    bytes: usize,
    sha256: String,
}

impl ResolverFile {
    fn identity(&self) -> Result<(&str, [u8; 32]), String> {
        let sha256 = digest(&self.sha256)?;
        let resolver_path = artifact::portable(&self.resolver_path)?;
        artifact::checked_absolute(&self.path)?;
        if self.bytes == 0
            || self.bytes > rootfs_packages::MAX_ARTIFACT
            || !resolver_path.starts_with("programs/wasm32/")
            || resolver_path.contains(['%', '?', '#'])
        {
            return Err(format!("invalid resolver file for {}", self.path.display()));
        }
        Ok((resolver_path, sha256))
    }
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
        let (resolver_path, sha256) = archive.identity()?;
        if !valid_name(&output.package_name, false) {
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
            group: None,
            package: Some(output.package_name.clone()),
            id: None,
            requires: Vec::new(),
            replaces: Vec::new(),
            materialize: false,
            inheritance: None,
            chmod: false,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuntimeSideModuleHandoff {
    schema: u32,
    kind: String,
    consumer_package: String,
    modules: Vec<RuntimeSideModule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuntimeSideModule {
    package_name: String,
    guest_path: String,
    library: ResolverFile,
    variant: ResolverFile,
}

fn runtime_side_module_entries(path: &Path, consumer: &str) -> Result<Vec<Entry>, String> {
    artifact::checked_absolute(path)?;
    let bytes =
        crate::local_build::read_stable_file(path, 1, 4 << 20, "runtime side-module handoff")?;
    let handoff: RuntimeSideModuleHandoff = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid runtime side-module handoff: {error}"))?;
    if handoff.schema != 1
        || handoff.kind != "kandelo-dependency-runtime-side-modules"
        || handoff.consumer_package != consumer
        || handoff.modules.len() > 4096
    {
        return Err("unsupported runtime side-module handoff or wrong consumer".into());
    }
    let mut seen = BTreeMap::new();
    let mut entries = Vec::new();
    for module in handoff.modules {
        let (library_path, library_digest) = module.library.identity()?;
        let (variant_path, variant_digest) = module.variant.identity()?;
        if !valid_name(&module.package_name, false)
            || !canonical_path(&module.guest_path)
            || module.guest_path == "/"
            || module.guest_path.chars().any(char::is_control)
        {
            return Err(format!(
                "invalid runtime side module for {}",
                module.package_name
            ));
        }
        if let Some(previous) = seen.insert(module.guest_path.clone(), library_digest) {
            if previous != library_digest {
                return Err(format!(
                    "conflicting runtime side modules at {}",
                    module.guest_path
                ));
            }
            continue;
        }
        let variant_guest_path = format!(
            "/usr/libexec/kandelo/memory-group/{}/program.wasm",
            module.library.sha256
        );
        for (guest_path, file, resolver_path, digest) in [
            (
                module.guest_path,
                &module.library,
                library_path,
                library_digest,
            ),
            (
                variant_guest_path,
                &module.variant,
                variant_path,
                variant_digest,
            ),
        ] {
            let bytes = crate::local_build::read_stable_file(
                &file.path,
                file.bytes,
                file.bytes,
                "runtime side-module file",
            )?;
            if <[u8; 32]>::from(Sha256::digest(&bytes)) != digest {
                return Err(format!(
                    "runtime side-module file changed: {}",
                    file.path.display()
                ));
            }
            entries.push(Entry {
                location: format!("{}: {resolver_path}", path.display()),
                path: guest_path,
                mode: 0o755,
                uid: 0,
                gid: 0,
                group: None,
                package: Some(module.package_name.clone()),
                id: None,
                requires: Vec::new(),
                replaces: Vec::new(),
                materialize: false,
                inheritance: None,
                chmod: false,
                content: Content::Lazy {
                    url: format!("kandelo-lazy:{resolver_path}"),
                    size: file.bytes as u64,
                    digest: Some(digest),
                },
            });
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn installs_verified_runtime_side_modules_at_both_addresses() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let library = b"fixture side module";
        let variant = b"fixture grouped side module";
        let library_sha = format!("{:x}", Sha256::digest(library));
        let variant_sha = format!("{:x}", Sha256::digest(variant));
        let library_resolver = "programs/wasm32/producer/lib/libtest.so";
        let variant_resolver = "programs/wasm32/producer/lib/libtest-shared.wasm";
        let library_path = root.join("libtest.so");
        let variant_path = root.join("libtest-shared.wasm");
        fs::write(&library_path, library).unwrap();
        fs::write(&variant_path, variant).unwrap();
        let handoff = root.join("handoff.json");
        let record = serde_json::json!({
            "packageName": "producer",
            "guestPath": "/usr/lib/libtest.so.1",
            "library": {
                "path": library_path,
                "resolverPath": library_resolver,
                "bytes": library.len(),
                "sha256": library_sha
            },
            "variant": {
                "path": variant_path,
                "resolverPath": variant_resolver,
                "bytes": variant.len(),
                "sha256": variant_sha
            }
        });
        let write_handoff = |modules| {
            fs::write(
                &handoff,
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1,
                    "kind": "kandelo-dependency-runtime-side-modules",
                    "consumerPackage": "shell",
                    "modules": modules,
                }))
                .unwrap(),
            )
            .unwrap();
        };
        write_handoff([record.clone(), record.clone()]);
        assert!(runtime_side_module_entries(&handoff, "wrong-consumer").is_err());
        let entries = runtime_side_module_entries(&handoff, "shell").unwrap();
        assert_eq!(entries.len(), 2);
        let variant_guest = format!("/usr/libexec/kandelo/memory-group/{library_sha}/program.wasm");
        for (entry, path, resolver_path, bytes, sha256) in [
            (
                &entries[0],
                "/usr/lib/libtest.so.1",
                library_resolver,
                library.len(),
                &library_sha,
            ),
            (
                &entries[1],
                variant_guest.as_str(),
                variant_resolver,
                variant.len(),
                &variant_sha,
            ),
        ] {
            assert_eq!(entry.path, path);
            assert_eq!((entry.mode, entry.uid, entry.gid), (0o755, 0, 0));
            let Content::Lazy {
                url,
                size,
                digest: Some(digest),
            } = &entry.content
            else {
                panic!("expected a lazy file with a digest");
            };
            assert_eq!(url, &format!("kandelo-lazy:{resolver_path}"));
            assert_eq!(*size, bytes as u64);
            assert_eq!(digest, &super::digest(sha256).unwrap());
        }
        let mut invalid = record.clone();
        invalid["library"]["sha256"] = serde_json::json!(variant_sha);
        write_handoff([record.clone(), invalid]);
        assert!(
            runtime_side_module_entries(&handoff, "shell")
                .err()
                .unwrap()
                .contains("conflicting runtime side modules at /usr/lib/libtest.so.1")
        );
        fs::write(&variant_path, vec![0; variant.len()]).unwrap();
        write_handoff([record.clone(), record]);
        assert!(
            runtime_side_module_entries(&handoff, "shell")
                .err()
                .unwrap()
                .contains("runtime side-module file changed")
        );
    }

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
