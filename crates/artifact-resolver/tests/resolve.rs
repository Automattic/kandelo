//! The resolver against small checkouts built on disk.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use artifact_resolver::index::*;
use artifact_resolver::receipt::*;
use artifact_resolver::{
    DeclaredPackage, Environment, ProgramRegistry, RegistryRoot, ResolveError, Resolver,
};
use sha2::{Digest, Sha256};
use wasm_posix_shared::ABI_VERSION;
use wasm_posix_shared::abi::HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS;

const KEY: char = '1';
const OTHER_KEY: char = '2';

fn digest(fill: char) -> String {
    fill.to_string().repeat(64)
}

fn wasm(abi: u32, exports: &[&str]) -> Vec<u8> {
    let exports: String = exports.iter().map(|name| format!("(export {name:?} (func 0))")).collect();
    wat::parse_str(format!("(module (func (result i32) i32.const {abi}) {exports})")).unwrap()
}

fn program() -> Vec<u8> {
    wasm(ABI_VERSION, &["__abi_version", "_start"])
}

fn kernel() -> Vec<u8> {
    wasm(ABI_VERSION, HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS)
}

/// A library side module's grouped variant: no `_start`, and an import only a
/// grouped Worker supplies, so the program policy refuses it twice.
fn grouped_side_module() -> Vec<u8> {
    wat::parse_str(
        r#"(module (import "kandelo.memory-group.v3" "memory" (memory 1 1 shared))
             (func (export "udev_new") (result i32) i32.const 0))"#,
    )
    .unwrap()
}

fn output(name: &str, artifact: &str, mirror: &str) -> ProgramPackageProjectionMember {
    ProgramPackageProjectionMember {
        kind: MemberKind::Output,
        source_artifact: artifact.into(),
        mirror_path: mirror.into(),
        output_name: Some(name.into()),
        fork_instrumentation: Some(ForkInstrumentation::Auto),
        original_wasm: None,
        guest_path: None,
        mode: None,
        side_module: None,
    }
}

fn runtime_file(artifact: &str, mirror: &str) -> ProgramPackageProjectionMember {
    ProgramPackageProjectionMember {
        kind: MemberKind::RuntimeFile,
        output_name: None,
        fork_instrumentation: None,
        guest_path: Some(format!("/usr/{artifact}")),
        mode: Some(0o644),
        ..output("", artifact, mirror)
    }
}

/// `tool`: two programs and a data file. `cmd`: one program.
fn tool() -> Vec<ProgramPackageProjectionMember> {
    vec![
        output("tool", "bin/tool.wasm", "tool/tool.wasm"),
        output("helper", "support/helper.zip", "tool/helper.zip"),
        runtime_file("share/tool.dat", "tool/share/tool.dat"),
    ]
}

fn cmd() -> Vec<ProgramPackageProjectionMember> {
    vec![output("cmd", "bin/cmd.wasm", "cmd.wasm")]
}

const TOOL: [&str; 3] =
    ["programs/tool/tool.wasm", "programs/tool/helper.zip", "programs/tool/share/tool.dat"];

fn index(packages: &[(&str, Vec<ProgramPackageProjectionMember>)], key: char) -> ProgramPackageIndex {
    let keys = |arches: &[&str]| arches.iter().map(|arch| (arch.to_string(), digest(key))).collect();
    ProgramPackageIndex {
        format: PROGRAM_PACKAGE_INDEX_FORMAT.into(),
        identities: packages
            .iter()
            .map(|(name, _)| {
                let cache_keys = keys(&["wasm32", "wasm64"]);
                (name.to_string(), ProgramPackageIdentity { manifest_sha256: digest('a'), cache_keys })
            })
            .collect(),
        packages: packages
            .iter()
            .map(|(name, members)| {
                let projection = ProgramPackageProjection {
                    manifest_sha256: digest('a'),
                    arches: vec!["wasm32".into()],
                    cache_keys: keys(&["wasm32"]),
                    dependency_closures: BTreeMap::from([("wasm32".into(), Vec::new())]),
                    members: members.clone(),
                    fictions: Vec::new(),
                };
                (name.to_string(), projection)
            })
            .collect(),
    }
}

struct Checkout {
    _temp: tempfile::TempDir,
    repo: PathBuf,
    cache: PathBuf,
    registries: Vec<(RegistryRoot, char)>,
}

fn write(path: &Path, bytes: &[u8], mode: u32) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    path.to_path_buf()
}

fn link(mirror: &Path, target: &Path) {
    fs::create_dir_all(mirror.parent().unwrap()).unwrap();
    symlink(target, mirror).unwrap();
}

fn contents(member: &ProgramPackageProjectionMember) -> Vec<u8> {
    if member.mirror_path.ends_with(".wasm") { program() } else { b"data".to_vec() }
}

