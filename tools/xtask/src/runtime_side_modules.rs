//! Library side modules that programs load at run time.
//!
//! A program that `dlopen`s a library by name (SDL opens `libudev.so.1`)
//! needs that library's side module in the image it runs from, and a
//! memory-group process needs its grouped variant at the content address
//! too. Nothing about a program's own outputs names the library, so the
//! package that does the loading says so: `runtime_libraries` lists the
//! libraries (each also a `depends_on` entry), and each such library names
//! the installed path of its side modules in `[[side_modules]]`.
//!
//! The resolver hands an image recipe every such side module reachable from
//! it: when a package in the image's dependency closure lists a library in
//! `runtime_libraries`, each of that library's `[[side_modules]]` is one
//! record, with the library file and its grouped variant
//! (`lib/libfoo-shared.wasm`, shared_memory_side_modules.rs) from the
//! library's validated cache entry. The handoff is
//! `WASM_POSIX_DEP_RUNTIME_SIDE_MODULES`, a readonly JSON file in the
//! recipe's private work directory; the shell composer installs each record
//! (images/vfs/scripts/runtime-side-modules.ts).
//!
//! WHY the closure and not the image's own program list: the package that
//! loads the library is often a static library linked into the program
//! (sdl2 into ffplay), so only the closure says which programs carry the
//! loader. A partial image's closure holds only its selected programs, so it
//! installs only what they load.
use super::*;
use crate::pkg_manifest::library_side_module_variant_path;
use std::io::Write;

const MAX_SIDE_MODULE_BYTES: u64 = 512 * 1024 * 1024;

/// The libraries `target`'s dependency closure loads at run time, each with
/// the arch it is resolved for, in a stable order.
pub(super) fn closure_runtime_libraries(
    target: &DepsManifest,
    registry: &Registry,
    arch: TargetArch,
) -> Result<Vec<(DepsManifest, TargetArch)>, String> {
    fn walk(
        manifest: &DepsManifest,
        registry: &Registry,
        arch: TargetArch,
        visited: &mut BTreeSet<(String, TargetArch)>,
        libraries: &mut BTreeMap<(String, TargetArch), DepsManifest>,
    ) -> Result<(), String> {
        for library in &manifest.runtime_libraries {
            let loaded = registry.load(&library.name)?;
            if loaded.version != library.version {
                return Err(format!(
                    "{}: runtime_libraries names {}@{}, the registry has {}",
                    manifest.name, library.name, library.version, loaded.version
                ));
            }
            if loaded.kind != ManifestKind::Library || loaded.side_modules.is_empty() {
                return Err(format!(
                    "{}: runtime_libraries names {}, which declares no [[side_modules]]",
                    manifest.name, library.name
                ));
            }
            let library_arch = dependency_target_arch(manifest, &loaded, arch)?;
            libraries.entry((loaded.name.clone(), library_arch)).or_insert(loaded);
        }
        for dependency in &manifest.depends_on {
            let loaded = registry.load(&dependency.name)?;
            let dependency_arch = dependency_target_arch(manifest, &loaded, arch)?;
            if visited.insert((loaded.name.clone(), dependency_arch)) {
                walk(&loaded, registry, dependency_arch, visited, libraries)?;
            }
        }
        Ok(())
    }
    let mut libraries = BTreeMap::new();
    walk(target, registry, arch, &mut BTreeSet::new(), &mut libraries)?;
    Ok(libraries.into_iter().map(|((_, arch), manifest)| (manifest, arch)).collect())
}

