//! Optional shell packages: bundles the standard shell never carries but a
//! build may add when a developer names one.
//!
//! `packages/registry/shell/optional-packages.json` is the one list. Each
//! entry names a package, how the shell composer installs it (a lazy archive
//! installed like one in the shell manifest), and the shell packages it needs
//! at run time (`requires`). `groups` names sets of entries, such as
//! `compilers-extra`.
//!
//! A partial shell (`xtask partial-image shell <name>...`) carries a named
//! optional package like any other selected package. The shell composer
//! (`xtask vfs-image build-shell --optional-packages <name,...>`) can also
//! add them to the standard shell; only such an image records them in its
//! metadata (`optionalPackages`), and without them the standard shell is
//! composed exactly as before.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The one list of optional shell packages and their groups.
pub(crate) const OPTIONAL_PACKAGES: &str = "packages/registry/shell/optional-packages.json";
const SHELL_MANIFEST: &str = "packages/registry/shell/package.toml";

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
    pub(crate) required_member: String,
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
                || [&package.resolver_path, &package.mount_prefix, &package.required_member]
                    .iter()
                    .any(|field| field.is_empty() || field.chars().any(char::is_whitespace))
                || package.required_member.starts_with('/')
                || package.required_member.contains(',')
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
                "requiredMember": "bin/{name}", "requires": {requires:?}}}"#
        )
    }

    fn document(groups: &str) -> String {
        format!(
            r#"{{"schema": 1, "packages": [{}, {}]{groups}}}"#,
            entry("zig-bundle", &["sdk"]),
            entry("flang-bundle", &[]),
        )
    }

    #[test]
    fn parses_packages_and_groups() {
        let list = OptionalPackages::parse(&document(r#", "groups": {"compilers": ["zig-bundle", "flang-bundle"]}"#)).unwrap();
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
            format!(r#"{{"schema": 1, "packages": [{}]}}"#, a.replace("bin/a", "/bin/a")),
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
}
