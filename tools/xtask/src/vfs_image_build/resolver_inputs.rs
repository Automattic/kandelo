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

    #[test]
    fn resolver_files_name_one_canonical_wasm32_artifact() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let file = root.join("artifact.zip");
        fs::write(&file, b"fixture").unwrap();
        let sha256 = format!("{:x}", Sha256::digest(b"fixture"));
        let identity = |path: &Path, resolver_path: &str, bytes: usize, sha256: &str| {
            ResolverFile {
                path: path.to_owned(),
                resolver_path: resolver_path.into(),
                bytes,
                sha256: sha256.into(),
            }
            .identity()
            .map(|(resolver_path, digest)| (resolver_path.to_owned(), digest))
        };
        let good = "programs/wasm32/producer/artifact.zip";
        assert_eq!(
            identity(&file, good, 7, &sha256).unwrap(),
            (good.to_owned(), Sha256::digest(b"fixture").into())
        );
        for resolver_path in [
            "programs/wasm32/../wasm64/artifact.zip",
            "programs/wasm32/producer/../artifact.zip",
            "../programs/wasm32/artifact.zip",
            "/programs/wasm32/artifact.zip",
            "programs//wasm32/artifact.zip",
            "programs\\wasm32\\artifact.zip",
            "https://example.invalid/programs/wasm32/artifact.zip",
            "kandelo-lazy:programs/wasm32/artifact.zip",
            "programs/wasm64/producer/artifact.zip",
            "programs/producer/artifact.zip",
            "programs/wasm32",
            "programs/wasm32/artifact%20one.zip",
            "programs/wasm32/artifact.zip?v=1",
            "programs/wasm32/artifact.zip#fragment",
        ] {
            assert!(
                identity(&file, resolver_path, 7, &sha256).is_err(),
                "{resolver_path}"
            );
        }
        assert!(identity(&file, good, 0, &sha256).is_err());
        assert!(identity(&file, good, rootfs_packages::MAX_ARTIFACT + 1, &sha256).is_err());
        assert!(identity(&file, good, 7, &sha256.to_uppercase()).is_err());
        assert!(identity(&file, good, 7, &sha256[1..]).is_err());
        assert!(identity(Path::new("artifact.zip"), good, 7, &sha256).is_err());
        std::os::unix::fs::symlink(&file, root.join("link.zip")).unwrap();
        assert!(identity(&root.join("link.zip"), good, 7, &sha256).is_err());
        assert!(identity(&root.join("missing.zip"), good, 7, &sha256).is_err());
    }

    #[test]
    fn handoffs_reject_unknown_fields_and_oversized_documents() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let file = root.join("artifact.zip");
        fs::write(&file, b"fixture").unwrap();
        let resolver_file = serde_json::json!({
            "path": file,
            "resolverPath": "programs/wasm32/producer/artifact.zip",
            "bytes": 7,
            "sha256": format!("{:x}", Sha256::digest(b"fixture")),
        });
        let shared = serde_json::json!({
            "schema": 1,
            "kind": "kandelo-dependency-shared-memory-outputs",
            "consumerPackage": "shell",
            "outputs": [{
                "packageName": "producer",
                "sourceSha256": "a".repeat(64),
                "archive": resolver_file,
            }],
        });
        let side = serde_json::json!({
            "schema": 1,
            "kind": "kandelo-dependency-runtime-side-modules",
            "consumerPackage": "shell",
            "modules": [{
                "packageName": "producer",
                "guestPath": "/usr/lib/libfixture.so",
                "library": resolver_file,
                "variant": resolver_file,
            }],
        });
        let handoff = root.join("handoff.json");
        let shared_memory = |document: &[u8]| {
            fs::write(&handoff, document).unwrap();
            shared_memory_entries(&handoff, "shell").map(|entries| entries.len())
        };
        let side_modules = |document: &[u8]| {
            fs::write(&handoff, document).unwrap();
            runtime_side_module_entries(&handoff, "shell").map(|entries| entries.len())
        };
        assert_eq!(
            shared_memory(&serde_json::to_vec(&shared).unwrap()).unwrap(),
            1
        );
        assert_eq!(
            side_modules(&serde_json::to_vec(&side).unwrap()).unwrap(),
            2
        );

        for pointer in ["", "/outputs/0", "/outputs/0/archive"] {
            let mut document = shared.clone();
            document.pointer_mut(pointer).unwrap()["extra"] = true.into();
            let error = shared_memory(&serde_json::to_vec(&document).unwrap()).unwrap_err();
            assert!(
                error.contains("unknown field `extra`"),
                "{pointer}: {error}"
            );
        }
        for pointer in ["", "/modules/0", "/modules/0/library", "/modules/0/variant"] {
            let mut document = side.clone();
            document.pointer_mut(pointer).unwrap()["extra"] = true.into();
            let error = side_modules(&serde_json::to_vec(&document).unwrap()).unwrap_err();
            assert!(
                error.contains("unknown field `extra`"),
                "{pointer}: {error}"
            );
        }

        // Both handoffs are bounded at 4 MiB.
        const LIMIT: usize = 4 << 20;
        let limit = format!("must contain 1 through {LIMIT} bytes");
        let mut padded = serde_json::to_vec(&shared).unwrap();
        padded.resize(LIMIT, b' ');
        assert_eq!(shared_memory(&padded).unwrap(), 1);
        padded.push(b' ');
        let error = shared_memory(&padded).unwrap_err();
        assert!(error.contains(&limit), "{error}");
        let mut padded = serde_json::to_vec(&side).unwrap();
        padded.resize(LIMIT, b' ');
        assert_eq!(side_modules(&padded).unwrap(), 2);
        padded.push(b' ');
        let error = side_modules(&padded).unwrap_err();
        assert!(error.contains(&limit), "{error}");
    }

    #[test]
    fn refuses_conflicting_shared_memory_variants_of_one_source() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let source = "b".repeat(64);
        let output = |name: &str, bytes: &[u8]| {
            let path = root.join(name);
            fs::write(&path, bytes).unwrap();
            serde_json::json!({
                "packageName": "producer",
                "sourceSha256": source,
                "archive": {
                    "path": path,
                    "resolverPath": format!("programs/wasm32/producer/{name}"),
                    "bytes": bytes.len(),
                    "sha256": format!("{:x}", Sha256::digest(bytes)),
                },
            })
        };
        let handoff = root.join("handoff.json");
        let entries = |outputs: &[serde_json::Value]| {
            fs::write(
                &handoff,
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1,
                    "kind": "kandelo-dependency-shared-memory-outputs",
                    "consumerPackage": "shell",
                    "outputs": outputs,
                }))
                .unwrap(),
            )
            .unwrap();
            shared_memory_entries(&handoff, "shell").map(|entries| entries.len())
        };
        let first = output("first.zip", b"first variant");
        // The same variant under another resolver path is one install.
        assert_eq!(
            entries(&[first.clone(), output("same.zip", b"first variant")]).unwrap(),
            1
        );
        for other in [
            output("other.zip", b"other variant"),
            output("longer.zip", b"first variant, longer"),
        ] {
            let error = entries(&[first.clone(), other]).unwrap_err();
            assert_eq!(
                error,
                format!("conflicting shared-memory variants for {source}")
            );
        }
    }

    #[test]
    fn side_modules_need_a_canonical_guest_path_and_wasm32_resolver_paths() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let library = root.join("libfixture.so");
        fs::write(&library, b"fixture").unwrap();
        let file = |resolver_path: &str| {
            serde_json::json!({
                "path": library,
                "resolverPath": resolver_path,
                "bytes": 7,
                "sha256": format!("{:x}", Sha256::digest(b"fixture")),
            })
        };
        let handoff = root.join("handoff.json");
        let entries = |package: &str, guest_path: &str, library: &str, variant: &str| {
            fs::write(
                &handoff,
                serde_json::to_vec(&serde_json::json!({
                    "schema": 1,
                    "kind": "kandelo-dependency-runtime-side-modules",
                    "consumerPackage": "shell",
                    "modules": [{
                        "packageName": package,
                        "guestPath": guest_path,
                        "library": file(library),
                        "variant": file(variant),
                    }],
                }))
                .unwrap(),
            )
            .unwrap();
            runtime_side_module_entries(&handoff, "shell").map(|entries| entries.len())
        };
        let library_path = "programs/wasm32/producer/lib/libfixture.so";
        let variant_path = "programs/wasm32/producer/lib/libfixture-shared.wasm";
        assert_eq!(
            entries(
                "producer",
                "/usr/lib/libfixture.so.1",
                library_path,
                variant_path
            )
            .unwrap(),
            2
        );
        for (package, guest_path) in [
            ("producer", "usr/lib/libfixture.so.1"),
            ("producer", "/"),
            ("producer", ""),
            ("producer", "/usr/lib/../libfixture.so.1"),
            ("producer", "/usr/lib/./libfixture.so.1"),
            ("producer", "/usr//lib/libfixture.so.1"),
            ("producer", "/usr/lib/"),
            ("producer", "/usr/lib/libfixture\\so"),
            ("producer", "/usr/lib/libfixture.so\u{7}"),
            ("producer", "/usr/lib/libfixture.so\n"),
            ("Producer", "/usr/lib/libfixture.so.1"),
        ] {
            let error = entries(package, guest_path, library_path, variant_path).unwrap_err();
            assert_eq!(
                error,
                format!("invalid runtime side module for {package}"),
                "{guest_path:?}"
            );
        }
        for (library, variant) in [
            ("programs/wasm64/producer/lib/libfixture.so", variant_path),
            (
                library_path,
                "programs/wasm64/producer/lib/libfixture-shared.wasm",
            ),
            ("lib/libfixture.so", variant_path),
            (library_path, "programs/producer/libfixture-shared.wasm"),
        ] {
            let error =
                entries("producer", "/usr/lib/libfixture.so.1", library, variant).unwrap_err();
            assert!(
                error.contains("invalid resolver file"),
                "{library} {variant}: {error}"
            );
        }
    }
}