/// One handoff record per `[[side_modules]]` entry of `library`, read from
/// its cache entry at `root`. The variant must name the library's digest
/// (`shared_memory_side_modules::validate_library`).
pub(super) fn records(library: &DepsManifest, root: &Path) -> Result<Vec<serde_json::Value>, String> {
    shared_memory_side_modules::validate_library(library, root)?;
    let mut records = Vec::new();
    for side_module in &library.side_modules {
        let file = |artifact: &str| -> Result<serde_json::Value, String> {
            let path = root.join(artifact);
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|error| format!("{}: {artifact}: {error}", library.name))?;
            if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SIDE_MODULE_BYTES {
                return Err(format!("{}: {artifact} must be a regular, nonempty file", library.name));
            }
            let bytes = std::fs::read(&path).map_err(|error| format!("{}: {artifact}: {error}", library.name))?;
            let sha256: String = Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect();
            Ok(serde_json::json!({"path": path, "bytes": bytes.len(), "sha256": sha256}))
        };
        records.push(serde_json::json!({
            "packageName": library.name,
            "guestPath": side_module.guest_path,
            "library": file(&side_module.artifact)?,
            "variant": file(&library_side_module_variant_path(&side_module.artifact))?,
        }));
    }
    Ok(records)
}

/// Write the handoff for `target`, or `None` when its closure loads no
/// library at run time.
pub(super) fn dependency_inputs(
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
    work: &Path,
) -> Result<Option<PathBuf>, String> {
    let mut modules = Vec::new();
    for (library, library_arch) in closure_runtime_libraries(target, registry, arch)? {
        let key = manifest_cache_key_sha_for_policy(&library, registry, library_arch, abi, policy)?;
        let root = canonical_path(cache, &library, library_arch, abi, &hex_to_32(&key)?);
        validate_cache_entry(&library, &root, library_arch, abi, &key)?;
        modules.extend(records(&library, &root)?);
    }
    if modules.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "kind": "kandelo-dependency-runtime-side-modules",
        "consumerPackage": target.name, "modules": modules,
    }))
    .map_err(|error| error.to_string())?;
    let path = work.join("dependency-runtime-side-modules.json");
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

