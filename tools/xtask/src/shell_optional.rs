//! Optional shell packages: bundles the standard shell never carries but a
//! build may add when a developer names one.
//!
//! `packages/registry/shell/optional-packages.json` is the one list. Each
//! entry names a package, how the shell composer installs it (a lazy archive
//! installed like one in the shell manifest), and the shell packages it needs
//! at run time (`requires`). `groups` names sets of entries, such as
//! `compilers-extra`.
//!
//! Two builds consume it:
//!
//! - a partial shell (`xtask partial-image shell <name|group>...`) carries a
//!   named optional package like any other selected package;
//! - a full build (`xtask local-build ... --with-package <name>` or
//!   `--with-package-group <group>`) composes the standard shell plus the
//!   named packages. The engine does that through a generated `shell` recipe
//!   ([`write_extended_shell_recipe`]) that shadows the registry's: the
//!   standard recipe with the optional packages added to `depends_on` and the
//!   build pointed at a wrapper naming them. The generated recipe therefore
//!   has its own cache key, every image built on it gets its own key too, and
//!   the composer (`xtask vfs-image build-shell --optional-packages`) records
//!   the additions in the image metadata (`optionalPackages`). Without the
//!   flags nothing is generated and the standard shell is built exactly as
//!   before.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::build_deps::Registry;

/// The one list of optional shell packages and their groups.
pub(crate) const OPTIONAL_PACKAGES: &str = "packages/registry/shell/optional-packages.json";
const SHELL_MANIFEST: &str = "packages/registry/shell/package.toml";
const SHELL_BUILD: &str = "packages/registry/shell/build.toml";
/// Where a full build's generated `shell` recipes live, one registry root per
/// set of optional packages: `<EXTENSION_DIR>/registry-<digest>/shell/`.
pub(crate) const EXTENSION_DIR: &str = "local-binaries/shell-extension";
const WRAPPER_NAME: &str = "build-extended-shell.sh";

const NAME_PATTERN: &str = "^[a-z0-9][a-z0-9._-]*$";

pub(crate) fn is_name(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// One optional package and the install declaration the shell composer uses.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OptionalPackage {
    pub(crate) name: String,
    role: String,
    pub(crate) id: String,
    pub(crate) resolver_path: String,
    pub(crate) mount_prefix: String,
    pub(crate) requires: BTreeSet<String>,
}

/// The parsed list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OptionalPackages {
    /// Each optional package, in the file's order.
    pub specs: Vec<OptionalPackage>,
    /// Each group and its member packages, in the file's order.
    pub groups: BTreeMap<String, Vec<String>>,
}

impl OptionalPackages {
    /// Read the list from the repository.
    pub(crate) fn read(repo: &Path) -> Result<Self, String> {
        let path = repo.join(OPTIONAL_PACKAGES);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        Self::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Parse and check the list: each entry's install fields, the names and
    /// requirements xtask acts on, and the groups.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Document {
            schema: u32,
            packages: Vec<OptionalPackage>,
            #[serde(default)]
            groups: BTreeMap<String, Vec<String>>,
        }

