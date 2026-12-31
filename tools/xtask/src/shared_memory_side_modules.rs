//! Grouped variants of side modules are derived outputs of their package.
//!
//! A memory-group process loads a side module only through the translated
//! variant installed at `libexec/kandelo/memory-group/<sha256 of the ordinary
//! library>/program.wasm` (host/src/program/main.ts). The manifest loader lists
//! the side modules a package derives variants for
//! (`DepsManifest::shared_memory_side_modules`); this module produces them
//! with the SDK translator (`wasm32posix-shared-memory --side-module`) in the
//! same owned stage as the recipe's outputs, validates them, and hands a
//! program's to image builders beside its grouped executables.
//!
//! - A program's variant is the derived ZIP output the loader declared (one
//!   `program.wasm`, the same shape as a `shared_memory_from` output), so the
//!   resolver receipts and mirrors it, and the image installs it as a lazy
//!   archive at the content address.
//! - A library's variant is the declared output the loader derives beside
//!   it (`lib/libfoo.so` -> `lib/libfoo-shared.wasm`,
//!   `pkg_manifest::library_side_module_variant_path`), validated on fresh
//!   outputs, cache admission and receipt validation. A consumer that
//!   installs the library installs it at the content address.
//!
//! WHY a module of its own: `shared_memory_outputs.rs` is a cache-key input of
//! every package with a grouped executable, and side-module variants concern
//! only the packages that have side modules.
use super::*;
use std::io::{Cursor, Read, Write};

const MAX_SIDE_MODULE_BYTES: u64 = 512 * 1024 * 1024;

pub(super) fn enabled(target: &DepsManifest) -> bool {
    !target.shared_memory_side_modules.is_empty()
}