impl Checkout {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(temp.path()).unwrap();
        let (repo, cache) = (root.join("repo"), root.join("cache"));
        fs::create_dir_all(&repo).unwrap();
        let mut checkout = Self { _temp: temp, repo, cache, registries: Vec::new() };
        checkout.add_registry("main", &[("tool", tool()), ("cmd", cmd())], &["library"], KEY);
        checkout
    }

    /// Add a registry after the present ones. `libraries` have a manifest and
    /// no program files.
    fn add_registry(
        &mut self,
        name: &str,
        packages: &[(&str, Vec<ProgramPackageProjectionMember>)],
        libraries: &[&str],
        key: char,
    ) {
        let root = self.repo.join(name);
        for package in packages.iter().map(|(name, _)| name).chain(libraries) {
            write(&root.join(package).join("package.toml"), b"", 0o644);
        }
        let packages = packages
            .iter()
            .map(|(name, members)| {
                let package = DeclaredPackage { arches: vec!["wasm32".into()], members: members.clone() };
                (name.to_string(), package)
            })
            .collect();
        self.registries.push((RegistryRoot { path: root, packages }, key));
    }

    fn set_packages(&mut self, packages: &[(&str, Vec<ProgramPackageProjectionMember>)]) {
        self.registries.clear();
        self.add_registry("main", packages, &[], KEY);
    }

    fn environment(&self, strict: bool) -> Environment {
        Environment {
            repo_root: self.repo.clone(),
            cache_root: self.cache.clone(),
            source_only_root: strict.then(|| self.source_only()),
            standalone_modules: vec![StandaloneModule {
                name: "image-module".into(),
                artifacts: vec!["image_module32.wasm".into()],
            }],
        }
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver::new(self.environment(false), || {
            Ok(ProgramRegistry {
                roots: self.registries.iter().map(|(root, _)| root.clone()).collect(),
                cache_key: Box::new(|_, _| Ok(digest(self.registries[0].1))),
            })
        })
    }

    /// The source-only policy never needs the registries.
    fn strict(&self) -> Resolver<'_> {
        Resolver::new(self.environment(true), || panic!("the source-only policy read a registry"))
    }

    fn resolve(&self, path: &str) -> Result<PathBuf, ResolveError> {
        self.resolver().resolve(path).map(|artifact| artifact.path)
    }

    fn local(&self) -> PathBuf {
        self.repo.join("local-binaries")
    }

    fn downloaded(&self) -> PathBuf {
        self.repo.join("binaries")
    }

    fn source_only(&self) -> PathBuf {
        self.local().join("source-only-v1")
    }

    fn cached(&self, package: &str, key: char) -> PathBuf {
        self.cache.join("programs").join(format!("{package}-1.0-rev2-wasm32-abi7-{}", digest(key)))
    }

    fn local_generation(&self, package: &str, key: char, session: &str) -> PathBuf {
        let generations = self.local().join(".kandelo-local-generations/wasm32");
        generations.join(package).join(digest(key)).join(session)
    }

    /// Write a package build and link a tree's names to it.
    fn install(&self, tree: &Path, build: &Path, members: &[ProgramPackageProjectionMember]) {
        for member in members {
            let target = write(&build.join(&member.source_artifact), &contents(member), 0o644);
            link(&tree.join("programs/wasm32").join(&member.mirror_path), &target);
        }
    }

    fn install_downloaded(&self, package: &str, members: &[ProgramPackageProjectionMember]) -> PathBuf {
        let build = self.cached(package, KEY);
        self.install(&self.downloaded(), &build, members);
        build
    }

    fn install_local(&self, package: &str, members: &[ProgramPackageProjectionMember]) -> PathBuf {
        let build = self.local_generation(package, KEY, "session");
        self.install(&self.local(), &build, members);
        build
    }

    /// Write the source-only tree: a kernel and the given files of packages.
    fn write_receipt(
        &self,
        packages: &[(&str, Vec<ProgramPackageProjectionMember>)],
        files: &[(&str, &str, &str, Vec<u8>, u32)],
    ) -> SourceOnlyReceipt {
        let member = |mirror: &str, artifact: &str, bytes: &[u8], mode| {
            write(&self.source_only().join(mirror), bytes, mode);
            ReceiptMember {
                source_artifact: artifact.into(),
                mirror_path: mirror.into(),
                mode,
                size: bytes.len() as u64,
                sha256: Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect(),
            }
        };
        let node = |name: &str, mut members: Vec<ReceiptMember>| {
            members.sort_by(|left, right| left.mirror_path.cmp(&right.mirror_path));
            ReceiptNode {
                node: ReceiptNodeIdentity {
                    kind: "package".into(),
                    name: name.into(),
                    target_arch: "wasm32".into(),
                },
                manifest_sha256: digest('a'),
                cache_key_sha256: digest(OTHER_KEY),
                cache_receipt_sha256: digest('c'),
                members,
            }
        };
        let mut nodes = vec![node("kernel", vec![member("kernel.wasm", "kernel.wasm", &kernel(), 0o644)])];
        for (name, _) in packages {
            let own = files.iter().filter(|(package, ..)| package == name);
            nodes.push(node(
                name,
                own.map(|(_, mirror, artifact, bytes, mode)| member(mirror, artifact, bytes, *mode)).collect(),
            ));
        }
        nodes.sort_by(|left, right| left.node.name.cmp(&right.node.name));
        let receipt = SourceOnlyReceipt {
            format: RECEIPT_FORMAT.into(),
            projection: index(packages, OTHER_KEY),
            graph_authority_sha256: digest('e'),
            nodes,
        };
        self.save_receipt(&receipt);
        receipt
    }

    fn save_receipt(&self, receipt: &SourceOnlyReceipt) {
        let json = serde_json::to_vec(receipt).unwrap();
        write(&self.source_only().join(RECEIPT_PATH), &json, 0o644);
    }

    fn write_cmd_receipt(&self) -> SourceOnlyReceipt {
        self.write_receipt(
            &[("cmd", cmd())],
            &[("cmd", "programs/wasm32/cmd.wasm", "bin/cmd.wasm", program(), 0o755)],
        )
    }
}

