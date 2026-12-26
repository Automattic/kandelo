//! The source-only tree and its receipt.
//!
//! The tree holds regular files, so where a file lies proves nothing. The
//! receipt written with it names each file's package, cache key, size and
//! SHA-256, and a file is served only if it still matches.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::index::{ForkInstrumentation, MemberKind, ProgramPackageIndex, is_sha256};
use crate::paths::{ARCHES, is_package_name, is_portable, original_companion};
use crate::policy;

pub const RECEIPT_FORMAT: &str = "kandelo-source-only-program-projection-v1";
pub const RECEIPT_PATH: &str = ".kandelo/source-only-program-projection-v1.json";
pub const RECEIPT_LIMIT: u64 = 16 * 1024 * 1024;
pub const MEMBER_LIMIT: u64 = 512 * 1024 * 1024;

/// Write, execute and special bits, which a retained original never has.
pub(crate) const ORIGINAL_FORBIDDEN_MODE: u32 = 0o7333;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceOnlyReceipt {
    pub format: String,
    pub projection: ProgramPackageIndex,
    pub graph_authority_sha256: String,
    pub nodes: Vec<ReceiptNode>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiptNode {
    pub node: ReceiptNodeIdentity,
    pub manifest_sha256: String,
    pub cache_key_sha256: String,
    pub cache_receipt_sha256: String,
    pub members: Vec<ReceiptMember>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiptNodeIdentity {
    pub kind: String,
    pub name: String,
    pub target_arch: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiptMember {
    pub source_artifact: String,
    pub mirror_path: String,
    pub mode: u32,
    pub size: u64,
    pub sha256: String,
}

/// A module the local build puts at the root of the tree although no registry
/// package owns it.
#[derive(Clone, Debug)]
pub struct StandaloneModule {
    pub name: String,
    pub artifacts: Vec<String>,
}

/// How a receipt's file is judged, from the package that declares it.
#[derive(Clone, Copy, Default)]
struct Role {
    fork: Option<ForkInstrumentation>,
    side_module: bool,
    original: bool,
}

pub(crate) struct LoadedReceipt {
    root: PathBuf,
    receipt: SourceOnlyReceipt,
    /// Node and member position by mirror path.
    owners: HashMap<String, (usize, usize)>,
    roles: Vec<Vec<Role>>,
}

impl LoadedReceipt {
    /// Read the receipt inside `root`, which must be a canonical path.
    pub(crate) fn load(root: &Path, standalone: &[StandaloneModule]) -> Result<Self, String> {
        let path = root.join(RECEIPT_PATH);
        Self::load_from(root, &path, standalone)
            .map_err(|detail| format!("Invalid source-only projection authority {}: {detail}", path.display()))
    }

    fn load_from(root: &Path, path: &Path, standalone: &[StandaloneModule]) -> Result<Self, String> {
        let admit = |file: &Metadata| {
            if file.mode() & 0o7777 != 0o644 {
                return Err(format!("mode is {:o}, expected 644", file.mode() & 0o7777));
            }
            within(file.len(), RECEIPT_LIMIT)
        };
        let (_, bytes) = read_stable(path, admit, true)?;
        let receipt: SourceOnlyReceipt =
            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if receipt.format != RECEIPT_FORMAT || !is_sha256(&receipt.graph_authority_sha256) {
            return Err(format!("expected {RECEIPT_FORMAT}"));
        }
        receipt.projection.validate()?;
        let mut loaded = Self {
            root: root.to_path_buf(),
            roles: Vec::with_capacity(receipt.nodes.len()),
            owners: HashMap::new(),
            receipt,
        };
        loaded.check_nodes(standalone)?;
        loaded.check_paths()?;
        Ok(loaded)
    }

    fn check_nodes(&mut self, standalone: &[StandaloneModule]) -> Result<(), String> {
        let index = &self.receipt.projection;
        let key = |node: &ReceiptNode| (node.node.name.clone(), node.node.target_arch.clone());
        if !self.receipt.nodes.is_sorted_by(|left, right| key(left) < key(right)) {
            return Err("nodes must be uniquely sorted by (name, targetArch)".into());
        }
        for (position, node) in self.receipt.nodes.iter().enumerate() {
            let ReceiptNodeIdentity { kind, name, target_arch } = &node.node;
            let describe = |detail: &str| format!("node {name:?} ({target_arch}) {detail}");
            if kind != "package"
                || !is_package_name(name)
                || !ARCHES.contains(&target_arch.as_str())
                || ![&node.manifest_sha256, &node.cache_key_sha256, &node.cache_receipt_sha256]
                    .into_iter()
                    .all(|digest| is_sha256(digest))
                || !node.members.iter().all(is_well_formed)
            {
                return Err(describe("is malformed"));
            }
            if index.identities.get(name).is_some_and(|identity| {
                identity.manifest_sha256 != node.manifest_sha256
                    || identity.cache_keys.get(target_arch) != Some(&node.cache_key_sha256)
            }) {
                return Err(describe("does not match the projection identity"));
            }
            let order = |member: &ReceiptMember| {
                (member.mirror_path.clone(), member.source_artifact.clone())
            };
            if !node.members.is_sorted_by(|left, right| order(left) < order(right)) {
                return Err(describe("members must be uniquely sorted by (mirrorPath, sourceArtifact)"));
            }
            let roles = if index.packages.contains_key(name) {
                self.program_roles(node)
                    .ok_or_else(|| describe("is not a 1:1 materialization of its program projection"))?
            } else {
                let paths = || node.members.iter().map(|member| member.mirror_path.as_str());
                // An untrusted receipt may put only these files at the root.
                let admitted = match standalone.iter().find(|module| module.name == *name) {
                    Some(module) => {
                        node.members.len() == module.artifacts.len()
                            && paths().all(|path| module.artifacts.iter().any(|own| own == path))
                    }
                    None => name == "kernel" && paths().count() == 1 && paths().all(|path| !path.contains('/')),
                };
                if !admitted {
                    return Err(describe("is neither a program of its projection nor a root file"));
                }
                vec![Role::default(); node.members.len()]
            };
            self.roles.push(roles);
            for (member_position, member) in node.members.iter().enumerate() {
                let owner = (position, member_position);
                if self.owners.insert(member.mirror_path.clone(), owner).is_some() {
                    return Err(format!("materialized member paths conflict at {:?}", member.mirror_path));
                }
            }
        }
        for (name, package) in &index.packages {
            for arch in &package.arches {
                if !self.receipt.nodes.iter().any(|node| node.node.name == *name && node.node.target_arch == *arch) {
                    return Err(format!("program projection {name:?} ({arch}) has no node"));
                }
            }
        }
        Ok(())
    }

    /// A file may not also be a directory of another file's path.
    fn check_paths(&self) -> Result<(), String> {
        for path in self.owners.keys() {
            for (end, _) in path.match_indices('/') {
                if self.owners.contains_key(&path[..end]) {
                    return Err(format!("materialized member paths conflict at {path:?}"));
                }
            }
        }
        Ok(())
    }

    /// The role of each file of a program's node, or `None` unless the node
    /// holds exactly what the package declares.
    fn program_roles(&self, node: &ReceiptNode) -> Option<Vec<Role>> {
        let ReceiptNodeIdentity { name, target_arch: arch, .. } = &node.node;
        let package = &self.receipt.projection.packages[name];
        if !package.arches.contains(arch) {
            return None;
        }
        let mut expected = BTreeMap::new();
        for member in &package.members {
            let role = Role {
                fork: member.fork_instrumentation,
                side_module: member.side_module == Some(true),
                original: false,
            };
            let mode = (member.kind == MemberKind::RuntimeFile).then_some(member.mode).flatten();
            expected.insert(format!("programs/{arch}/{}", member.mirror_path), (&member.source_artifact, role, mode));
            if let Some(original) = &member.original_wasm {
                let role = Role { original: true, ..Role::default() };
                expected.insert(original_companion(name, arch, &node.cache_key_sha256, original), (original, role, None));
            }
        }
        if expected.len() != node.members.len() {
            return None;
        }
        node.members
            .iter()
            .map(|member| {
                let (artifact, role, mode) = expected.get(&member.mirror_path)?;
                let matches = **artifact == member.source_artifact
                    && mode.is_none_or(|mode| mode == member.mode)
                    && !(role.original && member.mode & ORIGINAL_FORBIDDEN_MODE != 0);
                matches.then_some(*role)
            })
            .collect()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn projection(&self) -> &ProgramPackageIndex {
        &self.receipt.projection
    }

    pub(crate) fn owner(&self, rel_path: &str) -> Option<(usize, &ReceiptNode, &ReceiptMember)> {
        let (node, member) = *self.owners.get(rel_path)?;
        let owner = &self.receipt.nodes[node];
        Some((node, owner, &owner.members[member]))
    }

    /// Check every file of a node against the receipt and the artifact policy.
    pub(crate) fn check_node_files(&self, position: usize) -> Result<(), String> {
        let node = &self.receipt.nodes[position];
        for (member, role) in node.members.iter().zip(&self.roles[position]) {
            self.check_member(member, *role).map_err(|detail| {
                format!("Source-only package member {:?} is invalid: {detail}", member.mirror_path)
            })?;
        }
        Ok(())
    }

    fn check_member(&self, member: &ReceiptMember, role: Role) -> Result<(), String> {
        let admit = |file: &Metadata| {
            if file.mode() & 0o7777 != member.mode {
                return Err(format!("mode is {:o}, expected {:o}", file.mode() & 0o7777, member.mode));
            }
            if file.len() != member.size {
                return Err(format!("size is {}, expected {}", file.len(), member.size));
            }
            Ok(())
        };
        let judged = !role.original && policy::applies(&member.mirror_path, role.side_module);
        let (identity, bytes) = read_stable(&self.root.join(&member.mirror_path), admit, judged)?;
        if identity.sha256 != member.sha256 {
            return Err(format!("sha256 is {}, expected {}", identity.sha256, member.sha256));
        }
        let failures = if judged { policy::failures(&bytes, &member.mirror_path, role.fork) } else { Vec::new() };
        if !failures.is_empty() {
            return Err(format!("rejected by artifact policy: {}", failures.join("; ")));
        }
        Ok(())
    }
}

fn is_well_formed(member: &ReceiptMember) -> bool {
    is_portable(&member.source_artifact)
        && is_portable(&member.mirror_path)
        && member.mode <= 0o7777
        && member.size <= MEMBER_LIMIT
        && is_sha256(&member.sha256)
}

pub(crate) fn within(size: u64, limit: u64) -> Result<(), String> {
    if size > limit {
        return Err(format!("is {size} bytes, exceeding the {limit}-byte limit"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    pub(crate) mode: u32,
    pub(crate) size: u64,
    pub(crate) sha256: String,
}

/// Read and hash one regular file, refusing links and a file that changes
/// while it is read. The bytes are returned only when `keep` is set.
pub(crate) fn read_stable(
    path: &Path,
    admit: impl Fn(&Metadata) -> Result<(), String>,
    keep: bool,
) -> Result<(FileIdentity, Vec<u8>), String> {
    let text = |error: std::io::Error| error.to_string();
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut file = File::from(
        rustix::fs::open(path, flags, Mode::empty()).map_err(|error| text(error.into()))?,
    );
    let before = file.metadata().map_err(text)?;
    if !before.is_file() {
        return Err("is not a regular file".into());
    }
    admit(&before)?;
    let mut digest = Sha256::new();
    let mut kept = Vec::with_capacity(if keep { before.len() as usize } else { 0 });
    let mut chunk = vec![0; 1 << 20];
    let mut size = 0;
    loop {
        let count = file.read(&mut chunk).map_err(text)?;
        if count == 0 {
            break;
        }
        digest.update(&chunk[..count]);
        size += count as u64;
        if keep {
            kept.extend_from_slice(&chunk[..count]);
        }
        within(size, before.len())?;
    }
    let same = |other: &Metadata| {
        let key = |file: &Metadata| {
            let times = (file.mtime(), file.mtime_nsec(), file.ctime(), file.ctime_nsec());
            (file.dev(), file.ino(), file.nlink(), file.mode(), file.len(), times)
        };
        key(&before) == key(other)
    };
    if size != before.len()
        || !same(&file.metadata().map_err(text)?)
        || !same(&fs::symlink_metadata(path).map_err(text)?)
        || fs::canonicalize(path).map_err(text)? != path
    {
        return Err("changed while it was read, or crosses a symlink".into());
    }
    let sha256 = digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    Ok((FileIdentity { mode: before.mode() & 0o7777, size, sha256 }, kept))
}
