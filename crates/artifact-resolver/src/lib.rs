//! Finds the built file that serves a resolver path such as `kernel.wasm` or
//! `programs/bash/bash.wasm`. These are the only rules for it: the image
//! builder calls them as functions, and everything else through
//! `xtask resolve-artifacts`.
//!
//! A checkout holds several trees of built files. They are tried in order:
//!
//! 1. `local-binaries/source-only-v1`, files the local build wrote with a
//!    receipt ([`receipt`]);
//! 2. `local-binaries`, links into local generations;
//! 3. `binaries`, links into the shared cache of downloaded packages;
//! 4. `host/wasm`, the npm package's files.
//!
//! A package's files are taken together from one tree and one build of it, or
//! not at all. Under the source-only policy only the receipt's files exist.
//!
//! A [`Resolver`] is one view: it reads the index and the receipt once and
//! chooses one build of each package, so its answers belong together.

pub mod index;
mod paths;
mod policy;
pub mod receipt;

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use index::{ForkInstrumentation, MemberKind, ProgramPackageProjectionMember, is_sha256};
use paths::{ARCHES, LazyAsset, is_original_companion, program_parts};
pub use paths::{is_portable, original_companion, with_default_arch};
use receipt::{FileIdentity, LoadedReceipt, MEMBER_LIMIT, ORIGINAL_FORBIDDEN_MODE, StandaloneModule, read_stable, within};
use serde::Serialize;

/// The source-only tree, relative to `local-binaries`.
pub const SOURCE_ONLY_TREE: &str = "source-only-v1";
const LOCAL_GENERATIONS: &str = ".kandelo-local-generations";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// Nothing carries the artifact.
    Missing(String),
    /// Something carries it, but it cannot be served.
    Failed(String),
}

impl From<String> for ResolveError {
    fn from(detail: String) -> Self {
        Self::Failed(detail)
    }
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Missing(detail) | Self::Failed(detail)) = self;
        out.write_str(detail)
    }
}

/// Where to look.
#[derive(Clone, Debug)]
pub struct Environment {
    /// Canonical path of the checkout whose trees are searched.
    pub repo_root: PathBuf,
    /// The shared cache of downloaded packages.
    pub cache_root: PathBuf,
    /// The canonical tree to serve from under the source-only policy.
    pub source_only_root: Option<PathBuf>,
    pub standalone_modules: Vec<StandaloneModule>,
}

/// What a package manifest declares.
#[derive(Clone, Debug)]
pub struct DeclaredPackage {
    pub arches: Vec<String>,
    pub members: Vec<ProgramPackageProjectionMember>,
}

/// One package registry, with the program packages it and the registries
/// after it supply.
#[derive(Clone, Debug)]
pub struct RegistryRoot {
    pub path: PathBuf,
    pub packages: BTreeMap<String, DeclaredPackage>,
}

/// The package registries, first to last. The first one's packages are the
/// ones in use; the later ones only tell which names a replaced package had.
pub struct ProgramRegistry<'a> {
    pub roots: Vec<RegistryRoot>,
    /// The cache key of a package's current build, by name and architecture.
    pub cache_key: Box<dyn Fn(&str, &str) -> Result<String, String> + 'a>,
}