/// The translator, its helpers and this derivation key every package that
/// derives side-module variants. The derived list itself is keyed here too,
/// because it follows from manifest fields and the `[shared_memory]` opt-out.
pub(super) fn input_digests(target: &DepsManifest) -> Result<Vec<BuildInputDigest>, String> {
    if !enabled(target) {
        return Ok(Vec::new());
    }
    static INPUTS: RootDigestCache = OnceLock::new();
    let mut digests = root_scoped_build_input_digests(&INPUTS, &crate::repo_root(), |root| {
        let mut paths =
            crate::cargo_closure::cargo_closure_paths(root, "shared-memory-instrument")?;
        paths.extend(fork_instrument_tool_input_paths(root)?);
        paths.extend(
            [
                "sdk/bin/wasm32posix-shared-memory",
                "scripts/build-shared-memory-helpers.sh",
                "tools/xtask/src/shared_memory_side_modules.rs",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        paths.sort();
        paths.dedup();
        global_package_build_input_digests_for(
            root,
            &paths.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })?;
    let mut list = Sha256::new();
    for artifact in &target.shared_memory_side_modules {
        list.update((artifact.len() as u64).to_le_bytes());
        list.update(artifact.as_bytes());
    }
    digests.push(BuildInputDigest {
        label: "shared-memory-side-modules".into(),
        digest: list.finalize().into(),
    });
    Ok(digests)
}

fn translate(source: &Path, destination: &Path) -> Result<(), String> {
    let status = std::process::Command::new(
        crate::repo_root().join("sdk/bin/wasm32posix-shared-memory"),
    )
    .arg("--side-module")
    .arg(source)
    .arg("-o")
    .arg(destination)
    .stdout(Stdio::null())
    .status()
    .map_err(|error| format!("run SDK side-module transform: {error}"))?;
    if !status.success() {
        return Err(format!(
            "SDK side-module transform failed for {} ({status})",
            source.display()
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The derived output a program package declares for `artifact`.
fn program_output<'a>(
    target: &'a DepsManifest,
    artifact: &str,
) -> Result<&'a crate::pkg_manifest::ProgramOutput, String> {
    target
        .program_outputs
        .iter()
        .find(|output| output.shared_memory_side_module_from.as_deref() == Some(artifact))
        .ok_or_else(|| format!("{}: no derived output for side module {artifact}", target.spec()))
}

/// Derive every variant in the owned stage `root`, then validate it.
pub(super) fn finalize(
    target: &DepsManifest,
    root: &Path,
    arch: TargetArch,
    allow_missing_sources: bool,
) -> Result<(), String> {
    if !enabled(target) {
        return Ok(());
    }
    if arch != TargetArch::Wasm32 {
        return Err("grouped side-module variants require wasm32".into());
    }
    for artifact in &target.shared_memory_side_modules {
        if !path_entry_exists(&root.join(artifact))? {
            if allow_missing_sources {
                continue;
            }
            return Err(format!("{}: side module {artifact} was not produced", target.spec()));
        }
        let source_path =
            validate_declared_artifact(target, root, artifact, "side module", "not produced", true)?;
        // The variant names the digest of the exact bytes dlopen reads, and
        // the SDK translator stamps the ABI contract onto its input before
        // translating. Stamp the installed module the same way first
        // (idempotent; a contract from another ABI is refused), so the
        // installed bytes are the ones the variant names.
        let digest = crate::local_abi_identity::local_abi_contract_digest(
            &crate::repo_root(),
            wasm_posix_shared::ABI_VERSION,
        )?;
        //
        // A local installation (`allow_missing_sources`) publishes each
        // generation member read-only and immutable before this runs, so it
        // must never be rewritten here: that path requires a module the
        // recipe stamped before installing it.
        if allow_missing_sources {
            let bytes = std::fs::read(&source_path)
                .map_err(|error| format!("read side module {artifact}: {error}"))?;
            let stamped = crate::build_stamp::read_named_section(
                &bytes,
                crate::build_stamp::ABI_CONTRACT_SECTION,
            )?;
            if stamped != Some(digest) {
                return Err(format!(
                    "{}: side module {artifact} must carry the current ABI contract before local \
                     installation (run `cargo xtask stamp-abi-contract` on it first); an installed \
                     generation member is immutable",
                    target.spec()
                ));
            }
        } else {
            crate::stamp_abi_contract::stamp_one(&source_path, &digest)?;
        }
        let source = std::fs::read(&source_path)
            .map_err(|error| format!("read side module {artifact}: {error}"))?;
        let destination = match target.kind {
            ManifestKind::Program => root.join(&program_output(target, artifact)?.wasm),
            _ => root.join(crate::pkg_manifest::library_side_module_variant_path(artifact)),
        };
        if !path_entry_exists(&destination)? {
            ensure_generation_member_parent(root, &destination)?;
            let staging = root.join(format!(
                ".shared-memory-side-{}-{}",
                sha256_hex(artifact.as_bytes()),
                std::process::id()
            ));
            std::fs::create_dir(&staging)
                .map_err(|error| format!("create side-module stage: {error}"))?;
            let result = (|| {
                let program = staging.join("program.wasm");
                translate(&source_path, &program)?;
                let staged = match target.kind {
                    ManifestKind::Program => {
                        let bytes = std::fs::read(&program)
                            .map_err(|error| format!("read transformed side module: {error}"))?;
                        let archive_path = staging.join("output.zip");
                        let file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&archive_path)
                            .map_err(|error| format!("create side-module archive: {error}"))?;
                        let mut archive = zip::ZipWriter::new(file);
                        let options = zip::write::SimpleFileOptions::default()
                            .compression_method(zip::CompressionMethod::Deflated)
                            .last_modified_time(zip::DateTime::default())
                            .unix_permissions(0o755);
                        archive
                            .start_file("program.wasm", options)
                            .map_err(|error| error.to_string())?;
                        archive.write_all(&bytes).map_err(|error| error.to_string())?;
                        archive.finish().map_err(|error| error.to_string())?;
                        archive_path
                    }
                    _ => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                                .map_err(|error| error.to_string())?;
                        }
                        program
                    }
                };
                // Publish complete bytes once; a concurrent collector deriving
                // the same member must produce the same bytes.
                match std::fs::hard_link(&staged, &destination) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let existing = std::fs::read(&destination).map_err(|error| error.to_string())?;
                        let staged = std::fs::read(&staged).map_err(|error| error.to_string())?;
                        if existing != staged {
                            return Err("concurrent side-module variant differs".into());
                        }
                        Ok(())
                    }
                    Err(error) => Err(format!("publish side-module variant: {error}")),
                }
            })();
            let cleanup = std::fs::remove_dir_all(&staging).map_err(|error| error.to_string());
            result?;
            cleanup?;
        }
        validate_variant(target, artifact, &source, &destination)?;
    }
    Ok(())
}