#[track_caller]
fn failed<T: std::fmt::Debug>(result: Result<T, ResolveError>, expected: &str) {
    match result {
        Err(ResolveError::Failed(detail)) if detail.contains(expected) => {}
        other => panic!("expected a failure about {expected:?}, got {other:?}"),
    }
}

#[track_caller]
fn missing<T: std::fmt::Debug>(result: Result<T, ResolveError>) {
    assert!(matches!(result, Err(ResolveError::Missing(_))), "{result:?}");
}

// Files no package owns

#[test]
fn trees_are_tried_in_order() {
    let checkout = Checkout::new();
    missing(checkout.resolve("kernel.wasm"));
    for tree in ["host/wasm", "binaries", "local-binaries", "local-binaries/source-only-v1"] {
        let path = write(&checkout.repo.join(tree).join("kernel.wasm"), &kernel(), 0o644);
        assert_eq!(checkout.resolve("kernel.wasm").unwrap(), path);
    }
}

#[test]
fn a_file_for_another_abi_or_that_is_no_module_is_passed_over() {
    let stale = wasm(ABI_VERSION - 1, &["__abi_version", "_start"]);
    for refused in [stale, b"not a module".to_vec()] {
        let checkout = Checkout::new();
        write(&checkout.local().join("programs/wasm32/test.wasm"), &refused, 0o644);
        failed(checkout.resolve("programs/test.wasm"), "rejected by artifact policy");
        let good = write(&checkout.downloaded().join("programs/wasm32/test.wasm"), &program(), 0o644);
        assert_eq!(checkout.resolve("programs/test.wasm").unwrap(), good);
    }
}

#[test]
fn only_modules_of_hosts_may_have_a_start_section_whatever_tree_they_are_asked_for_in() {
    let starting = |exports: &[&str]| {
        let exports: String = exports.iter().map(|name| format!("(export {name:?} (func 0))")).collect();
        wat::parse_str(format!("(module (func (result i32) i32.const {ABI_VERSION}) (func $start) (start $start) {exports})")).unwrap()
    };
    let checkout = Checkout::new();
    let tree = checkout.local().join("source-only-v1");
    let path = write(&tree.join("kernel.wasm"), &starting(HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS), 0o644);
    write(&tree.join("programs/wasm32/test.wasm"), &starting(&["__abi_version", "_start"]), 0o644);
    let executor = write(&tree.join("kandelo_gpu_executor32.wasm"), &starting(&[]), 0o644);
    for prefix in ["", "source-only-v1/"] {
        assert_eq!(checkout.resolve(&format!("{prefix}kernel.wasm")).unwrap(), path);
        assert_eq!(checkout.resolve(&format!("{prefix}kandelo_gpu_executor32.wasm")).unwrap(), executor);
        failed(checkout.resolve(&format!("{prefix}programs/wasm32/test.wasm")), "it has a start section");
    }
    write(&tree.join("kernel.wasm"), &wasm(ABI_VERSION, &HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS[1..]), 0o644);
    failed(checkout.resolve("source-only-v1/kernel.wasm"), "missing required exports");
}