impl ProgramRegistry<'_> {
    fn package(&self, name: &str) -> Option<&DeclaredPackage> {
        self.roots.first()?.packages.get(name)
    }

    /// The registry that supplies `name`.
    fn manifest(&self, name: &str) -> Option<PathBuf> {
        self.roots
            .iter()
            .map(|root| root.path.join(name).join("package.toml"))
            .find(|manifest| manifest.is_file())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Artifact {
    pub path: PathBuf,
    /// What the receipt says about the file, under the source-only policy.
    #[serde(flatten)]
    pub receipt: Option<ArtifactReceipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArtifactReceipt {
    pub sha256: String,
    pub size: u64,
}

/// The program a package was instrumented from, kept beside the result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalProgram {
    pub path: PathBuf,
    pub package_name: String,
    pub rel_path: String,
    pub source_artifact: String,
    pub cache_key: String,
    pub mode: u32,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TierKind {
    SourceOnly,
    LocalGeneration,
    DownloadCache,
    HostPackage,
}

struct Tier {
    kind: TierKind,
    label: &'static str,
    root: PathBuf,
}

#[derive(Clone)]
struct Member {
    rel_path: String,
    source_artifact: String,
    fork: Option<ForkInstrumentation>,
    side_module: bool,
    original: Option<String>,
}

/// Every file of one package for one architecture.
struct Closure {
    package: String,
    arch: String,
    members: Vec<Member>,
}

type ClosurePaths = Result<Option<Vec<PathBuf>>, String>;

pub struct Resolver<'a> {
    environment: Environment,
    load_registry: Box<dyn Fn() -> Result<ProgramRegistry<'a>, String> + 'a>,
    registry: OnceCell<Result<ProgramRegistry<'a>, String>>,
    receipt: OnceCell<Result<LoadedReceipt, String>>,
    checked_nodes: RefCell<HashMap<usize, Result<(), String>>>,
    chosen: RefCell<HashMap<(String, String), ClosurePaths>>,
}

impl<'a> Resolver<'a> {
    /// `load_registry` runs at most once, on the first question about a
    /// program: it reads every package manifest.
    pub fn new(
        environment: Environment,
        load_registry: impl Fn() -> Result<ProgramRegistry<'a>, String> + 'a,
    ) -> Self {
        Self {
            environment,
            load_registry: Box::new(load_registry),
            registry: OnceCell::new(),
            receipt: OnceCell::new(),
            checked_nodes: RefCell::default(),
            chosen: RefCell::default(),
        }
    }

    pub fn resolve(&self, rel_path: &str) -> Result<Artifact, ResolveError> {
        let adjusted = with_default_arch(rel_path)?;
        if self.environment.source_only_root.is_some() {
            return self.resolve_from_receipt(&adjusted);
        }
        let path = if is_original_companion(&adjusted) {
            self.resolve_original_companion(&adjusted)?
        } else if let Some(closure) = self.closure(&adjusted)? {
            let member = closure.position(&adjusted)?;
            self.choose(&closure)?
                .ok_or_else(|| {
                    ResolveError::Missing(format!(
                        "Package artifacts not found for {}: {adjusted}",
                        closure.package
                    ))
                })?
                .swap_remove(member)
        } else {
            self.resolve_unowned(&adjusted)?
        };
        Ok(Artifact { path, receipt: None })
    }

    /// The file a lazy address of an image names. An address nothing carries
    /// keeps its plain meaning, a path below the repository root, so a missing
    /// file shows up as the reader's "not found".
    pub fn resolve_lazy(&self, url: &str) -> Result<Artifact, ResolveError> {
        let literal = |relative: &str| Artifact {
            path: self.environment.repo_root.join(relative),
            receipt: None,
        };
        let rel_path = match paths::lazy_asset(url)? {
            LazyAsset::Literal(relative) => return Ok(literal(&relative)),
            LazyAsset::Artifact(rel_path) => rel_path,
        };
        match self.resolve(&rel_path) {
            Ok(artifact) => Ok(artifact),
            Err(ResolveError::Missing(_)) if !is_original_companion(&with_default_arch(&rel_path)?) => {
                Ok(literal(url.trim_start_matches('/')))
            }
            Err(error) => {
                Err(ResolveError::Failed(format!("Lazy asset {url:?} failed to resolve: {error}")))
            }
        }
    }

    /// Whether any tree holds a file under this name, without checking it.
    pub fn has_candidate(&self, rel_path: &str) -> Result<bool, String> {
        let adjusted = with_default_arch(rel_path)?;
        Ok(match &self.environment.source_only_root {
            Some(root) => root.join(adjusted).exists(),
            None => self.tiers().iter().any(|tier| tier.root.join(&adjusted).exists()),
        })
    }

    /// Every program package in use, with its architectures.
    pub fn packages(&self) -> Result<Vec<(String, String)>, String> {
        let of = |(name, arches): (&String, &Vec<String>)| {
            let name = name.clone();
            arches.clone().into_iter().map(move |arch| (name.clone(), arch))
        };
        if self.environment.source_only_root.is_some() {
            let packages = &self.receipt()?.projection().packages;
            return Ok(packages.iter().map(|(name, package)| (name, &package.arches)).flat_map(of).collect());
        }
        let first = self.registry()?.roots.first().ok_or("No package registry exists")?;
        Ok(first.packages.iter().map(|(name, package)| (name, &package.arches)).flat_map(of).collect())
    }

    /// Resolve all files of a package, with its retained originals.
    pub fn resolve_package(&self, name: &str, arch: &str) -> Result<Vec<PathBuf>, ResolveError> {
        let members = if self.environment.source_only_root.is_some() {
            self.receipt()?.projection().packages.get(name).map(|package| &package.members)
        } else {
            self.registry()?.package(name).map(|package| &package.members)
        };
        let mut resolved = Vec::new();
        for member in members.ok_or_else(|| ResolveError::Missing(format!("No package is named {name}")))? {
            let rel_path = format!("programs/{arch}/{}", member.mirror_path);
            let path = self.resolve(&rel_path)?.path;
            if member.original_wasm.is_some() {
                resolved.extend(self.original(&rel_path, name, &path)?.map(|found| found.path));
            }
            resolved.push(path);
        }
        Ok(resolved)
    }

    fn registry(&self) -> Result<&ProgramRegistry<'a>, String> {
        self.registry.get_or_init(|| (self.load_registry)()).as_ref().map_err(Clone::clone)
    }

    fn source_only_tree(&self) -> PathBuf {
        match &self.environment.source_only_root {
            Some(root) => root.clone(),
            None => self.environment.repo_root.join("local-binaries").join(SOURCE_ONLY_TREE),
        }
    }

    fn receipt(&self) -> Result<&LoadedReceipt, String> {
        self.receipt
            .get_or_init(|| {
                LoadedReceipt::load(&self.source_only_tree(), &self.environment.standalone_modules)
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn check_node(&self, position: usize) -> Result<(), String> {
        if let Some(checked) = self.checked_nodes.borrow().get(&position) {
            return checked.clone();
        }
        let checked = self.receipt()?.check_node_files(position);
        self.checked_nodes.borrow_mut().insert(position, checked.clone());
        checked
    }

    fn resolve_from_receipt(&self, adjusted: &str) -> Result<Artifact, ResolveError> {
        let receipt = self.receipt()?;
        let Some((node, _, member)) = receipt.owner(adjusted) else {
            return Err(ResolveError::Missing(format!(
                "Package artifacts not found in source-only projection: {adjusted}"
            )));
        };
        self.check_node(node)?;
        Ok(Artifact {
            path: receipt.root().join(adjusted),
            receipt: Some(ArtifactReceipt { sha256: member.sha256.clone(), size: member.size }),
        })
    }

    fn tiers(&self) -> Vec<Tier> {
        let repo = &self.environment.repo_root;
        let tier = |kind, label, root| Tier { kind, label, root };
        let mut tiers = vec![
            tier(TierKind::LocalGeneration, "local-binaries", repo.join("local-binaries")),
            tier(TierKind::DownloadCache, "binaries", repo.join("binaries")),
            tier(TierKind::HostPackage, "host/wasm", repo.join("host/wasm")),
        ];
        let source_only = self.source_only_tree();
        if source_only.exists() {
            tiers.insert(0, tier(TierKind::SourceOnly, SOURCE_ONLY_TREE, source_only));
        }
        tiers
    }

    /// The package that owns a path, or `None` when no package claims it.
    fn closure(&self, adjusted: &str) -> Result<Option<Closure>, String> {
        let Some((arch, rest)) = program_parts(adjusted) else { return Ok(None) };
        let registry = self.registry()?;
        let package = match rest.split_once('/') {
            Some((package, _)) => {
                if registry.package(package).is_none() {
                    // A package without program files cannot own the path, and
                    // neither can anyone else while it has that name.
                    return match registry.manifest(package) {
                        Some(manifest) => Err(format!(
                            "Package {package:?} at {} declares no program artifacts, so nothing serves {adjusted:?}",
                            manifest.display()
                        )),
                        None => Ok(None),
                    };
                }
                package
            }
            None => match self.flat_owner(registry, adjusted, arch, rest)? {
                Some(package) => package,
                None => return Ok(None),
            },
        };
        let invalid = |detail: String| {
            let manifest = registry.manifest(package).unwrap_or_default();
            format!("Invalid package manifest {}: {detail}", manifest.display())
        };
        let projection = registry.package(package).expect("the owner is in the index");
        if !projection.arches.iter().any(|own| own == arch) {
            return Err(invalid(format!(
                "package {package:?} does not declare resolver artifacts for {arch}"
            )));
        }
        let closure = Closure {
            package: package.to_string(),
            arch: arch.to_string(),
            members: projection
                .members
                .iter()
                .map(|member| Member {
                    rel_path: format!("programs/{arch}/{}", member.mirror_path),
                    source_artifact: member.source_artifact.clone(),
                    fork: member.fork_instrumentation,
                    side_module: member.side_module == Some(true),
                    original: member.original_wasm.clone(),
                })
                .collect(),
        };
        closure.position(adjusted).map_err(invalid)?;
        Ok(Some(closure))
    }

    /// The package that owns `programs/<arch>/<name>`.
    ///
    /// Only a package with a single file has such a path. A package that has
    /// grown more files, or that an earlier registry replaces, may have left
    /// one behind, and serving it would skip that package's checks.
    fn flat_owner<'r>(
        &self,
        registry: &'r ProgramRegistry<'a>,
        adjusted: &str,
        arch: &str,
        name: &str,
    ) -> Result<Option<&'r str>, String> {
        let outputs = |root: &'r RegistryRoot| {
            root.packages
                .iter()
                .filter(|(_, package)| package.arches.iter().any(|own| own == arch))
                .flat_map(|(owner, package)| {
                    let single = package.members.len() == 1;
                    package
                        .members
                        .iter()
                        .filter(|member| member.kind == MemberKind::Output)
                        .map(move |member| (owner.as_str(), single, member.mirror_path.as_str()))
                })
                .filter(|(_, _, path)| path.rsplit('/').next() == Some(name))
                .collect::<Vec<_>>()
        };
        let mut roots = registry.roots.iter();
        let Some(first) = roots.next() else { return Ok(None) };
        let current = outputs(first);
        if let Some((owner, _, _)) = current.iter().find(|(_, single, _)| *single) {
            return Ok(Some(owner));
        }
        if !current.is_empty() {
            let moved: Vec<_> =
                current.iter().map(|(_, _, path)| format!("{:?}", format!("programs/{arch}/{path}"))).collect();
            return Err(format!(
                "Legacy flat resolver path {adjusted:?} belongs to a multi-member package; use {}",
                moved.join(" or ")
            ));
        }
        for root in roots {
            for (owner, _, _) in outputs(root) {
                // An entry also lists packages of the registries after it.
                if root.path.join(owner).join("package.toml").is_file() {
                    return Err(format!(
                        "Legacy flat resolver path {adjusted:?} is claimed by package {owner:?} in {}, \
                         which an earlier registry replaces with one that has no such file",
                        root.path.display()
                    ));
                }
            }
        }
        Ok(None)
    }

    /// Choose the first tree that carries the whole package.
    fn choose(&self, closure: &Closure) -> ClosurePaths {
        let key = (closure.package.clone(), closure.arch.clone());
        if let Some(chosen) = self.chosen.borrow().get(&key) {
            return chosen.clone();
        }
        let chosen = self.choose_tier(closure);
        self.chosen.borrow_mut().insert(key, chosen.clone());
        chosen
    }

    fn choose_tier(&self, closure: &Closure) -> ClosurePaths {
        let mut present = false;
        let mut refused = Vec::new();
        for tier in self.tiers() {
            let directory = tier.root.join("programs").join(&closure.arch).join(&closure.package);
            present |= entry_exists(&directory)?;
            let mut unavailable = Vec::new();
            for member in &closure.members {
                if entry_exists(&tier.root.join(&member.rel_path))? {
                    present = true;
                } else {
                    unavailable.push(format!("{} (missing)", member.rel_path));
                }
            }
            if unavailable.is_empty() {
                match self.pin(&tier, closure) {
                    Ok(paths) => return Ok(Some(paths)),
                    Err(detail) => unavailable.push(detail),
                }
            }
            refused.push(format!("  {} ({}): {}", tier.label, tier.root.display(), unavailable.join(", ")));
        }
        if !present {
            return Ok(None);
        }
        Err(format!(
            "Package artifact closure is incomplete: no single provenance tier contains every \
             accepted artifact, and tiers will not be mixed.\n{}",
            refused.join("\n")
        ))
    }

    /// The package's real files in one tree, once they are known to come from
    /// one build. The tree's own names are links that a later build replaces.
    fn pin(&self, tier: &Tier, closure: &Closure) -> Result<Vec<PathBuf>, String> {
        let identity = |detail: String| format!("shared package identity rejected: {detail}");
        if tier.kind == TierKind::SourceOnly {
            return self.pin_receipt_files(closure).map_err(identity);
        }
        let mut generation = None;
        let mut pinned = Vec::new();
        for member in &closure.members {
            let path = tier.root.join(&member.rel_path);
            if !is_symlink(&path) {
                return Err(identity(format!("{} is not a link into a package generation", member.rel_path)));
            }
            let target = canonical_file(&path)
                .map_err(|detail| identity(format!("{}: {detail}", member.rel_path)))?;
            let root = root_of_artifact(&target, &member.source_artifact).ok_or_else(|| {
                identity(format!(
                    "{} does not target its declared source artifact {}",
                    member.rel_path, member.source_artifact
                ))
            })?;
            if *generation.get_or_insert(root.clone()) != root {
                return Err(identity("member symlinks target different canonical package generations".into()));
            }
            pinned.push(target);
        }
        let generation = generation.expect("a package has a member");
        self.check_generation(tier, &generation, closure).map_err(identity)?;
        let refused: Vec<_> = closure
            .members
            .iter()
            .zip(&pinned)
            .filter_map(|(member, path)| {
                let detail = judge(path, &member.rel_path, member.fork, member.side_module).err()?;
                Some(format!("{} ({detail})", member.rel_path))
            })
            .collect();
        if refused.is_empty() { Ok(pinned) } else { Err(refused.join(", ")) }
    }

    fn pin_receipt_files(&self, closure: &Closure) -> Result<Vec<PathBuf>, String> {
        let receipt = self.receipt()?;
        let mut owner = None;
        for member in &closure.members {
            let Some((node, found, _)) = receipt.owner(&member.rel_path) else {
                return Err(format!("source-only projection does not own {}", member.rel_path));
            };
            if found.node.name != closure.package || *owner.get_or_insert(node) != node {
                return Err(format!(
                    "source-only projection attributes {} to {:?}, not {:?}",
                    member.rel_path, found.node.name, closure.package
                ));
            }
        }
        self.check_node(owner.expect("a package has a member"))?;
        Ok(closure.members.iter().map(|member| receipt.root().join(&member.rel_path)).collect())
    }

    fn cache_key(&self, closure: &Closure) -> Result<String, String> {
        (self.registry()?.cache_key)(&closure.package, &closure.arch)
    }

    /// Check that `generation` is the package's current build.
    fn check_generation(&self, tier: &Tier, generation: &Path, closure: &Closure) -> Result<(), String> {
        let parent = generation.parent().unwrap_or(Path::new(""));
        let is_parent = |path: &Path| fs::canonicalize(path).is_ok_and(|path| path == parent);
        match tier.kind {
            TierKind::LocalGeneration => {
                let expected = tier
                    .root
                    .join(LOCAL_GENERATIONS)
                    .join(&closure.arch)
                    .join(&closure.package)
                    .join(self.cache_key(closure)?);
                if !is_parent(&expected) {
                    return Err("local mirror targets are not one direct immutable local generation".into());
                }
            }
            TierKind::DownloadCache => {
                // A library's side modules link into the library's build.
                let cache = &self.environment.cache_root;
                let name = generation.file_name().and_then(|name| name.to_str()).unwrap_or("");
                if !(is_parent(&cache.join("programs")) || is_parent(&cache.join("libs")))
                    || !names_generation(name, closure, &self.cache_key(closure)?)
                {
                    return Err("fetched mirror targets are not one canonical program-cache generation".into());
                }
            }
            TierKind::SourceOnly | TierKind::HostPackage => {
                return Err("this tree holds no package generations".into());
            }
        }
        Ok(())
    }

    /// A file no package claims.
    fn resolve_unowned(&self, adjusted: &str) -> Result<PathBuf, ResolveError> {
        let mut checked = String::new();
        let mut refused = false;
        for tier in self.tiers() {
            let candidate = tier.root.join(adjusted);
            checked += &format!("\n  checked: {}", candidate.display());
            if !entry_exists(&candidate)? {
                continue;
            }
            let link = is_symlink(&candidate);
            let file = canonical_file(&candidate)
                .and_then(|target| judge(&target, adjusted, None, false).map(|()| target));
            let target = match file {
                Ok(target) => target,
                Err(detail) => {
                    refused = true;
                    checked += &format!(" ({detail})");
                    continue;
                }
            };
            if link && adjusted.starts_with("programs/") && self.is_package_generation(&target) {
                return Err(ResolveError::Failed(format!(
                    "{adjusted} links into a package generation, but no selected package declares it"
                )));
            }
            return Ok(if link { target } else { candidate });
        }
        Err(if refused {
            ResolveError::Failed(format!("Binary exists but was rejected by artifact policy: {adjusted}{checked}"))
        } else {
            ResolveError::Missing(format!(
                "Binary not found: {adjusted}{checked}\n  Run ./run.sh setup, or build example/test \
                 fixtures with scripts/dev-shell.sh bash scripts/build-programs.sh."
            ))
        })
    }

    fn is_package_generation(&self, target: &Path) -> bool {
        let cache = &self.environment.cache_root;
        let local = self.environment.repo_root.join("local-binaries").join(LOCAL_GENERATIONS);
        [cache.join("programs"), cache.join("libs"), local]
            .iter()
            .any(|root| fs::canonicalize(root).is_ok_and(|root| target.starts_with(root)))
    }

    /// The retained original of a resolved program, or `None` when the
    /// package keeps none.
    pub fn original(
        &self,
        rel_path: &str,
        package: &str,
        executable: &Path,
    ) -> Result<Option<OriginalProgram>, String> {
        let adjusted = with_default_arch(rel_path)?;
        let canonical = fs::canonicalize(executable)
            .map_err(|error| format!("{}: {error}", executable.display()))?;
        if self.environment.source_only_root.is_some() {
            return self.original_from_receipt(&adjusted, package, &canonical);
        }
        let Some(closure) = self.closure(&adjusted)? else { return Ok(None) };
        if closure.package != package {
            return Err(format!("{adjusted:?} is owned by package {:?}, not {package:?}", closure.package));
        }
        let member = &closure.members[closure.position(&adjusted)?];
        let Some(original) = &member.original else { return Ok(None) };
        if canonical == self.source_only_tree().join(&adjusted) {
            return self.original_from_receipt(&adjusted, package, &canonical);
        }
        let root = root_of_artifact(&canonical, &member.source_artifact)
            .ok_or("Original lookup executable lost its canonical package root")?;
        if !self.tiers().iter().any(|tier| self.check_generation(tier, &root, &closure).is_ok()) {
            return Err(format!("{} is not the selected build of package {package:?}", root.display()));
        }
        let path = root.join(original);
        let identity = read_original(&path)?;
        let cache_key = self.cache_key(&closure)?;
        let rel_path = original_companion(package, &closure.arch, &cache_key, original);
        Ok(Some(original_program(path, package, rel_path, original, &cache_key, identity)))
    }

    fn original_from_receipt(
        &self,
        adjusted: &str,
        package: &str,
        executable: &Path,
    ) -> Result<Option<OriginalProgram>, String> {
        let receipt = self.receipt()?;
        let Some((_, node, declared)) = receipt.owner(adjusted) else { return Ok(None) };
        if node.node.name != package {
            return Err("Original lookup package does not own the requested executable".into());
        }
        let arch = &node.node.target_arch;
        let original = receipt.projection().packages.get(package).and_then(|projection| {
            projection
                .members
                .iter()
                .find(|member| format!("programs/{arch}/{}", member.mirror_path) == adjusted)?
                .original_wasm
                .as_ref()
        });
        let Some(original) = original else { return Ok(None) };
        let actual = read_identity(executable)?;
        if (actual.size, &actual.sha256) != (declared.size, &declared.sha256) {
            return Err("Original lookup executable differs from its selected package receipt".into());
        }
        let rel_path = original_companion(package, arch, &node.cache_key_sha256, original);
        let (_, _, expected) =
            receipt.owner(&rel_path).ok_or("Original lookup receipt omits its declared companion")?;
        let path = receipt.root().join(&rel_path);
        let identity = read_original(&path)?;
        if (identity.mode, identity.size, &identity.sha256) != (expected.mode, expected.size, &expected.sha256) {
            return Err("Original companion differs from its selected package receipt".into());
        }
        Ok(Some(original_program(path, package, rel_path, original, &node.cache_key_sha256, identity)))
    }

    /// `programs/<arch>/.originals/<package>/<cache key>/<artifact>`: serve
    /// the original that belongs to the program the package resolves to now.
    fn resolve_original_companion(&self, adjusted: &str) -> Result<PathBuf, ResolveError> {
        let stale = || {
            ResolveError::Failed(format!(
                "Original companion is not owned by the selected package generation: {adjusted}"
            ))
        };
        let (arch, rest) = program_parts(adjusted).ok_or_else(stale)?;
        let package = rest.split('/').nth(1).ok_or_else(stale)?;
        let registry = self.registry()?;
        let projection = registry.package(package).ok_or_else(stale)?;
        for member in projection.members.iter().filter(|member| member.original_wasm.is_some()) {
            let program = format!("programs/{arch}/{}", member.mirror_path);
            let path = self.resolve(&program)?.path;
            let original = self.original(&program, package, &path)?;
            if let Some(original) = original.filter(|original| original.rel_path == adjusted) {
                return Ok(original.path);
            }
        }
        Err(stale())
    }
}