/// Validate a program's derived output on fresh outputs, cache admission and
/// receipt validation. A ZIP filename alone never establishes a variant.
pub(super) fn validate(
    target: &DepsManifest,
    output: &crate::pkg_manifest::ProgramOutput,
    root: &Path,
) -> Result<(), String> {
    let Some(artifact) = &output.shared_memory_side_module_from else {
        return Ok(());
    };
    let source_path =
        validate_declared_artifact(target, root, artifact, "side module", "missing", true)?;
    let (source, _) =
        fork_instrument::artifact_io::MappedArtifact::read(&source_path, MAX_SIDE_MODULE_BYTES)
            .map_err(|error| format!("read side module: {error}"))?;
    let archive_path = validate_declared_artifact(
        target,
        root,
        &output.wasm,
        "side-module variant archive",
        "missing",
        true,
    )?;
    validate_variant(target, artifact, source.bytes(), &archive_path)
}

/// Validate every library side module's declared variant (fresh outputs,
/// cache admission and receipt validation): a regular file at the derived
/// path whose layout names the SHA-256 of the library beside it.
pub(super) fn validate_library(target: &DepsManifest, root: &Path) -> Result<(), String> {
    if target.kind != ManifestKind::Library {
        return Ok(());
    }
    for artifact in &target.shared_memory_side_modules {
        let source_path =
            validate_declared_artifact(target, root, artifact, "side module", "missing", true)?;
        let (source, _) =
            fork_instrument::artifact_io::MappedArtifact::read(&source_path, MAX_SIDE_MODULE_BYTES)
                .map_err(|error| format!("read side module: {error}"))?;
        let variant_path = validate_declared_artifact(
            target,
            root,
            &crate::pkg_manifest::library_side_module_variant_path(artifact),
            SIDE_MODULE_VARIANT_LABEL,
            "missing",
            true,
        )?;
        validate_variant(target, artifact, source.bytes(), &variant_path)?;
    }
    Ok(())
}

fn validate_variant(
    target: &DepsManifest,
    artifact: &str,
    source: &[u8],
    variant_path: &Path,
) -> Result<(), String> {
    let (variant_bytes, _) =
        fork_instrument::artifact_io::MappedArtifact::read(variant_path, MAX_SIDE_MODULE_BYTES)
            .map_err(|error| format!("read side-module variant: {error}"))?;
    let program = if target.kind == ManifestKind::Program {
        let mut archive = zip::ZipArchive::new(Cursor::new(variant_bytes.bytes()))
            .map_err(|error| error.to_string())?;
        if archive.len() != 1 {
            return Err(format!("{artifact}: variant archive must contain one program.wasm"));
        }
        let mut entry = archive.by_index(0).map_err(|error| error.to_string())?;
        if entry.name() != "program.wasm"
            || !entry.is_file()
            || entry.is_symlink()
            || entry.size() > MAX_SIDE_MODULE_BYTES
            || entry.unix_mode().is_none_or(|mode| mode & 0o7111 != 0o111)
        {
            return Err(format!("{artifact}: invalid variant archive member"));
        }
        let mut program = Vec::new();
        entry.read_to_end(&mut program).map_err(|error| error.to_string())?;
        program
    } else {
        variant_bytes.bytes().to_vec()
    };
    wasmparser::Validator::new_with_features(wasmparser::WasmFeatures::all())
        .validate_all(&program)
        .map_err(|error| format!("{artifact}: invalid side-module variant: {error}"))?;
    let layout = wasm_artifact::grouped_memory::read_layout(&program)
        .map_err(|error| format!("{artifact}: invalid side-module variant: {error}"))?;
    let source_digest: [u8; 32] = Sha256::digest(source).into();
    if layout.source_sha256 != source_digest {
        return Err(format!("{artifact}: side-module variant source identity differs"));
    }
    Ok(())
}