        let document: Document =
            serde_json::from_str(text).map_err(|error| format!("parse: {error}"))?;
        if document.schema != 1 {
            return Err("unsupported optional package schema".into());
        }
        let mut seen = BTreeSet::new();
        for package in &document.packages {
            let name = &package.name;
            let flat_zip = package
                .resolver_path
                .strip_prefix("programs/wasm32/")
                .is_some_and(|name| !name.contains('/') && name.ends_with(".zip"));
            if !is_name(name)
                || !is_name(&package.id)
                || package.role != "lazy-archive"
                || !flat_zip
                || !package.mount_prefix.ends_with('/')
                || [&package.resolver_path, &package.mount_prefix]
                    .iter()
                    .any(|field| field.is_empty() || field.chars().any(char::is_whitespace))
            {
                return Err(format!("invalid optional archive for {name}"));
            }
            if let Some(dep) = package.requires.iter().find(|dep| !is_name(dep)) {
                return Err(format!("{name} requires {dep:?}, which is not a package name"));
            }
            if !seen.insert(name.as_str()) {
                return Err(format!("lists {name} twice"));
            }
        }
        for (group, members) in &document.groups {
            if !is_name(group) {
                return Err(format!("group name {group:?} does not match {NAME_PATTERN}"));
            }
            if seen.contains(group.as_str()) {
                return Err(format!("group {group} has the name of an optional package"));
            }
            if members.is_empty() {
                return Err(format!("group {group} must list one or more packages"));
            }
            if let Some(member) = members.iter().find(|member| !seen.contains(member.as_str())) {
                return Err(format!("group {group} lists {member}, which is not an optional package"));
            }
            if members.iter().collect::<BTreeSet<_>>().len() != members.len() {
                return Err(format!("group {group} lists a package twice"));
            }
        }
        Ok(Self {
            specs: document.packages,
            groups: document.groups,
        })
    }

    /// Fail if an optional package is also a shell package: it would then be
    /// both in and out of the standard shell.
    pub(crate) fn require_outside_shell(&self, is_shell_package: impl Fn(&str) -> bool) -> Result<(), String> {
        match self.specs.iter().find(|spec| is_shell_package(&spec.name)) {
            Some(spec) => Err(format!(
                "{} is both a shell dependency ({SHELL_MANIFEST}) and optional ({OPTIONAL_PACKAGES})",
                spec.name
            )),
            None => Ok(()),
        }
    }

    /// Each optional package and the shell packages it requires at run time.
    pub(crate) fn requirements(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.specs
            .iter()
            .map(|spec| (spec.name.clone(), spec.requires.clone()))
            .collect()
    }

    /// The optional packages `packages` and `groups` name, sorted. Every name
    /// must be listed, so a typo fails instead of building the standard shell.
    pub(crate) fn expand(&self, packages: &[String], groups: &[String]) -> Result<BTreeSet<String>, String> {
        let mut selected = BTreeSet::new();
        let mut unknown = Vec::new();
        for name in packages {
            if self.specs.iter().any(|spec| &spec.name == name) {
                selected.insert(name.clone());
            } else {
                unknown.push(format!("package {name:?}"));
            }
        }
        for group in groups {
            match self.groups.get(group) {
                Some(members) => selected.extend(members.iter().cloned()),
                None => unknown.push(format!("group {group:?}")),
            }
        }
        if unknown.is_empty() {
            return Ok(selected);
        }
        Err(format!(
            "unknown optional shell {}.\n\
             Optional packages: {}\n\
             Groups: {}\n\
             Both are declared in {OPTIONAL_PACKAGES}.",
            unknown.join(", "),
            self.specs.iter().map(|spec| spec.name.as_str()).collect::<Vec<_>>().join(", "),
            if self.groups.is_empty() {
                "(none)".to_string()
            } else {
                self.groups.keys().cloned().collect::<Vec<_>>().join(", ")
            },
        ))
    }
}

/// `--with-package <name>` and `--with-package-group <group>` as given, in
/// order. Both repeat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct OptionalPackageFlags {
    pub packages: Vec<String>,
    pub groups: Vec<String>,
}

impl OptionalPackageFlags {
    pub(crate) fn is_empty(&self) -> bool {
        self.packages.is_empty() && self.groups.is_empty()
    }

    /// Take the flags out of `args`, leaving every other argument in order.
    pub(crate) fn take(args: &[String]) -> Result<(Self, Vec<String>), String> {
        let mut flags = Self::default();
        let mut rest = Vec::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag == "--with-package" || flag == "--with-package-group" => {
                    (flag, Some(value.to_string()))
                }
                _ => (arg.as_str(), None),
            };
            let target = match flag {
                "--with-package" => &mut flags.packages,
                "--with-package-group" => &mut flags.groups,
                _ => {
                    rest.push(arg.clone());
                    continue;
                }
            };
            let value = match inline {
                Some(value) => value,
                None => iter.next().cloned().ok_or_else(|| format!("{flag} requires a value"))?,
            };
            if !is_name(&value) {
                return Err(format!("{flag} value {value:?} does not match {NAME_PATTERN}"));
            }
            target.push(value);
        }
        Ok((flags, rest))
    }

    /// The named optional packages, checked against the repository's list.
    pub(crate) fn resolve(&self, repo: &Path) -> Result<BTreeSet<String>, String> {
        if self.is_empty() {
            return Ok(BTreeSet::new());
        }
        OptionalPackages::read(repo)?.expand(&self.packages, &self.groups)
    }

    /// The flags again, one `--with-package` per resolved package: what a
    /// child process is handed so it plans the same graph.
    pub(crate) fn args_for(packages: &BTreeSet<String>) -> Vec<String> {
        packages
            .iter()
            .flat_map(|name| ["--with-package".to_string(), name.clone()])
            .collect()
    }
}