impl Closure {
    fn position(&self, adjusted: &str) -> Result<usize, String> {
        self.members.iter().position(|member| member.rel_path == adjusted).ok_or_else(|| {
            format!("resolver path {adjusted:?} is not a declared member of package {:?}", self.package)
        })
    }
}

/// `<package>-<version>-rev<N>-<arch>-abi<N>-<cache key>`, as xtask names a
/// build in the shared cache.
fn names_generation(name: &str, closure: &Closure, cache_key: &str) -> bool {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let parsed = || {
        let (rest, abi) = name.strip_suffix(cache_key)?.strip_suffix('-')?.rsplit_once("-abi")?;
        let (named, revision) = rest.strip_suffix(&closure.arch)?.strip_suffix('-')?.rsplit_once("-rev")?;
        let version = named.strip_prefix(&closure.package)?;
        Some(number(abi) && number(revision) && version.starts_with('-'))
    };
    is_sha256(cache_key) && ARCHES.contains(&closure.arch.as_str()) && parsed() == Some(true)
}

/// The directory `target` was built into, when it ends in `source_artifact`.
fn root_of_artifact(target: &Path, source_artifact: &str) -> Option<PathBuf> {
    let root = target.ancestors().nth(source_artifact.split('/').count())?;
    (root.join(source_artifact) == target).then(|| root.to_path_buf())
}

