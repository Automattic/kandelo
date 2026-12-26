//! The program index: which files each package owns, and the cache key of the
//! build they come from. `xtask` writes it from the package manifests, and the
//! source-only receipt carries one for the packages it holds.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::paths::{ARCHES, is_package_name, is_portable};

pub const PROGRAM_PACKAGE_INDEX_FORMAT: &str = "kandelo-program-packages-v2";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramPackageIndex {
    pub format: String,
    pub identities: BTreeMap<String, ProgramPackageIdentity>,
    pub packages: BTreeMap<String, ProgramPackageProjection>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramPackageIdentity {
    pub manifest_sha256: String,
    pub cache_keys: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramPackageProjection {
    pub manifest_sha256: String,
    pub arches: Vec<String>,
    pub cache_keys: BTreeMap<String, String>,
    pub dependency_closures: BTreeMap<String, Vec<ProgramDependencyIdentity>>,
    pub members: Vec<ProgramPackageProjectionMember>,
    /// The package's declared fictions, absent when it declares none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fictions: Vec<ProgramFictionDeclaration>,
}

/// A declared fiction as the program package index reports it: provenance
/// for whoever installs the package, next to the stamp each linked program
/// carries (`kandelo.fictions`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramFictionDeclaration {
    pub name: String,
    pub reason: String,
    /// `name:key=value,...` as declared, keys sorted.
    pub selection: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramDependencyIdentity {
    pub package_name: String,
    pub manifest_sha256: String,
    pub cache_key: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemberKind {
    Output,
    RuntimeFile,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForkInstrumentation {
    Auto,
    Disabled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProgramPackageProjectionMember {
    pub kind: MemberKind,
    pub source_artifact: String,
    pub mirror_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_instrumentation: Option<ForkInstrumentation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_wasm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// `Some(true)` on a run-time file that is a library's declared side
    /// module or its grouped variant (`[[side_modules]]`). The resolver
    /// exempts only these from the executable-program policy: the loader
    /// judges a side module at `dlopen`. A program's `[[runtime_files]]`
    /// named `.wasm` stays judged as an executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_module: Option<bool>,
}

pub(crate) fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

impl ProgramPackageIndex {
    /// Check an index read from a receipt. Its identities must be exactly the
    /// packages it holds and their dependencies.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.format != PROGRAM_PACKAGE_INDEX_FORMAT {
            return Err(format!("expected {PROGRAM_PACKAGE_INDEX_FORMAT}"));
        }
        for (name, identity) in &self.identities {
            if !is_package_name(name)
                || !is_sha256(&identity.manifest_sha256)
                || !identity.cache_keys.keys().eq(ARCHES)
                || !identity.cache_keys.values().all(|key| is_sha256(key))
            {
                return Err(format!("malformed identity {name:?}"));
            }
        }
        let mut required = BTreeSet::new();
        for (name, package) in &self.packages {
            self.validate_package(name, package)
                .map_err(|detail| format!("package {name:?} {detail}"))?;
            required.insert(name);
            required.extend(
                package.dependency_closures.values().flatten().map(|dep| &dep.package_name),
            );
        }
        if !self.identities.keys().eq(required) {
            return Err("identities must be the exact package/dependency identity set".into());
        }
        Ok(())
    }

    fn validate_package(&self, name: &str, package: &ProgramPackageProjection) -> Result<(), String> {
        let arches = &package.arches;
        if arches.is_empty()
            || !arches.is_sorted_by(|left, right| left < right)
            || !arches.iter().all(|arch| ARCHES.contains(&arch.as_str()))
        {
            return Err("architectures are not a sorted set of known names".into());
        }
        if !package.cache_keys.keys().eq(arches) || !package.dependency_closures.keys().eq(arches) {
            return Err("cache keys or dependencies do not match its architectures".into());
        }
        let is_identity = |name: &str, manifest: &str, arch: &str, key: &str| {
            self.identities.get(name).is_some_and(|identity| {
                identity.manifest_sha256 == manifest
                    && identity.cache_keys.get(arch).is_some_and(|own| own == key)
            })
        };
        for (arch, key) in &package.cache_keys {
            if !is_identity(name, &package.manifest_sha256, arch, key) {
                return Err("does not match its contextual package identity".into());
            }
        }
        for (arch, closure) in &package.dependency_closures {
            let mut seen = BTreeSet::from([name]);
            for dep in closure {
                if !seen.insert(&dep.package_name) {
                    return Err(format!(
                        "dependency closure for {arch} must contain unique dependencies other than itself"
                    ));
                }
                if !is_identity(&dep.package_name, &dep.manifest_sha256, arch, &dep.cache_key) {
                    return Err(format!(
                        "dependency {:?} for {arch} does not match the index's identity",
                        dep.package_name
                    ));
                }
            }
        }
        validate_members(name, &package.members)
    }
}

fn validate_members(package: &str, members: &[ProgramPackageProjectionMember]) -> Result<(), String> {
    let mut artifacts: Vec<&str> = Vec::new();
    let mut mirrors = BTreeSet::new();
    let owned_directory = format!("{package}/");
    for member in members {
        let shape = match member.kind {
            MemberKind::Output => {
                member.output_name.is_some()
                    && member.fork_instrumentation.is_some()
                    && member.original_wasm.as_deref().is_none_or(is_portable)
                    && member.guest_path.is_none()
                    && member.mode.is_none()
                    && member.side_module.is_none()
            }
            MemberKind::RuntimeFile => {
                member.guest_path.as_deref().is_some_and(|path| path.starts_with('/'))
                    && member.mode.is_some_and(|mode| mode <= 0o777)
                    && member.side_module != Some(false)
                    && member.output_name.is_none()
                    && member.fork_instrumentation.is_none()
                    && member.original_wasm.is_none()
            }
        };
        if !shape || !is_portable(&member.source_artifact) || !is_portable(&member.mirror_path) {
            return Err(format!("has a malformed member {:?}", member.mirror_path));
        }
        let placed = if members.len() == 1 {
            !member.mirror_path.contains('/')
        } else {
            member.mirror_path.starts_with(&owned_directory)
        };
        if !placed || artifacts.contains(&member.source_artifact.as_str()) || !mirrors.insert(&member.mirror_path) {
            return Err("members collide or violate the scalar/package-directory layout".into());
        }
        artifacts.push(&member.source_artifact);
    }
    if members.is_empty() {
        return Err("has no members".into());
    }
    for original in members.iter().filter_map(|member| member.original_wasm.as_deref()) {
        let inside = |outer: &str, inner: &str| {
            inner.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        if artifacts.iter().any(|other| inside(other, original) || inside(original, other)) {
            return Err("originalWasm collides with another artifact".into());
        }
        artifacts.push(original);
    }
    Ok(())
}