/// The run-time declarations key the declaring package: an image's bytes
/// follow from them. Hashed only when present, so other packages keep
/// their identity.
pub(super) fn hash_declarations(target: &DepsManifest, h: &mut Sha256) {
    if !target.runtime_libraries.is_empty() {
        h.update(b"kandelo-runtime-libraries-v1\n");
        for library in &target.runtime_libraries {
            h.update(format!("{}@{}\n", library.name, library.version).as_bytes());
        }
    }
    if !target.side_modules.is_empty() {
        h.update(b"kandelo-side-modules-v1\n");
        for side_module in &target.side_modules {
            for field in [&side_module.artifact, &side_module.guest_path] {
                h.update((field.len() as u64).to_le_bytes());
                h.update(field.as_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_package(root: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("package.toml"), text).unwrap();
    }

    fn manifest(kind: &str, name: &str, depends: &[&str], runtime: &[&str], tail: &str) -> String {
        let quoted = |items: &[&str]| items.iter().map(|item| format!("{item:?}")).collect::<Vec<_>>().join(", ");
        format!(
            "kind = {kind:?}\nname = {name:?}\nversion = \"1.0\"\ndepends_on = [{}]\nruntime_libraries = [{}]\n\n\
             [source]\nurl = \"https://example.test/{name}.tar.gz\"\nsha256 = \"{}\"\n\n[license]\nspdx = \"MIT\"\n\n{tail}",
            quoted(depends), quoted(runtime), "0".repeat(64))
    }

    const UDEV_OUTPUTS: &str = "[outputs]\nlibs = [\"lib/libudev.a\", \"lib/libudev.so\"]\n\n\
        [[side_modules]]\nartifact = \"lib/libudev.so\"\nguest_path = \"/usr/lib/libudev.so.1\"\n";
    const PROGRAM_OUTPUTS: &str = "[[outputs]]\nname = \"ffplay\"\nwasm = \"ffplay.wasm\"\n";

    /// A program reaches a run-time library through a static library it
    /// links; a program that links the same library statically does not.
    #[test]
    fn the_closure_installs_what_its_packages_load_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_package(root, "udev", &manifest("library", "udev", &[], &[], UDEV_OUTPUTS));
        write_package(root, "sdl", &manifest("library", "sdl", &["udev@1.0"], &["udev@1.0"], "[outputs]\nlibs = [\"lib/libSDL2.a\"]\n"));
        write_package(root, "input", &manifest("library", "input", &["udev@1.0"], &[], "[outputs]\nlibs = [\"lib/libinput.a\"]\n"));
        write_package(root, "player", &manifest("program", "player", &["sdl@1.0"], &[], PROGRAM_OUTPUTS));
        write_package(root, "compositor", &manifest("program", "compositor", &["input@1.0"], &[], PROGRAM_OUTPUTS));
        let registry = Registry { roots: vec![root.to_path_buf()] };
        let names = |image: &str| {
            let target = registry.load(image).unwrap();
            closure_runtime_libraries(&target, &registry, TargetArch::Wasm32).unwrap()
                .into_iter().map(|(library, _)| library.name).collect::<Vec<_>>()
        };
        write_package(root, "image-a", &manifest("program", "image-a", &["player@1.0", "compositor@1.0"], &[], PROGRAM_OUTPUTS));
        write_package(root, "image-b", &manifest("program", "image-b", &["compositor@1.0"], &[], PROGRAM_OUTPUTS));
        assert_eq!(names("image-a"), ["udev"]);
        assert!(names("image-b").is_empty(), "a static link is not a run-time load");

        // A library without [[side_modules]] cannot be a run-time library.
        write_package(root, "udev", &manifest("library", "udev", &[], &[], "[outputs]\nlibs = [\"lib/libudev.a\"]\n"));
        let target = registry.load("image-a").unwrap();
        let error = closure_runtime_libraries(&target, &registry, TargetArch::Wasm32).unwrap_err();
        assert!(error.contains("declares no [[side_modules]]"), "{error}");
    }

    #[test]
    fn records_carry_the_library_and_the_variant_that_names_it() {
        let library = DepsManifest::parse(&manifest("library", "udev", &[], &[], UDEV_OUTPUTS), PathBuf::from("/x")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let module = wat::parse_str("(module)").unwrap();
        std::fs::write(root.join("lib/libudev.so"), &module).unwrap();
        // No variant: refused, never installed without one.
        assert!(records(&library, root).is_err());
        let source_sha: String = Sha256::digest(&module).iter().map(|byte| format!("{byte:02x}")).collect();
        std::fs::write(root.join("lib/libudev-shared.wasm"),
            shared_memory_side_modules::tests::variant_naming(&module)).unwrap();
        let records = records(&library, root).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["guestPath"], "/usr/lib/libudev.so.1");
        assert_eq!(records[0]["packageName"], "udev");
        assert_eq!(records[0]["library"]["sha256"], source_sha);
        assert_eq!(records[0]["library"]["path"], root.join("lib/libudev.so").display().to_string());
        assert_eq!(records[0]["variant"]["path"], root.join("lib/libudev-shared.wasm").display().to_string());
    }

    #[test]
    fn declarations_key_only_the_packages_that_make_them() {
        let digest = |text: &str| {
            let manifest = DepsManifest::parse(text, PathBuf::from("/x")).unwrap();
            let mut h = Sha256::new();
            hash_declarations(&manifest, &mut h);
            h.finalize().to_vec()
        };
        let plain = manifest("library", "sdl", &["udev@1.0"], &[], "[outputs]\nlibs = [\"lib/libSDL2.a\"]\n");
        let loading = manifest("library", "sdl", &["udev@1.0"], &["udev@1.0"], "[outputs]\nlibs = [\"lib/libSDL2.a\"]\n");
        assert_eq!(digest(&plain), Sha256::new().finalize().to_vec());
        assert_ne!(digest(&plain), digest(&loading));
        let udev = manifest("library", "udev", &[], &[], UDEV_OUTPUTS);
        assert_ne!(digest(&udev), digest(&udev.replace("libudev.so.1\"", "libudev.so.0\"")));
    }
}