/// Whether anything has this name. A link to nothing counts.
fn entry_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|entry| entry.is_symlink())
}

fn canonical_file(path: &Path) -> Result<PathBuf, String> {
    let target = fs::canonicalize(path).map_err(|error| error.to_string())?;
    if target.is_file() { Ok(target) } else { Err("does not resolve to a regular file".into()) }
}

/// Judge a file by the artifact policy. One that cannot be read is refused.
fn judge(
    path: &Path,
    rel_path: &str,
    fork: Option<ForkInstrumentation>,
    side_module: bool,
) -> Result<(), String> {
    if !policy::applies(rel_path, side_module) {
        return Ok(());
    }
    let failures = match fs::read(path) {
        Ok(bytes) => policy::failures(&bytes, rel_path, fork),
        Err(error) => vec![error.to_string()],
    };
    if failures.is_empty() {
        return Ok(());
    }
    Err(format!("rejected by artifact policy: {}", failures.join("; ")))
}

fn read_identity(path: &Path) -> Result<FileIdentity, String> {
    read_stable(path, |file| within(file.len(), MEMBER_LIMIT), false)
        .map(|(identity, _)| identity)
        .map_err(|detail| format!("Original-program artifact {} {detail}", path.display()))
}

fn read_original(path: &Path) -> Result<FileIdentity, String> {
    let identity = read_identity(path)?;
    if identity.mode & ORIGINAL_FORBIDDEN_MODE != 0 {
        return Err("Original companion must be read-only and non-executable".into());
    }
    Ok(identity)
}

fn original_program(
    path: PathBuf,
    package: &str,
    rel_path: String,
    source_artifact: &str,
    cache_key: &str,
    identity: FileIdentity,
) -> OriginalProgram {
    OriginalProgram {
        path,
        package_name: package.to_string(),
        rel_path,
        source_artifact: source_artifact.to_string(),
        cache_key: cache_key.to_string(),
        mode: identity.mode,
        size: identity.size,
        sha256: identity.sha256,
    }
}