#[test]
fn a_kernel_must_export_what_the_host_calls_and_nothing_retired() {
    let mut retired = HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS.to_vec();
    retired.push("kernel_execve");
    let short = &HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS[1..];
    for exports in [retired.as_slice(), short] {
        let checkout = Checkout::new();
        write(&checkout.local().join("kernel.wasm"), &wasm(ABI_VERSION, exports), 0o644);
        failed(checkout.resolve("kernel.wasm"), "rejected by artifact policy");
        let good = write(&checkout.downloaded().join("kernel.wasm"), &kernel(), 0o644);
        assert_eq!(checkout.resolve("kernel.wasm").unwrap(), good);
    }
}

#[test]
fn a_dangling_link_is_not_an_absent_file() {
    let checkout = Checkout::new();
    link(&checkout.local().join("programs/wasm32/data.dat"), &checkout.repo.join("nothing"));
    failed(checkout.resolve("programs/data.dat"), "exists but was rejected");
}

#[test]
fn a_link_is_answered_with_the_file_it_names() {
    let checkout = Checkout::new();
    let target = write(&checkout.repo.join("build/data.dat"), b"data", 0o644);
    link(&checkout.local().join("programs/wasm32/data.dat"), &target);
    assert_eq!(checkout.resolve("programs/data.dat").unwrap(), target);
}

#[test]
fn a_nested_name_without_a_package_is_a_plain_file() {
    let checkout = Checkout::new();
    let path = write(&checkout.local().join("programs/wasm32/fixture/a.dat"), b"data", 0o644);
    assert_eq!(checkout.resolve("programs/fixture/a.dat").unwrap(), path);
}

#[test]
fn a_candidate_is_found_without_judging_it() {
    let checkout = Checkout::new();
    let resolver = checkout.resolver();
    assert!(!resolver.has_candidate("programs/cmd.wasm").unwrap());
    write(&checkout.local().join("programs/wasm32/cmd.wasm"), b"broken", 0o644);
    assert!(resolver.has_candidate("programs/cmd.wasm").unwrap());
    assert!(resolver.has_candidate("../x").is_err());
}

// Packages

#[test]
fn a_package_resolves_from_either_kind_of_build() {
    for local in [false, true] {
        let checkout = Checkout::new();
        for (package, members) in [("tool", tool()), ("cmd", cmd())] {
            let build = if local {
                checkout.install_local(package, &members)
            } else {
                checkout.install_downloaded(package, &members)
            };
            for member in &members {
                let path = checkout.resolve(&format!("programs/{}", member.mirror_path)).unwrap();
                assert_eq!(path, build.join(&member.source_artifact));
            }
        }
    }
}

#[test]
fn a_library_serves_its_side_modules_from_its_own_cache() {
    let mut checkout = Checkout::new();
    let mut members = vec![
        runtime_file("lib/libudev.so", "udev/lib/libudev.so"),
        runtime_file("lib/libudev-shared.wasm", "udev/lib/libudev-shared.wasm"),
    ];
    let build = checkout.cache.join("libs").join(format!("udev-1.0-rev1-wasm32-abi7-{}", digest(KEY)));
    checkout.install(&checkout.downloaded(), &build, &members);
    let variant = write(&build.join("lib/libudev-shared.wasm"), &grouped_side_module(), 0o644);

    checkout.set_packages(&[("udev", members.clone())]);
    failed(checkout.resolve("programs/udev/lib/libudev.so"), "rejected by artifact policy");

    members.iter_mut().for_each(|member| member.side_module = Some(true));
    checkout.set_packages(&[("udev", members)]);
    assert_eq!(checkout.resolve("programs/udev/lib/libudev-shared.wasm").unwrap(), variant);
}

#[test]
fn an_unbuilt_package_is_missing() {
    let checkout = Checkout::new();
    missing(checkout.resolve(TOOL[0]));
    missing(checkout.resolver().resolve_package("tool", "wasm32"));
}

#[test]
fn a_partly_present_package_is_not_missing() {
    let checkout = Checkout::new();
    fs::create_dir_all(checkout.local().join("programs/wasm32/tool")).unwrap();
    failed(checkout.resolve(TOOL[0]), "closure is incomplete");

    let checkout = Checkout::new();
    for name in TOOL {
        let name = name.replace("programs/", "programs/wasm32/");
        link(&checkout.local().join(name), &checkout.repo.join("nothing"));
    }
    failed(checkout.resolve(TOOL[0]), "closure is incomplete");
}

#[test]
fn a_package_never_mixes_trees() {
    let checkout = Checkout::new();
    let build = checkout.install_downloaded("tool", &tool());
    checkout.install(&checkout.local(), &checkout.local_generation("tool", KEY, "s"), &tool()[..2]);
    assert_eq!(checkout.resolve(TOOL[0]).unwrap(), build.join("bin/tool.wasm"));

    fs::remove_file(checkout.downloaded().join("programs/wasm32/tool/tool.wasm")).unwrap();
    failed(checkout.resolve(TOOL[0]), "tiers will not be mixed");
}