/// The registry root of the generated recipe for `packages`, relative to the
/// repository. The digest keeps one set's recipe from replacing another's
/// while a build reads it.
pub(crate) fn extension_root_rel(packages: &BTreeSet<String>) -> String {
    let mut hash = Sha256::new();
    for name in packages {
        hash.update(name.as_bytes());
        hash.update([0]);
    }
    let digest = format!("{:x}", hash.finalize());
    format!("{EXTENSION_DIR}/registry-{}", &digest[..16])
}

/// The generated wrapper: the canonical recipe with the packages named.
fn wrapper_script(packages: &BTreeSet<String>) -> String {
    let mut script = String::from(
        "#!/usr/bin/env bash\n\
         # Generated by `xtask local-build --with-package`: the standard shell recipe\n\
         # with the optional packages below added (packages/registry/shell/\n\
         # optional-packages.json). Its text is part of the recipe's cache key.\n\
         set -euo pipefail\n\
         here=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")\" && pwd -P)\"\n\
         repo=\"$(cd \"$here/../../../..\" && pwd -P)\"\n\
         # The resolver seals a recipe to the registry root that owns it. The\n\
         # shell composer reads its members' runtime-file metadata, and those\n\
         # members live in the main registry, so restore the search path this\n\
         # build was configured with: this root, then the main registry.\n\
         export WASM_POSIX_DEPS_REGISTRY=\"$(dirname \"$here\"):$repo/packages/registry\"\n\
         exec bash \"$repo/packages/registry/shell/build-shell.sh\"",
    );
    for name in packages {
        script.push_str(" \\\n    --with-package ");
        script.push_str(name);
    }
    script.push('\n');
    script
}

/// The generated `package.toml` and `build.toml`: the canonical recipe with
/// the optional packages (at the registry's current versions) added to
/// `depends_on` and both script paths pointed at the wrapper.
pub(crate) fn extended_shell_manifests(
    shell_manifest: &str,
    shell_build: &str,
    optional_specs: &[String],
    script_path: &str,
) -> Result<(String, String), String> {
    let mut manifest: toml_edit::DocumentMut = shell_manifest
        .parse()
        .map_err(|error| format!("parse {SHELL_MANIFEST}: {error}"))?;
    let deps = manifest
        .get_mut("depends_on")
        .and_then(|deps| deps.as_array_mut())
        .ok_or_else(|| format!("{SHELL_MANIFEST} has no depends_on array"))?;
    for spec in optional_specs {
        deps.push(spec.as_str());
    }
    if manifest.get("build").is_some() {
        manifest["build"]["script_path"] = toml_edit::value(script_path);
    }
    let mut build: toml_edit::DocumentMut = shell_build
        .parse()
        .map_err(|error| format!("parse {SHELL_BUILD}: {error}"))?;
    build["script_path"] = toml_edit::value(script_path);
    Ok((manifest.to_string(), build.to_string()))
}