/// Add the side-module variants of `target`'s dependency closure to the
/// resolver's shared-memory handoff (`shared_memory_outputs::dependency_inputs`),
/// in the same record shape, so an image builder installs each at its
/// content address. Returns the path of the handoff to export.
pub(super) fn extend_dependency_inputs(
    existing: Option<PathBuf>,
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
    work: &Path,
) -> Result<Option<PathBuf>, String> {
    fn collect(
        target: &DepsManifest,
        registry: &Registry,
        arch: TargetArch,
        visited: &mut BTreeSet<(String, TargetArch)>,
        producers: &mut Vec<(DepsManifest, TargetArch)>,
    ) -> Result<(), String> {
        for dependency in &target.depends_on {
            let manifest = registry.load(&dependency.name)?;
            let arch = dependency_target_arch(target, &manifest, arch)?;
            if !visited.insert((manifest.name.clone(), arch)) {
                continue;
            }
            collect(&manifest, registry, arch, visited, producers)?;
            if manifest.kind == ManifestKind::Program && enabled(&manifest) {
                producers.push((manifest, arch));
            }
        }
        Ok(())
    }
    let mut producers = Vec::new();
    collect(target, registry, arch, &mut BTreeSet::new(), &mut producers)?;
    let mut added = Vec::new();
    for (manifest, dep_arch) in producers {
        let key = manifest_cache_key_sha_for_policy(&manifest, registry, dep_arch, abi, policy)?;
        let root = canonical_path(cache, &manifest, dep_arch, abi, &hex_to_32(&key)?);
        validate_cache_entry(&manifest, &root, dep_arch, abi, &key)?;
        let members = canonical_program_members(&manifest, &root, dep_arch, &key)?;
        for artifact in &manifest.shared_memory_side_modules {
            let output = program_output(&manifest, artifact)?;
            let original = members
                .iter()
                .find(|member| member.source_artifact == *artifact)
                .ok_or("missing side-module receipt")?;
            let variant = members
                .iter()
                .find(|member| member.source_artifact == output.wasm)
                .ok_or("missing side-module variant receipt")?;
            added.push(serde_json::json!({"packageName":manifest.name,"sourceSha256":original.sha256,
                "archive":{"path":root.join(&output.wasm),"resolverPath":variant.mirror_path,"bytes":variant.size,"sha256":variant.sha256}}));
        }
    }
    if added.is_empty() {
        return Ok(existing);
    }
    let mut outputs = match &existing {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
            let value: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            value["outputs"].as_array().cloned().ok_or("invalid shared-memory handoff")?
        }
        None => Vec::new(),
    };
    outputs.extend(added);
    if outputs.len() > 4096 {
        return Err("too many shared-memory dependency outputs".into());
    }
    let bytes = serde_json::to_vec(
        &serde_json::json!({"schema":1,"kind":"kandelo-dependency-shared-memory-outputs",
        "consumerPackage":target.name,"outputs":outputs}),
    )
    .map_err(|error| error.to_string())?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("shared-memory dependency output metadata exceeds 4 MiB".into());
    }
    let path = work.join("dependency-shared-memory-outputs-with-side-modules.json");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.write_all(&bytes).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o444))
            .map_err(|error| error.to_string())?;
    }
    Ok(Some(path))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use wasm_posix_shared::program_extensions::{
        memory_group_cow_v1 as cow, memory_group_growth_v1 as growth, memory_group_v3 as g,
    };

    fn library_manifest() -> DepsManifest {
        DepsManifest::parse(
            r#"
kind = "library"
name = "plugin"
version = "1.0"
depends_on = []

[source]
url = "https://example.test/plugin-1.0.tar.gz"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"

[license]
spdx = "TestLicense"

[outputs]
libs = ["lib/libplugin.so"]
"#,
            PathBuf::from("/x"),
        )
        .unwrap()
    }

    /// The smallest module `read_layout` admits, naming `source` as its
    /// ordinary library.
    pub(in crate::build_deps) fn variant_naming(source: &[u8]) -> Vec<u8> {
        let declaration = serde_json::json!({
            "version": g::VERSION, "layout": g::LAYOUT, "threadAttach": 2,
            "cooperativeStop": 3, "executionBarrier": 2, "orderedWaitQueue": 2,
            "kernelGrowth": growth::VERSION, "kernelCopyOnWrite": cow::VERSION, "initialPages": 1, "maximumPages": 16,
            "accessProfile": "outlined", "sourceSha256": sha256_hex(source),
            "helpersSha256": "0".repeat(64),
        })
        .to_string()
        .replace('"', "\\\"");
        wat::parse_str(format!(
            r#"(module
                (import "{}" "{}" (memory 1 65536 shared))
                (import "{}" "{}" (func))
                (import "{}" "{}" (func (param i32) (result i32)))
                (@custom "{}" "{declaration}"))"#,
            g::MODULE,
            g::IMPORT,
            growth::MODULE,
            growth::IMPORT,
            cow::MODULE,
            cow::IMPORT,
            g::SECTION
        ))
        .unwrap()
    }

    #[test]
    fn library_variants_are_declared_outputs_validated_against_their_library() {
        let manifest = library_manifest();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let library = wat::parse_str("(module)").unwrap();
        std::fs::write(root.join("lib/libplugin.so"), &library).unwrap();
        let variant = root.join("lib/libplugin-shared.wasm");

        let missing = validate_library(&manifest, root).unwrap_err();
        assert!(missing.contains("side-module variant") && missing.contains("missing"), "{missing}");

        std::fs::write(&variant, variant_naming(&library)).unwrap();
        validate_library(&manifest, root).unwrap();

        // A variant of another library (a stale or planted file) is refused.
        std::fs::write(&variant, variant_naming(b"another library")).unwrap();
        let stale = validate_library(&manifest, root).unwrap_err();
        assert!(stale.contains("source identity differs"), "{stale}");

        // The variant is never taken through a link.
        std::fs::remove_file(&variant).unwrap();
        std::fs::write(root.join("elsewhere.wasm"), variant_naming(&library)).unwrap();
        std::os::unix::fs::symlink("../elsewhere.wasm", &variant).unwrap();
        let linked = validate_library(&manifest, root).unwrap_err();
        assert!(linked.contains("must not be a symlink"), "{linked}");
    }

    #[test]
    fn local_installation_refuses_an_unstamped_side_module_rather_than_rewrite_it() {
        let manifest = library_manifest();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let module = root.join("lib/libplugin.so");
        let library = wat::parse_str("(module)").unwrap();
        std::fs::write(&module, &library).unwrap();
        let mut permissions = std::fs::metadata(&module).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&module, permissions).unwrap();
        let error = finalize(&manifest, root, TargetArch::Wasm32, true).unwrap_err();
        assert!(error.contains("must carry the current ABI contract"), "{error}");
        assert_eq!(std::fs::read(&module).unwrap(), library, "the immutable member was rewritten");
    }
}