#[test]
fn a_package_with_one_refused_file_is_passed_over_whole() {
    let checkout = Checkout::new();
    let build = checkout.install_downloaded("tool", &tool());
    let local = checkout.install_local("tool", &tool());
    assert_eq!(checkout.resolve(TOOL[2]).unwrap(), local.join("share/tool.dat"));
    fs::write(local.join("bin/tool.wasm"), b"broken").unwrap();
    assert_eq!(checkout.resolve(TOOL[2]).unwrap(), build.join("share/tool.dat"));
}

#[test]
fn a_build_for_another_cache_key_is_refused() {
    for (package, members, path) in [("tool", tool(), TOOL[0]), ("cmd", cmd(), "programs/cmd.wasm")] {
        let checkout = Checkout::new();
        checkout.install(&checkout.downloaded(), &checkout.cached(package, OTHER_KEY), &members);
        let local = checkout.local_generation(package, OTHER_KEY, "s");
        checkout.install(&checkout.local(), &local, &members);
        failed(checkout.resolve(path), "shared package identity rejected");
    }
}

#[test]
fn only_a_named_generation_is_a_build() {
    let checkout = Checkout::new();
    let key = digest(KEY);
    for directory in [
        format!("outside/tool-1.0-rev2-wasm32-abi7-{key}"),
        format!("cache/programs/deep/tool-1.0-rev2-wasm32-abi7-{key}"),
        format!("cache/programs/other-1.0-rev2-wasm32-abi7-{key}"),
        format!("cache/programs/tool-1.0-rev2-wasm64-abi7-{key}"),
        format!("cache/programs/tool-1.0-rev-wasm32-abi7-{key}"),
        format!("cache/programs/tool-1.0-rev2-wasm32-{key}"),
    ] {
        let _ = fs::remove_dir_all(checkout.downloaded());
        let build = checkout.cache.parent().unwrap().join(directory);
        checkout.install(&checkout.downloaded(), &build, &tool());
        failed(checkout.resolve(TOOL[0]), "not one canonical program-cache generation");
    }
}

#[test]
fn a_package_is_one_build_with_each_file_where_it_was_built() {
    let checkout = Checkout::new();
    checkout.install_local("tool", &tool());
    let other = checkout.local_generation("tool", KEY, "other").join("share/tool.dat");
    write(&other, b"data", 0o644);
    let mirror = checkout.local().join("programs/wasm32/tool/share/tool.dat");
    fs::remove_file(&mirror).unwrap();
    link(&mirror, &other);
    failed(checkout.resolve(TOOL[0]), "different canonical package generations");

    let misplaced = checkout.local_generation("tool", KEY, "session").join("tool.dat");
    write(&misplaced, b"data", 0o644);
    fs::remove_file(&mirror).unwrap();
    link(&mirror, &misplaced);
    failed(checkout.resolve(TOOL[0]), "declared source artifact");
}

#[test]
fn plain_files_are_no_package_build() {
    let checkout = Checkout::new();
    for tree in ["local-binaries", "host/wasm"] {
        for member in tool() {
            let path = checkout.repo.join(tree).join("programs/wasm32").join(&member.mirror_path);
            write(&path, &contents(&member), 0o644);
        }
        failed(checkout.resolve(TOOL[0]), "is not a link into a package generation");
    }
    let build = checkout.install_downloaded("tool", &tool());
    assert_eq!(checkout.resolve(TOOL[0]).unwrap(), build.join("bin/tool.wasm"));
}

#[test]
fn one_view_keeps_to_one_build_of_a_package() {
    let checkout = Checkout::new();
    let old = checkout.install_local("tool", &tool());
    let view = checkout.resolver();
    assert_eq!(view.resolve(TOOL[0]).unwrap().path, old.join("bin/tool.wasm"));

    fs::remove_dir_all(checkout.local().join("programs/wasm32/tool")).unwrap();
    let new = checkout.local_generation("tool", KEY, "new");
    checkout.install(&checkout.local(), &new, &tool());
    assert_eq!(view.resolve(TOOL[2]).unwrap().path, old.join("share/tool.dat"));
    assert_eq!(checkout.resolve(TOOL[2]).unwrap(), new.join("share/tool.dat"));
}