/// Every file of the generated recipe for `packages`, by path relative to its
/// `shell/` directory.
fn extended_shell_files(
    repo: &Path,
    registry: &Registry,
    packages: &BTreeSet<String>,
) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    let read = |rel: &str| {
        std::fs::read_to_string(repo.join(rel)).map_err(|error| format!("read {rel}: {error}"))
    };
    let shell_packages: BTreeSet<String> =
        registry.load("shell")?.depends_on.iter().map(|dep| dep.name.clone()).collect();
    let list = OptionalPackages::read(repo)?;
    list.require_outside_shell(|name| shell_packages.contains(name))?;
    let requirements = list.requirements();
    let mut specs = Vec::new();
    for name in packages {
        let requires = requirements
            .get(name)
            .ok_or_else(|| format!("{name} is not an optional shell package ({OPTIONAL_PACKAGES})"))?;
        // The standard shell carries what every optional package requires;
        // a requirement outside it is a defect in the list, not the request.
        if let Some(missing) = requires.iter().find(|dep| !shell_packages.contains(*dep)) {
            return Err(format!("{name} requires {missing}, which is not a shell package ({OPTIONAL_PACKAGES})"));
        }
        specs.push(format!("{name}@{}", registry.load(name)?.version));
    }
    let script_path = format!("{}/shell/{WRAPPER_NAME}", extension_root_rel(packages));
    let (manifest, build) = extended_shell_manifests(&read(SHELL_MANIFEST)?, &read(SHELL_BUILD)?, &specs, &script_path)?;
    let mut files = BTreeMap::new();
    files.insert(PathBuf::from("package.toml"), manifest.into_bytes());
    files.insert(PathBuf::from("build.toml"), build.into_bytes());
    files.insert(PathBuf::from(WRAPPER_NAME), wrapper_script(packages).into_bytes());
    // The shell's own build inputs (`packages/registry/shell/...`) resolve
    // against whichever registry root provides `shell`, so this root carries
    // them too: byte copies, hashed exactly as the canonical ones are.
    let build_inputs: toml::Value = read(SHELL_BUILD)?
        .parse()
        .map_err(|error| format!("parse {SHELL_BUILD}: {error}"))?;
    for input in build_inputs
        .get("inputs")
        .and_then(|inputs| inputs.as_array())
        .into_iter()
        .flatten()
        .filter_map(|input| input.as_str())
    {
        let Some(relative) = input.strip_prefix("packages/registry/shell/") else { continue };
        let bytes = std::fs::read(repo.join(input)).map_err(|error| format!("read {input}: {error}"))?;
        files.insert(PathBuf::from(relative), bytes);
    }
    Ok(files)
}

/// Write (or confirm) the generated recipe for `packages` and return its
/// registry root. A file is rewritten only when its bytes differ, so a build
/// reading the recipe never sees it change; an unexpected file in the
/// recipe's directory is an error, not something to delete.
pub(crate) fn write_extended_shell_recipe(
    repo: &Path,
    registry: &Registry,
    packages: &BTreeSet<String>,
) -> Result<PathBuf, String> {
    let root = repo.join(extension_root_rel(packages));
    let dir = root.join("shell");
    let files = extended_shell_files(repo, registry, packages)?;
    for (relative, bytes) in &files {
        let path = dir.join(relative);
        if std::fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
        let staged = path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&staged, bytes).map_err(|error| format!("write {}: {error}", staged.display()))?;
        std::fs::rename(&staged, &path).map_err(|error| format!("rename {}: {error}", path.display()))?;
    }
    require_only_files(&dir, &dir, &files)?;
    Ok(root)
}

