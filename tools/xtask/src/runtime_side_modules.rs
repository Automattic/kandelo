//! Library side modules that programs load at run time.
//!
//! A program that is *linked against* a shared library names it, and so does a
//! library linked against another. The resolver reads those names from the
//! built files ([`linked_libraries`]), so nobody declares them, and a program
//! follows when a library starts to be linked shared by default. A build fails
//! when no package the program depends on installs a library it names.
//!
//! A program that `dlopen`s a library by name (SDL opens `libudev.so.1`)
//! needs that library's side module in the image it runs from, and a
//! memory-group process needs its grouped variant at the content address
//! too. Nothing about a program's own outputs names that library, so the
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
//! (vfs_image_build/resolver_inputs.rs).
//!
//! WHY the closure and not the image's own program list: the package that
//! loads the library is often a static library linked into the program
//! (sdl2 into ffplay), so only the closure says which programs carry the
//! loader. A partial image's closure holds only its selected programs, so it
//! installs only what they load.
use super::*;
use crate::pkg_manifest::{library_side_module_variant_path, side_module_imports_path};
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

/// Refuse a library whose installed import list
/// (`pkg_manifest::side_module_imports_path`) differs from what its side
/// module needs (side_module_imports.rs): consumers link from the list, so a
/// stale or hand-edited one would let a program build that cannot load the
/// module. Runs on fresh outputs, cache admission and receipt validation.
pub(super) fn validate_library(library: &DepsManifest, root: &Path) -> Result<(), String> {
    for side_module in &library.side_modules {
        let listed = imports(library, root, &side_module.artifact)?;
        let bytes = read_regular(library, root, &side_module.artifact)?;
        let derived = crate::side_module_imports::program_symbols(&bytes)
            .map_err(|error| format!("{}: {}: {error}", library.name, side_module.artifact))?;
        if listed != derived {
            return Err(format!(
                "{}: {} does not list what {} imports; derive it with `cargo xtask side-module-imports`",
                library.name,
                side_module_imports_path(&side_module.artifact),
                side_module.artifact
            ));
        }
    }
    Ok(())
}

fn read_regular(library: &DepsManifest, root: &Path, artifact: &str) -> Result<Vec<u8>, String> {
    let path = root.join(artifact);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|error| format!("{}: {artifact}: {error}", library.name))?;
    if !metadata.is_file() || metadata.len() > MAX_SIDE_MODULE_BYTES {
        return Err(format!("{}: {artifact} must be a regular file", library.name));
    }
    std::fs::read(&path).map_err(|error| format!("{}: {artifact}: {error}", library.name))
}

/// The installed import list of one side module of `library`.
fn imports(library: &DepsManifest, root: &Path, artifact: &str) -> Result<Vec<String>, String> {
    let list = side_module_imports_path(artifact);
    let text = String::from_utf8(read_regular(library, root, &list)?)
        .map_err(|_| format!("{}: {list} is not UTF-8", library.name))?;
    crate::side_module_imports::parse(&text).map_err(|error| format!("{}: {list}: {error}", library.name))
}

/// The packages `target` depends on, directly or not, each with the arch it is
/// resolved for, in a stable order.
fn dependency_closure(
    target: &DepsManifest,
    registry: &Registry,
    arch: TargetArch,
) -> Result<Vec<(DepsManifest, TargetArch)>, String> {
    let mut found = BTreeMap::new();
    let mut pending = vec![(target.clone(), arch)];
    while let Some((manifest, arch)) = pending.pop() {
        for dependency in &manifest.depends_on {
            let loaded = registry.load(&dependency.name)?;
            let arch = dependency_target_arch(&manifest, &loaded, arch)?;
            if let std::collections::btree_map::Entry::Vacant(entry) = found.entry((loaded.name.clone(), arch)) {
                entry.insert(loaded.clone());
                pending.push((loaded, arch));
            }
        }
    }
    Ok(found.into_iter().map(|((_, arch), manifest)| (manifest, arch)).collect())
}