#[test]
fn a_name_the_package_does_not_declare_is_refused() {
    let checkout = Checkout::new();
    write(&checkout.local().join("programs/wasm32/tool/extra.dat"), b"data", 0o644);
    failed(checkout.resolve("programs/tool/extra.dat"), "not a declared member");
    failed(checkout.resolve("programs/wasm64/tool/tool.wasm"), "resolver artifacts for wasm64");
    failed(checkout.resolve("programs/library/x.dat"), "declares no program artifacts");
}

#[test]
fn a_flat_name_left_by_an_earlier_layout_is_refused() {
    let checkout = Checkout::new();
    write(&checkout.local().join("programs/wasm32/tool.wasm"), &program(), 0o644);
    failed(checkout.resolve("programs/tool.wasm"), "\"programs/wasm32/tool/tool.wasm\"");
}

#[test]
fn a_link_left_by_a_renamed_output_is_refused() {
    let mut checkout = Checkout::new();
    checkout.install_local("cmd", &cmd());
    checkout.set_packages(&[("cmd", vec![output("new", "bin/new.zip", "new.zip")])]);
    failed(checkout.resolve("programs/cmd.wasm"), "no selected package declares it");
    checkout.install_downloaded("cmd", &cmd());
    fs::remove_file(checkout.local().join("programs/wasm32/cmd.wasm")).unwrap();
    failed(checkout.resolve("programs/cmd.wasm"), "no selected package declares it");
}

#[test]
fn an_earlier_registry_replaces_a_package_and_its_names() {
    let mut checkout = Checkout::new();
    checkout.registries.clear();
    checkout.add_registry("first", &[("tool", tool())], &["cmd"], KEY);
    checkout.add_registry("second", &[("cmd", cmd())], &[], KEY);
    write(&checkout.local().join("programs/wasm32/cmd.wasm"), &program(), 0o644);
    failed(checkout.resolve("programs/cmd.wasm"), "an earlier registry replaces");
}

#[test]
fn a_cache_key_is_computed_only_to_check_a_build() {
    let checkout = Checkout::new();
    let keyless = || {
        Ok(ProgramRegistry {
            roots: checkout.registries.iter().map(|(root, _)| root.clone()).collect(),
            cache_key: Box::new(|name, _| Err(format!("asked for the key of {name}"))),
        })
    };
    let resolver = Resolver::new(checkout.environment(false), keyless);
    missing(resolver.resolve(TOOL[0]));
    checkout.write_cmd_receipt();
    resolver.resolve("programs/cmd.wasm").unwrap();
    checkout.install_downloaded("tool", &tool());
    let resolver = Resolver::new(checkout.environment(false), keyless);
    failed(resolver.resolve(TOOL[0]), "asked for the key of tool");
}

#[test]
fn the_registry_is_read_once_and_only_for_programs() {
    let checkout = Checkout::new();
    write(&checkout.local().join("kernel.wasm"), &kernel(), 0o644);
    let reads = Cell::new(0);
    let resolver = Resolver::new(checkout.environment(false), || {
        reads.set(reads.get() + 1);
        Err("no registry".into())
    });
    resolver.resolve("kernel.wasm").unwrap();
    assert_eq!(reads.get(), 0);
    failed(resolver.resolve("programs/cmd.wasm"), "no registry");
    failed(resolver.resolve(TOOL[0]), "no registry");
    assert_eq!(reads.get(), 1);
}

// Lazy addresses

#[test]
fn a_lazy_address_is_served_like_the_artifact_it_names() {
    let checkout = Checkout::new();
    let build = checkout.install_downloaded("tool", &tool());
    let resolver = checkout.resolver();
    let lazy = |url: &str| resolver.resolve_lazy(url).map(|artifact| artifact.path);
    assert_eq!(lazy("kandelo-lazy:programs/tool/helper.zip").unwrap(), build.join("support/helper.zip"));
    assert_eq!(lazy("/binaries/programs/tool/share%2Ftool.dat").unwrap(), build.join("share/tool.dat"));
    // Nothing carries these, so they stay paths in the repository.
    assert_eq!(lazy("binaries/none.dat").unwrap(), checkout.repo.join("binaries/none.dat"));
    assert_eq!(lazy("/assets/x.bin").unwrap(), checkout.repo.join("assets/x.bin"));
    failed(lazy("binaries/../../secret"), "inside the repository root");

    write(&checkout.local().join("programs/wasm32/bad.wasm"), b"broken", 0o644);
    failed(lazy("binaries/programs/bad.wasm"), "rejected by artifact policy");
}

// The source-only tree