fn require_only_files(base: &Path, dir: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))? {
        let path = entry.map_err(|error| format!("read {}: {error}", dir.display()))?.path();
        if path.is_dir() {
            require_only_files(base, &path, files)?;
        } else if !files.contains_key(path.strip_prefix(base).unwrap_or(&path)) {
            return Err(format!(
                "{} is not part of the generated shell recipe; remove {} and build again",
                path.display(),
                base.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn entry(name: &str, requires: &[&str]) -> String {
        format!(
            r#"{{"name": "{name}", "role": "lazy-archive", "id": "{name}",
                "resolverPath": "programs/wasm32/{name}.zip", "mountPrefix": "/usr/",
                "requires": {requires:?}}}"#
        )
    }

    fn document(groups: &str) -> String {
        format!(
            r#"{{"schema": 1, "packages": [{}, {}]{groups}}}"#,
            entry("zig-bundle", &["sdk"]),
            entry("flang-bundle", &[]),
        )
    }

    const GROUPS: &str = r#", "groups": {"compilers": ["zig-bundle", "flang-bundle"]}"#;

    #[test]
    fn parses_packages_and_groups() {
        let list = OptionalPackages::parse(&document(GROUPS)).unwrap();
        assert_eq!(list.requirements()["zig-bundle"], ["sdk".to_string()].into());
        assert_eq!(list.specs[1].resolver_path, "programs/wasm32/flang-bundle.zip");
        assert_eq!(list.groups["compilers"], strings(&["zig-bundle", "flang-bundle"]));
        assert!(OptionalPackages::parse(&document("")).unwrap().groups.is_empty());
    }

    #[test]
    fn rejects_malformed_lists() {
        let a = entry("a", &[]);
        for bad in [
            r#"{"schema": 2, "packages": []}"#.to_string(),
            r#"{"schema": 1}"#.to_string(),
            r#"{"schema": 1, "packages": [], "extra": 1}"#.to_string(),
            format!(r#"{{"schema": 1, "packages": [{a}, {a}]}}"#),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, entry("A", &[])),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, entry("a", &["Not A Name"])),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, a.replace("lazy-archive", "eager")),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, a.replace("programs/wasm32/a.zip", "programs/a.zip")),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, a.replace(r#""requires""#, r#""requiredMember": "bin/a", "requires""#)),
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, a.replace(r#""id": "a","#, "")),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": {{"g": []}}}}"#),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": {{"g": ["b"]}}}}"#),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": {{"g": ["a", "a"]}}}}"#),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": {{"a": ["a"]}}}}"#),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": {{"G": ["a"]}}}}"#),
            format!(r#"{{"schema": 1, "packages": [{a}], "groups": ["a"]}}"#),
        ] {
            assert!(OptionalPackages::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refuses_a_package_that_is_also_in_the_shell() {
        let list = OptionalPackages::parse(&document("")).unwrap();
        assert!(list.require_outside_shell(|name| name == "sdk").is_ok());
        let error = list.require_outside_shell(|name| name == "zig-bundle").unwrap_err();
        assert!(error.contains("zig-bundle is both a shell dependency"), "{error}");
    }

    #[test]
    fn expands_names_and_groups() {
        let list = OptionalPackages::parse(&document(GROUPS)).unwrap();
        assert_eq!(
            list.expand(&strings(&["flang-bundle"]), &strings(&["compilers"])).unwrap(),
            ["flang-bundle".to_string(), "zig-bundle".to_string()].into()
        );
        assert!(list.expand(&[], &[]).unwrap().is_empty());
    }

    #[test]
    fn rejects_unknown_names_and_groups() {
        let list = OptionalPackages::parse(&document(GROUPS)).unwrap();
        let error = list.expand(&strings(&["nope"]), &strings(&["compilers", "everything"])).unwrap_err();
        assert!(error.contains("package \"nope\""), "{error}");
        assert!(error.contains("group \"everything\""), "{error}");
        assert!(error.contains("Groups: compilers"), "{error}");
        assert!(error.contains(OPTIONAL_PACKAGES), "{error}");
        // A group is not a package and a package is not a group.
        assert!(list.expand(&strings(&["compilers"]), &[]).is_err());
        assert!(list.expand(&[], &strings(&["zig-bundle"])).is_err());
    }

    #[test]
    fn takes_repeated_flags_and_leaves_the_rest() {
        let (flags, rest) = OptionalPackageFlags::take(&strings(&[
            "--jobs", "4", "--with-package", "zig-bundle", "--with-package-group=compilers",
            "--with-package=flang-bundle", "--product", "all",
        ]))
        .unwrap();
        assert_eq!(flags.packages, strings(&["zig-bundle", "flang-bundle"]));
        assert_eq!(flags.groups, strings(&["compilers"]));
        assert_eq!(rest, strings(&["--jobs", "4", "--product", "all"]));
        assert!(OptionalPackageFlags::take(&strings(&["--with-package"])).is_err());
        assert!(OptionalPackageFlags::take(&strings(&["--with-package-group", "Bad Name"])).is_err());
        let (none, rest) = OptionalPackageFlags::take(&strings(&["--json"])).unwrap();
        assert!(none.is_empty());
        assert_eq!(rest, strings(&["--json"]));
    }

    #[test]
    fn hands_children_one_flag_per_package() {
        let packages: BTreeSet<String> = ["b".to_string(), "a".to_string()].into();
        assert_eq!(
            OptionalPackageFlags::args_for(&packages),
            strings(&["--with-package", "a", "--with-package", "b"])
        );
    }

    #[test]
    fn names_one_recipe_root_per_set() {
        let one: BTreeSet<String> = ["a".to_string()].into();
        let two: BTreeSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_ne!(extension_root_rel(&one), extension_root_rel(&two));
        assert_eq!(extension_root_rel(&two), extension_root_rel(&two.clone()));
        assert!(extension_root_rel(&one).starts_with(&format!("{EXTENSION_DIR}/registry-")));
    }

    #[test]
    fn extends_the_standard_recipe() {
        let manifest = "kind = \"program\"\nname = \"shell\"\ndepends_on = [\n  \"rootfs@0.1.0\",\n]\n\n[build]\nscript_path = \"packages/registry/shell/build-shell.sh\"\n";
        let build = "script_path = \"packages/registry/shell/build-shell.sh\"\ninputs = []\n";
        let (manifest, build) =
            extended_shell_manifests(manifest, build, &strings(&["zig-bundle@1.0"]), "x/shell/w.sh").unwrap();
        let manifest: toml::Value = manifest.parse().unwrap();
        let deps: Vec<&str> =
            manifest["depends_on"].as_array().unwrap().iter().map(|dep| dep.as_str().unwrap()).collect();
        assert_eq!(deps, ["rootfs@0.1.0", "zig-bundle@1.0"]);
        assert_eq!(manifest["build"]["script_path"].as_str(), Some("x/shell/w.sh"));
        let build: toml::Value = build.parse().unwrap();
        assert_eq!(build["script_path"].as_str(), Some("x/shell/w.sh"));
    }

    #[test]
    fn wrapper_names_each_package() {
        let packages: BTreeSet<String> = ["zig-bundle".to_string(), "d-bundle".to_string()].into();
        let script = wrapper_script(&packages);
        assert!(script.contains("--with-package d-bundle \\\n    --with-package zig-bundle\n"), "{script}");
        assert!(script.contains("packages/registry/shell/build-shell.sh"));
    }

    #[test]
    fn reads_the_real_list() {
        let repo = crate::repo_root();
        let list = OptionalPackages::read(&repo).unwrap();
        let registry = crate::build_deps::Registry { roots: vec![repo.join("packages/registry")] };
        let shell_packages: BTreeSet<String> =
            registry.load("shell").unwrap().depends_on.iter().map(|dep| dep.name.clone()).collect();
        list.require_outside_shell(|name| shell_packages.contains(name)).unwrap();
        for (name, requires) in list.requirements() {
            assert!(registry.find(&name).is_some(), "{name} is not a registry package");
            for dep in requires {
                assert!(shell_packages.contains(&dep), "{name} requires {dep}, which is not a shell package");
            }
        }
        assert_eq!(
            list.groups["compilers-extra"].iter().cloned().collect::<BTreeSet<_>>(),
            ["d-browser-bundle", "flang-browser-bundle", "swift-browser-bundle", "zig-browser-bundle"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
    }

    #[test]
    fn optional_archives_do_not_collide_with_the_shell_manifest_archives() {
        let repo = crate::repo_root();
        let list = OptionalPackages::read(&repo).unwrap();
        let manifest = repo.join("images/vfs/manifests/shell/shell.kandelo-manifest");
        let report =
            crate::vfs_image_build::entries::report(manifest.to_str().unwrap(), Some("*")).unwrap();
        let archives: Vec<&serde_json::Value> = report["stages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|stage| stage["entries"].as_array().unwrap())
            .filter(|entry| entry["kind"] == "lazy-archive")
            .collect();
        assert!(
            !archives.is_empty(),
            "the shell manifest declares no lazy archives"
        );
        let field = |key: &str| -> BTreeSet<&str> {
            archives
                .iter()
                .filter_map(|entry| entry[key].as_str())
                .collect()
        };
        let (ids, urls) = (field("id"), field("url"));
        for spec in &list.specs {
            assert!(
                !ids.contains(spec.id.as_str()),
                "{}: id {} is also a shell archive id",
                spec.name,
                spec.id
            );
            let url = format!("kandelo-lazy:{}", spec.resolver_path);
            assert!(
                !urls.contains(url.as_str()),
                "{}: {url} is also a shell archive",
                spec.name
            );
        }
    }
}