/// The libraries a linked module names, and the name it has as a library.
#[derive(Default)]
struct LinkedNames {
    needed: Vec<String>,
    soname: Option<String>,
}

/// Read them from what wasm-ld records: `kandelo.dynlink` in a program,
/// `dylink.0`'s needed list and `kandelo.soname` in a library
/// (docs/program-extensions.md). Empty for a file that is no core module.
fn linked_names(bytes: &[u8]) -> Result<LinkedNames, String> {
    use wasmparser::{Dylink0Subsection, KnownCustom, Parser, Payload};
    let mut names = LinkedNames::default();
    if !Parser::is_core_wasm(bytes) {
        return Ok(names);
    }
    let text = |data: &[u8]| String::from_utf8(data.to_vec()).map_err(|error| error.to_string());
    for payload in Parser::new(0).parse_all(bytes) {
        let Payload::CustomSection(section) = payload.map_err(|error| error.to_string())? else { continue };
        match section.name() {
            "kandelo.dynlink" => names.needed.extend(
                text(section.data())?.split('\0').filter(|name| !name.is_empty()).map(String::from),
            ),
            "kandelo.soname" => names.soname = Some(text(section.data())?.trim_end_matches('\0').to_string()),
            "dylink.0" => {
                let KnownCustom::Dylink0(subsections) = section.as_known() else {
                    return Err("invalid dylink.0 section".into());
                };
                for subsection in subsections {
                    if let Dylink0Subsection::Needed(needed) = subsection.map_err(|error| error.to_string())? {
                        names.needed.extend(needed.into_iter().map(String::from));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(names)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The libraries the outputs of `package`, built at `root`, are linked against,
/// found among the packages it depends on by the file name each installs. A
/// name that the package itself provides needs no other package. Any other
/// name is an error: the program could not start.
fn linked_libraries(
    package: &DepsManifest,
    registry: &Registry,
    arch: TargetArch,
    root: &Path,
) -> Result<Vec<(DepsManifest, TargetArch)>, String> {
    let artifacts = package.program_outputs.iter().map(|output| &output.wasm)
        .chain(package.runtime_files.iter().map(|file| &file.artifact))
        .chain(package.side_modules.iter().map(|side_module| &side_module.artifact));
    let mut own: BTreeSet<String> = package.runtime_files.iter().map(|file| &file.guest_path)
        .chain(package.side_modules.iter().map(|side_module| &side_module.guest_path))
        .map(|path| file_name(path).to_string())
        .collect();
    let mut needed = BTreeMap::new();
    for artifact in artifacts {
        // Outputs are also archives and images. Their names do not tell.
        let path = root.join(artifact);
        let mut magic = Vec::new();
        std::fs::File::open(&path)
            .and_then(|file| std::io::Read::read_to_end(&mut std::io::Read::take(file, 4), &mut magic))
            .map_err(|error| format!("{}: read {artifact}: {error}", package.spec()))?;
        if magic != *b"\0asm" {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|error| format!("{}: read {artifact}: {error}", package.spec()))?;
        let names = linked_names(&bytes).map_err(|error| format!("{}: {artifact}: {error}", package.spec()))?;
        own.extend(names.soname);
        for name in names.needed {
            needed.entry(name).or_insert(artifact);
        }
    }
    needed.retain(|name, _| !own.contains(file_name(name)));
    if needed.is_empty() {
        return Ok(Vec::new());
    }
    let closure = dependency_closure(package, registry, arch)?;
    needed.into_iter().map(|(name, artifact)| {
        closure.iter().find(|(library, _)| {
            library.kind == ManifestKind::Library
                && library.side_modules.iter().any(|side_module| {
                    if name.contains('/') { side_module.guest_path == name }
                    else { file_name(&side_module.guest_path) == name }
                })
        }).cloned().ok_or_else(|| format!(
            "{}: {artifact} is linked against {name}, but no package it depends on installs that \
             file: a library that programs share declares it in [[side_modules]]",
            package.spec()
        ))
    }).collect()
}

/// Refuse a build whose outputs name a shared library that its dependencies do
/// not install ([`linked_libraries`]).
pub(super) fn check_linked_libraries(
    target: &DepsManifest,
    registry: &Registry,
    arch: TargetArch,
    root: &Path,
) -> Result<(), String> {
    linked_libraries(target, registry, arch, root).map(|_| ())
}

/// The validated cache entry of a package in `target`'s closure.
fn cache_root(
    package: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
) -> Result<PathBuf, String> {
    let key = manifest_cache_key_sha_for_policy(package, registry, arch, abi, policy)?;
    let root = canonical_path(cache, package, arch, abi, &hex_to_32(&key)?);
    validate_cache_entry(package, &root, arch, abi, &key)?;
    Ok(root)
}

/// Add to `roots` every library that the programs in `target`'s closure, or
/// the libraries in `roots`, are linked against.
fn add_linked_libraries(
    roots: &mut Vec<(DepsManifest, TargetArch, PathBuf)>,
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
) -> Result<(), String> {
    let mut linked = Vec::new();
    for (program, arch) in dependency_closure(target, registry, arch)? {
        // Its build checked that every library it names is in its closure.
        if program.kind == ManifestKind::Program
            && dependency_closure(&program, registry, arch)?.iter()
                .any(|(library, _)| library.kind == ManifestKind::Library && !library.side_modules.is_empty())
        {
            let root = cache_root(&program, registry, cache, arch, abi, policy)?;
            linked.extend(linked_libraries(&program, registry, arch, &root)?);
        }
    }
    for (library, arch, root) in roots.iter() {
        linked.extend(linked_libraries(library, registry, *arch, root)?);
    }
    while let Some((library, arch)) = linked.pop() {
        if roots.iter().any(|(known, known_arch, _)| known.name == library.name && *known_arch == arch) {
            continue;
        }
        let root = cache_root(&library, registry, cache, arch, abi, policy)?;
        validate_library(&library, &root)?;
        linked.extend(linked_libraries(&library, registry, arch, &root)?);
        roots.push((library, arch, root));
    }
    roots.sort_by(|left, right| (&left.0.name, left.1).cmp(&(&right.0.name, right.1)));
    Ok(())
}

/// Each library `target`'s closure loads at run time, with its validated
/// cache entry.
fn closure_library_roots(
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
) -> Result<Vec<(DepsManifest, TargetArch, PathBuf)>, String> {
    let mut roots = Vec::new();
    for (library, library_arch) in closure_runtime_libraries(target, registry, arch)? {
        let root = cache_root(&library, registry, cache, library_arch, abi, policy)?;
        validate_library(&library, &root)?;
        roots.push((library, library_arch, root));
    }
    Ok(roots)
}

/// Every symbol a program built from `target` must export to load the
/// libraries its closure loads at run time, with the libraries named.
fn closure_imports(roots: &[(DepsManifest, TargetArch, PathBuf)]) -> Result<(BTreeSet<String>, Vec<String>), String> {
    let mut symbols = BTreeSet::new();
    let mut libraries = Vec::new();
    for (library, _, root) in roots {
        for side_module in &library.side_modules {
            symbols.extend(imports(library, root, &side_module.artifact)?);
            libraries.push(format!("{} ({})", library.name, side_module.guest_path));
        }
    }
    Ok((symbols, libraries))
}

/// The program-mirror path (`programs/wasm32/<library>/lib/libfoo.so`) of
/// one of `library`'s projected side-module files: the address an image
/// records for it as a lazy file (`kandelo-lazy:<path>`), which the dev
/// server, the Node host and a deployment's asset group all serve from the
/// mirror (`DepsManifest::mirror_runtime_files`).
fn resolver_path(library: &DepsManifest, arch: TargetArch, artifact: &str) -> Result<String, String> {
    let runtime_file = library
        .mirror_runtime_files()
        .iter()
        .find(|file| file.artifact == artifact)
        .cloned()
        .ok_or_else(|| format!("{}: {artifact} is not a projected side-module file", library.name))?;
    portable_projection_path(
        library,
        &program_projection_destination_relative(library, arch, &library.runtime_file_dest_rel_for(&runtime_file)),
        "side-module mirror path",
    )
}

/// One handoff record per `[[side_modules]]` entry of `library`, read from
/// its cache entry at `root`. The variant must name the library's digest
/// (`shared_memory_side_modules::validate_library`). Each file carries its
/// program-mirror path, so an image installs both as lazy files.
pub(super) fn records(library: &DepsManifest, arch: TargetArch, root: &Path) -> Result<Vec<serde_json::Value>, String> {
    shared_memory_side_modules::validate_library(library, root)?;
    validate_library(library, root)?;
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
            Ok(serde_json::json!({"path": path, "resolverPath": resolver_path(library, arch, artifact)?,
                "bytes": bytes.len(), "sha256": sha256}))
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

/// What the resolver hands a build whose closure loads libraries at run time.
pub(super) struct DependencyInputs {
    /// `WASM_POSIX_DEP_RUNTIME_SIDE_MODULES`: the side modules an image
    /// installs, one JSON record each.
    pub side_modules: PathBuf,
    /// `WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS`: the union of their import
    /// lists, one symbol per line, for programs that link without a
    /// pkg-config file that carries the export flags.
    pub imports: PathBuf,
}

fn write_readonly(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    file.write_all(bytes).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o444))
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Write the handoffs for `target`, or `None` when its closure loads no
/// library at run time.
pub(super) fn dependency_inputs(
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
    work: &Path,
) -> Result<Option<DependencyInputs>, String> {
    let mut roots = closure_library_roots(target, registry, cache, arch, abi, policy)?;
    // Only a dlopen needs exports: a program linked against a library offers
    // it everything through its symbol index, which the linker checks.
    let (symbols, _) = closure_imports(&roots)?;
    add_linked_libraries(&mut roots, target, registry, cache, arch, abi, policy)?;
    let mut modules = Vec::new();
    for (library, library_arch, root) in &roots {
        modules.extend(records(library, *library_arch, root)?);
    }
    if modules.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "kind": "kandelo-dependency-runtime-side-modules",
        "consumerPackage": target.name, "modules": modules,
    }))
    .map_err(|error| error.to_string())?;
    let side_modules = work.join("dependency-runtime-side-modules.json");
    write_readonly(&side_modules, &bytes)?;
    let imports = work.join("dependency-runtime-library-imports.txt");
    write_readonly(
        &imports,
        crate::side_module_imports::render(&symbols.into_iter().collect::<Vec<_>>()).as_bytes(),
    )?;
    Ok(Some(DependencyInputs { side_modules, imports }))
}

/// Fail a build whose program can `dlopen` (it imports the SDK's loader) and
/// whose closure loads a library at run time, but which does not export
/// every symbol that library imports: the program would build and then fail
/// at `dlopen` with "unresolved side module binding: <name>". Programs that
/// cannot load modules (ffmpeg's CLI beside ffplay) are not checked.
///
/// WHY here and in this shape: it takes the needed symbols as a set, so a
/// package's own plugins (ScummVM's engine check in build-scummvm.sh) can
/// be checked by the same function later.
pub(super) fn check_program_exports(
    target: &DepsManifest,
    registry: &Registry,
    cache: &Path,
    arch: TargetArch,
    abi: u32,
    policy: ResolvePolicy,
    root: &Path,
) -> Result<(), String> {
    if target.kind != ManifestKind::Program {
        return Ok(());
    }
    let roots = closure_library_roots(target, registry, cache, arch, abi, policy)?;
    if roots.is_empty() {
        return Ok(());
    }
    let (needed, libraries) = closure_imports(&roots)?;
    let mut failures = Vec::new();
    for output in &target.program_outputs {
        if !output.wasm.ends_with(".wasm") {
            continue;
        }
        let bytes = std::fs::read(root.join(&output.wasm))
            .map_err(|error| format!("{}: read {}: {error}", target.spec(), output.wasm))?;
        if !crate::side_module_imports::loads_side_modules(&bytes)
            .map_err(|error| format!("{}: {}: {error}", target.spec(), output.wasm))?
        {
            continue;
        }
        let missing = crate::side_module_imports::missing_exports(&bytes, &needed)
            .map_err(|error| format!("{}: {}: {error}", target.spec(), output.wasm))?;
        if !missing.is_empty() {
            failures.push(format!("{} does not export {}", output.wasm, missing.join(", ")));
        }
    }
    if failures.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{}: a program that loads {} at run time must export every symbol it imports \
         (link with -Wl,-u,<symbol> -Wl,--export=<symbol> for each line of \
         $WASM_POSIX_DEP_RUNTIME_LIBRARY_IMPORTS, or through the pkg-config file of the \
         package that loads it): {}",
        target.spec(),
        libraries.join(", "),
        failures.join("; ")
    ))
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

    const UDEV_OUTPUTS: &str = "[outputs]\nlibs = [\"lib/libudev.a\", \"lib/libudev.so\"]\nfiles = [\"lib/libudev-imports.txt\"]\n\n\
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

    /// A module with the custom sections wasm-ld writes for `needed` and `soname`.
    fn linked_module(program: bool, needed: &[&str], soname: Option<&str>) -> Vec<u8> {
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        let mut custom = |name: &str, data: &[u8]| {
            let mut body = vec![name.len() as u8];
            body.extend(name.as_bytes());
            body.extend(data);
            bytes.push(0);
            bytes.push(u8::try_from(body.len()).unwrap());
            assert!(body.len() < 128);
            bytes.extend(body);
        };
        if program {
            custom("kandelo.dynlink", needed.iter().map(|name| format!("{name}\0")).collect::<String>().as_bytes());
        } else {
            let mut list = vec![needed.len() as u8];
            for name in needed {
                list.push(name.len() as u8);
                list.extend(name.as_bytes());
            }
            let mut data = vec![2, list.len() as u8];
            data.extend(list);
            custom("dylink.0", &data);
        }
        if let Some(soname) = soname {
            custom("kandelo.soname", soname.as_bytes());
        }
        bytes
    }

    /// Nobody declares a library that a program is linked against.
    #[test]
    fn linked_programs_and_libraries_name_the_libraries_they_need() {
        let dir = tempfile::tempdir().unwrap();
        let packages = dir.path().join("registry");
        let outputs = |name: &str| format!(
            "[outputs]\nlibs = [\"lib/lib{name}.so\"]\nfiles = [\"lib/lib{name}-imports.txt\"]\n\n\
             [[side_modules]]\nartifact = \"lib/lib{name}.so\"\nguest_path = \"/usr/lib/lib{name}.so.1\"\n");
        write_package(&packages, "glib", &manifest("library", "glib", &[], &[], &outputs("glib")));
        write_package(&packages, "gtk", &manifest("library", "gtk", &["glib@1.0"], &[], &outputs("gtk")));
        write_package(&packages, "panel", &manifest("program", "panel", &["gtk@1.0"], &[], PROGRAM_OUTPUTS));
        write_package(&packages, "lonely", &manifest("program", "lonely", &[], &[], PROGRAM_OUTPUTS));
        let registry = Registry { roots: vec![packages.clone()] };
        let root = dir.path().join("out");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let names = |package: &str| {
            linked_libraries(&registry.load(package).unwrap(), &registry, TargetArch::Wasm32, &root)
                .map(|found| found.into_iter().map(|(library, _)| library.name).collect::<Vec<_>>())
        };

        let program = root.join("ffplay.wasm");
        std::fs::write(&program, linked_module(true, &["libgtk.so.1"], None)).unwrap();
        assert_eq!(names("panel").unwrap(), ["gtk"]);
        let error = names("lonely").unwrap_err();
        assert!(error.contains("ffplay.wasm is linked against libgtk.so.1"), "{error}");

        std::fs::write(root.join("lib/libgtk.so"), linked_module(false, &["libglib.so.1"], Some("libgtk.so.1"))).unwrap();
        assert_eq!(names("gtk").unwrap(), ["glib"]);

        // A static program, and an output that is no Wasm file.
        std::fs::write(&program, linked_module(true, &[], None)).unwrap();
        assert!(names("lonely").unwrap().is_empty());
        std::fs::write(&program, "PK").unwrap();
        assert!(names("lonely").unwrap().is_empty());

        // A package that ships the library beside its programs.
        write_package(&packages, "own", &manifest("program", "own", &[], &[],
            &format!("{PROGRAM_OUTPUTS}\n[[outputs]]\nname = \"libown\"\nwasm = \"libown.so\"\n")));
        std::fs::write(&program, linked_module(true, &["libown.so.1"], None)).unwrap();
        std::fs::write(root.join("libown.so"), linked_module(false, &[], Some("libown.so.1"))).unwrap();
        assert!(names("own").unwrap().is_empty());
    }

    #[test]
    fn records_carry_the_library_and_the_variant_that_names_it() {
        let library = DepsManifest::parse(&manifest("library", "udev", &[], &[], UDEV_OUTPUTS), PathBuf::from("/x")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("lib")).unwrap();
        let module = wat::parse_str(
            r#"(module (@custom "dylink.0" "") (import "env" "calloc" (func)) (import "env" "free" (func)))"#,
        ).unwrap();
        std::fs::write(root.join("lib/libudev.so"), &module).unwrap();
        std::fs::write(root.join("lib/libudev-imports.txt"), "calloc\nfree\n").unwrap();
        // No variant: refused, never installed without one.
        assert!(records(&library, TargetArch::Wasm32, root).is_err());
        let source_sha: String = Sha256::digest(&module).iter().map(|byte| format!("{byte:02x}")).collect();
        std::fs::write(root.join("lib/libudev-shared.wasm"),
            shared_memory_side_modules::tests::variant_naming(&module)).unwrap();
        // An import list that differs from the module is refused: consumers
        // link from it.
        std::fs::write(root.join("lib/libudev-imports.txt"), "calloc\n").unwrap();
        assert!(records(&library, TargetArch::Wasm32, root).unwrap_err().contains("does not list what"));
        std::fs::write(root.join("lib/libudev-imports.txt"), "calloc\nfree\n").unwrap();
        let records = records(&library, TargetArch::Wasm32, root).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["guestPath"], "/usr/lib/libudev.so.1");
        assert_eq!(records[0]["packageName"], "udev");
        assert_eq!(records[0]["library"]["sha256"], source_sha);
        assert_eq!(records[0]["library"]["path"], root.join("lib/libudev.so").display().to_string());
        assert_eq!(records[0]["variant"]["path"], root.join("lib/libudev-shared.wasm").display().to_string());
        // Both are served from the program mirror, where the library
        // projects them, so an image records them as lazy files.
        assert_eq!(records[0]["library"]["resolverPath"], "programs/wasm32/udev/lib/libudev.so");
        assert_eq!(records[0]["variant"]["resolverPath"], "programs/wasm32/udev/lib/libudev-shared.wasm");
        assert!(library.projects_to_program_mirror());
        let projected: Vec<_> = library.mirror_runtime_files().iter().map(|file| file.artifact.clone()).collect();
        assert_eq!(projected, ["lib/libudev.so", "lib/libudev-shared.wasm"]);
        assert_eq!(library.program_closure_member_count(), 2);
    }

    /// A library without `[[side_modules]]` mirrors nothing, so learning
    /// to project side modules changes no other package.
    #[test]
    fn only_a_library_with_side_modules_projects_to_the_program_mirror() {
        let plain = DepsManifest::parse(
            &manifest("library", "sdl", &[], &[], "[outputs]\nlibs = [\"lib/libSDL2.a\"]\n"), PathBuf::from("/x")).unwrap();
        assert!(!plain.projects_to_program_mirror());
        assert!(plain.mirror_runtime_files().is_empty());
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