#[test]
fn the_source_only_policy_serves_only_the_receipt() {
    let checkout = Checkout::new();
    checkout.write_cmd_receipt();
    checkout.install_downloaded("tool", &tool());
    let resolver = checkout.strict();
    let answer = resolver.resolve("programs/cmd.wasm").unwrap();
    assert_eq!(answer.path, checkout.source_only().join("programs/wasm32/cmd.wasm"));
    assert_eq!(answer.receipt.unwrap().size, program().len() as u64);
    resolver.resolve("kernel.wasm").unwrap();
    missing(resolver.resolve(TOOL[0]));
    assert_eq!(resolver.packages().unwrap(), [("cmd".to_string(), "wasm32".to_string())]);
    resolver.resolve_package("cmd", "wasm32").unwrap();
}

#[test]
fn the_receipt_vouches_for_a_package_under_the_default_policy() {
    let checkout = Checkout::new();
    let build = checkout.install_downloaded("cmd", &cmd());
    let mut receipt = checkout.write_cmd_receipt();
    let own = checkout.source_only().join("programs/wasm32/cmd.wasm");
    assert_eq!(checkout.resolve("programs/cmd.wasm").unwrap(), own);

    // Without a receipt that names it, a file there is only a copy.
    receipt.nodes.retain(|node| node.node.name == "kernel");
    receipt.projection = index(&[], KEY);
    checkout.save_receipt(&receipt);
    assert_eq!(checkout.resolve("programs/cmd.wasm").unwrap(), build.join("bin/cmd.wasm"));
}

#[test]
fn a_file_that_differs_from_the_receipt_is_refused_alone() {
    let path = "programs/wasm32/cmd.wasm";
    let damage: [(&str, fn(&Path)); 4] = [
        ("sha256 is", |file| {
            let mut bytes = fs::read(file).unwrap();
            *bytes.last_mut().unwrap() ^= 1;
            fs::write(file, bytes).unwrap();
        }),
        ("size is", |file| fs::write(file, b"short").unwrap()),
        ("mode is", |file| fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap()),
        ("invalid", |file| {
            let moved = file.with_extension("moved");
            fs::rename(file, &moved).unwrap();
            symlink(moved, file).unwrap();
        }),
    ];
    for (expected, damage) in damage {
        let checkout = Checkout::new();
        checkout.write_cmd_receipt();
        damage(&checkout.source_only().join(path));
        let resolver = checkout.strict();
        failed(resolver.resolve(path), expected);
        resolver.resolve("kernel.wasm").unwrap();
    }
}

#[test]
fn a_file_the_receipt_lists_is_still_judged() {
    let checkout = Checkout::new();
    let stale = wasm(ABI_VERSION - 1, &["__abi_version", "_start"]);
    checkout.write_receipt(
        &[("cmd", cmd())],
        &[("cmd", "programs/wasm32/cmd.wasm", "bin/cmd.wasm", stale, 0o755)],
    );
    failed(checkout.strict().resolve("programs/cmd.wasm"), "rejected by artifact policy");
}

#[test]
fn a_receipt_that_does_not_add_up_is_refused_whole() {
    type Edit = fn(&mut SourceOnlyReceipt);
    let edits: [(&str, Edit); 11] = [
        ("expected kandelo-source-only", |receipt| receipt.format = "other".into()),
        ("exact package/dependency identity set", |receipt| {
            let extra = receipt.projection.identities["cmd"].clone();
            receipt.projection.identities.insert("extra".into(), extra);
        }),
        ("uniquely sorted", |receipt| receipt.nodes.reverse()),
        ("does not match the projection identity", |receipt| {
            receipt.nodes[0].cache_key_sha256 = digest('9');
        }),
        ("1:1 materialization", |receipt| receipt.nodes[0].members.clear()),
        ("1:1 materialization", |receipt| {
            receipt.nodes[0].members[0].source_artifact = "bin/other.wasm".into();
        }),
        ("has no node", |receipt| drop(receipt.nodes.remove(0))),
        ("neither a program", |receipt| receipt.nodes[1].node.name = "stranger".into()),
        ("neither a program", |receipt| {
            receipt.nodes[1].members[0].mirror_path = "programs/wasm32/kernel.wasm".into();
        }),
        ("malformed", |receipt| receipt.nodes[1].members[0].mirror_path = "../kernel.wasm".into()),
        ("malformed", |receipt| receipt.nodes[1].members[0].size = MEMBER_LIMIT + 1),
    ];
    for (expected, edit) in edits {
        let checkout = Checkout::new();
        let mut receipt = checkout.write_cmd_receipt();
        edit(&mut receipt);
        checkout.save_receipt(&receipt);
        failed(checkout.strict().resolve("kernel.wasm"), expected);
    }

    let checkout = Checkout::new();
    checkout.write_cmd_receipt();
    let path = checkout.source_only().join(RECEIPT_PATH);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    failed(checkout.strict().resolve("kernel.wasm"), "expected 644");
    write(&path, b"{\"unknown\": 1}", 0o644);
    failed(checkout.strict().resolve("kernel.wasm"), "Invalid source-only projection");
}

#[test]
fn a_known_standalone_module_may_sit_at_the_root() {
    let checkout = Checkout::new();
    let mut receipt = checkout.write_receipt(&[], &[]);
    let mut module = receipt.nodes[0].clone();
    module.node.name = "image-module".into();
    module.members[0].mirror_path = "image_module32.wasm".into();
    fs::copy(checkout.source_only().join("kernel.wasm"), checkout.source_only().join("image_module32.wasm")).unwrap();
    receipt.nodes.insert(0, module);
    checkout.save_receipt(&receipt);
    checkout.strict().resolve("image_module32.wasm").unwrap();
}

// Retained originals

const ORIGINAL: &str = "originals/cmd.wasm";

fn cmd_with_original() -> Vec<ProgramPackageProjectionMember> {
    let mut members = cmd();
    members[0].original_wasm = Some(ORIGINAL.into());
    members
}

fn companion(key: char) -> String {
    format!("programs/wasm32/.originals/cmd/{}/{ORIGINAL}", digest(key))
}

#[test]
fn an_original_comes_from_the_build_that_supplied_the_program() {
    let mut checkout = Checkout::new();
    checkout.set_packages(&[("cmd", cmd_with_original())]);
    let build = checkout.install_downloaded("cmd", &cmd());
    let original = write(&build.join(ORIGINAL), b"original", 0o444);

    let resolver = checkout.resolver();
    let executable = resolver.resolve("programs/cmd.wasm").unwrap().path;
    let found = resolver.original("programs/cmd.wasm", "cmd", &executable).unwrap().unwrap();
    assert_eq!((&found.path, found.mode, found.size), (&original, 0o444, 8));
    assert_eq!(found.rel_path, companion(KEY));
    assert_eq!(resolver.resolve(&companion(KEY)).unwrap().path, original);
    let lazy = format!("kandelo-lazy:{}", companion(KEY));
    assert_eq!(resolver.resolve_lazy(&lazy).unwrap().path, original);
    assert_eq!(resolver.resolve_package("cmd", "wasm32").unwrap(), [original.clone(), executable.clone()]);
    failed(resolver.resolve(&companion(OTHER_KEY)), "not owned by the selected package generation");
    failed(resolver.resolve(&format!("{}/extra", companion(KEY))), "not owned by the selected");
    assert!(resolver.original("programs/cmd.wasm", "tool", &executable).is_err());

    let stranger = write(&checkout.cached("cmd", OTHER_KEY).join("bin/cmd.wasm"), &program(), 0o644);
    assert!(resolver.original("programs/cmd.wasm", "cmd", &stranger).is_err());
    fs::set_permissions(&original, fs::Permissions::from_mode(0o644)).unwrap();
    failed(checkout.resolve(&companion(KEY)), "read-only");

    // With a receipt in front, the receipt's own original is the one.
    let files = [
        ("cmd", "programs/wasm32/cmd.wasm", "bin/cmd.wasm", program(), 0o755),
        ("cmd", &companion(OTHER_KEY), ORIGINAL, b"original".to_vec(), 0o444),
    ];
    checkout.write_receipt(&[("cmd", cmd_with_original())], &files);
    let own = checkout.source_only().join(companion(OTHER_KEY));
    assert_eq!(checkout.resolve(&companion(OTHER_KEY)).unwrap(), own);
    failed(checkout.resolve(&companion(KEY)), "not owned by the selected package generation");

    let strict = checkout.strict();
    let executable = strict.resolve("programs/cmd.wasm").unwrap().path;
    assert_eq!(strict.original("programs/cmd.wasm", "cmd", &executable).unwrap().unwrap().path, own);
    assert!(strict.original("programs/cmd.wasm", "tool", &executable).is_err());
    let stale = write(&checkout.repo.join("stale.wasm"), b"stale", 0o644);
    assert!(strict.original("programs/cmd.wasm", "cmd", &stale).unwrap_err().contains("differs"));
}

#[test]
fn a_package_without_an_original_has_none() {
    let checkout = Checkout::new();
    let build = checkout.install_downloaded("cmd", &cmd());
    let executable = build.join("bin/cmd.wasm");
    assert_eq!(checkout.resolver().original("programs/cmd.wasm", "cmd", &executable), Ok(None));
}

#[test]
fn a_missing_original_is_not_replaced_by_a_file_of_that_name() {
    let mut checkout = Checkout::new();
    checkout.set_packages(&[("cmd", cmd_with_original())]);
    write(&checkout.downloaded().join(companion(KEY)), b"original", 0o444);
    let answer = checkout.resolver().resolve_lazy(&format!("binaries/{}", companion(KEY)));
    failed(answer, "failed to resolve");
}
