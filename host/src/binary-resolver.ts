/**
 * Resolve a packaged artifact (Wasm executable/side module, VFS image,
 * archive, or declared runtime data file) from the repo's
 * selected artifact roots.
 *
 * The source-only policy requires its authenticated projection. The default
 * policy checks an existing source-only generation first, then local overrides,
 * the binary cache and installed package artifacts. Package closures retain
 * one provenance identity rather than mixing files from different roots.
 *
 * Throws on missing or invalid artifacts. Use the tryResolve helpers when
 * absence is optional; invalid artifact state must still surface.
 *
 * See `docs/package-management.md` for the layout and build workflow.
 */

import {
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  lstatSync,
  openSync,
  readSync,
  readdirSync,
  readFileSync,
  realpathSync,
  statSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { readStableArtifactIdentity } from "./native-artifact-identity";
import { spawnSync } from "node:child_process";
import {
  basename,
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { fileURLToPath } from "node:url";
import { normalizeImageOwnedLazyReference } from "./vfs/vfs-asset-group-reference";
import { describeWasmArtifactPolicyFailures } from "./constants";
import {
  ABI_VERSION,
  HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS,
} from "./generated/abi";

const EXECUTABLE_PROGRAM_REQUIRED_EXPORTS = ["__abi_version", "_start"] as const;

/**
 * Walk up from the importing file to find the repo root. Markers:
 * workspace `Cargo.toml` + `package.json`. Both are tracked at the
 * top of the tree and together are unambiguous — they distinguish
 * the repo root from any nested cargo crate or npm subpackage.
 *
 * Per-package `packages/registry/<name>/package.toml` files carry the
 * release-archive metadata directly (URL + sha256 in `[binary]` /
 * `[binary.<arch>]`); there is no central pinfile for the resolver
 * to read.
 */
let cachedRepoRoot: string | null = null;

function currentModuleDir(): string {
  if (typeof __dirname !== "undefined") return __dirname;
  return import.meta.url ? dirname(fileURLToPath(import.meta.url)) : process.cwd();
}

function isRepoRoot(dir: string): boolean {
  // Workspace Cargo.toml has a [workspace] table; nested crate
  // Cargo.tomls do not. The package identity matters too: an installed host
  // package may live below an unrelated consumer's Cargo/npm workspace, which
  // must not be mistaken for a Kandelo source checkout.
  const cargo = join(dir, "Cargo.toml");
  const packageJson = join(dir, "package.json");
  if (!existsSync(cargo) || !existsSync(packageJson)) {
    return false;
  }
  try {
    const packageIdentity = JSON.parse(readFileSync(packageJson, "utf8"));
    return /^\s*\[workspace\]/m.test(readFileSync(cargo, "utf8"))
      && packageIdentity?.name === "kandelo";
  } catch {
    return false;
  }
}

export function findRepoRoot(startFrom?: string): string {
  if (cachedRepoRoot && !startFrom) return cachedRepoRoot;
  const here = startFrom ?? currentModuleDir();
  let dir = resolve(here);
  for (let i = 0; i < 20; i++) {
    if (isRepoRoot(dir)) {
      if (!startFrom) cachedRepoRoot = dir;
      return dir;
    }
    const parent = dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  throw new Error(
    "Could not find repo root (expected workspace Cargo.toml + package.json)"
  );
}

function resolverRepoRoot(): string {
  const explicitStart = process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT;
  return explicitStart ? findRepoRoot(explicitStart) : findRepoRoot();
}

function packageRoot(): string {
  const moduleDir = currentModuleDir();
  const parent = dirname(moduleDir);
  // The standalone resolver CLI bundles this module into scripts/. In a
  // source checkout it must still see the host package's artifact tier.
  return basename(moduleDir) === "scripts" && isRepoRoot(parent)
    ? join(parent, "host")
    : parent;
}

function hasSourceCheckout(): boolean {
  try {
    resolverRepoRoot();
    return true;
  } catch {
    return false;
  }
}

/**
 * Cache root used by xtask for immutable package generations.
 *
 * `WASM_POSIX_BINARY_CACHE_ROOT` is the explicit cross-language override. It
 * is required when an `archive-stage --cache-root` invocation also publishes
 * symlinks into a binaries mirror that will be consumed in another process.
 */
export function binaryCacheRoot(): string {
  const explicitCacheRoot = process.env.WASM_POSIX_BINARY_CACHE_ROOT;
  if (explicitCacheRoot !== undefined) {
    return isAbsolute(explicitCacheRoot)
      ? resolve(explicitCacheRoot)
      : resolve(resolverRepoRoot(), explicitCacheRoot);
  }
  const xdgCacheHome = process.env.XDG_CACHE_HOME;
  if (xdgCacheHome !== undefined) {
    return resolve(xdgCacheHome, "kandelo");
  }
  const home = process.env.HOME;
  if (home !== undefined) {
    return resolve(home, ".cache", "kandelo");
  }
  return "/tmp/kandelo";
}

/** Only program generations are valid external targets for browser assets. */
export function binaryProgramCacheRoot(): string {
  return join(binaryCacheRoot(), "programs");
}

/**
 * The resolver cache's library namespace. A library that ships side
 * modules publishes them into the program mirror (each module and its
 * grouped variant), linked into its generation here, so an image's lazy
 * side-module files resolve on a host that uses fetched binaries.
 */
export function binaryLibraryCacheRoot(): string {
  return join(binaryCacheRoot(), "libs");
}

function isWellFormedUnicode(value: string): boolean {
  for (let index = 0; index < value.length; index++) {
    const codeUnit = value.charCodeAt(index);
    if (codeUnit >= 0xd800 && codeUnit <= 0xdbff) {
      const next = value.charCodeAt(index + 1);
      if (!(next >= 0xdc00 && next <= 0xdfff)) return false;
      index++;
    } else if (codeUnit >= 0xdc00 && codeUnit <= 0xdfff) {
      return false;
    }
  }
  return true;
}

/**
 * Resolver paths are a portable, slash-separated namespace, not host paths.
 * Reject aliases instead of normalizing them: closure discovery and tier
 * lookup must receive exactly the same spelling or a path such as `pkg/../pkg`
 * could bypass package-level identity checks before `node:path.join` collapses
 * it back onto a declared member.
 */
function isPortableResolverPath(relPath: string): boolean {
  return isWellFormedUnicode(relPath)
    && relPath.length > 0
    && !relPath.startsWith("/")
    && !/^[A-Za-z]:/.test(relPath)
    && !relPath.includes("\\")
    && !relPath.includes("\0")
    && relPath.split("/").every((part) => part && part !== "." && part !== "..");
}

function requirePortableResolverPath(relPath: string): string {
  if (!isWellFormedUnicode(relPath)) {
    throw new Error(
      `Binary resolver path must be well-formed Unicode: ${JSON.stringify(relPath)}`,
    );
  }
  if (!isPortableResolverPath(relPath)) {
    throw new Error(
      `Binary resolver path must be a normalized portable relative path: ${JSON.stringify(relPath)}`,
    );
  }
  return relPath;
}

/**
 * Resolve an artifact relative to the binaries tree.
 *
 * Example paths:
 *   `kernel.wasm`
 *   `programs/vim.zip`               (implicit wasm32 — see below)
 *   `programs/git/git.wasm`          (implicit wasm32)
 *   `programs/php/icu.dat`           (implicit wasm32 runtime file)
 *   `programs/wasm64/mariadb-vfs.kandelo-disk` (explicit arch)
 *
 * Per-arch layout: `binaries/programs/` and `local-binaries/programs/`
 * are split into `wasm32/` and `wasm64/` subtrees so multi-arch
 * programs (e.g. mariadb-vfs) can coexist without last-write-wins.
 * For backward compatibility, callers passing `programs/<x>` without
 * an explicit arch segment are routed to `programs/wasm32/<x>` —
 * almost every host-side caller runs wasm32 user programs against a
 * wasm64 kernel, so wasm32 is the right default. Callers that need
 * the wasm64 build pass `programs/wasm64/<x>` explicitly.
 */
const ARCH_SEGMENTS = new Set(["wasm32", "wasm64"]);

function applyDefaultArch(relPath: string): string {
  requirePortableResolverPath(relPath);
  if (!relPath.startsWith("programs/")) return relPath;
  const tail = relPath.slice("programs/".length);
  const firstSeg = tail.split("/", 1)[0];
  if (ARCH_SEGMENTS.has(firstSeg)) return relPath;
  return `programs/wasm32/${tail}`;
}

function packagedBinaryCandidates(
  relPath: string,
  root = join(packageRoot(), "wasm"),
): string[] {
  const adjusted = applyDefaultArch(relPath);
  const candidates = [join(root, adjusted)];
  if (relPath === "rootfs.kandelo-disk") {
    candidates.push(join(root, "rootfs.kandelo-disk"));
  }
  return candidates;
}

interface BinaryCandidateTier {
  label: string;
  root: string;
  identity:
    | "local-generation"
    | "program-cache"
    | "installed-package"
    | "source-only-generation";
  /**
   * A genuine installed npm package is one versioned installation identity.
   * A source checkout's host/wasm tree is mutable and never qualifies.
   */
  allowRegularFileClosure: boolean;
  candidatesFor(relPath: string): string[];
}

/** A genuine absence, as distinct from present-but-invalid package state. */
export class BinaryNotFoundError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "BinaryNotFoundError";
  }
}

/**
 * Ordered provenance roots used by both single-artifact and package-closure
 * resolution. Keeping the grouping explicit lets a closure fall back as a
 * unit without ever combining local, fetched, and installed-package bytes.
 *
 * `local-binaries/source-only-v1/` is the hermetic tree the source-only-v1
 * policy materializes for the browser. When it exists on disk it is the
 * FIRST (highest-priority) tier, so Node/Vitest under the default policy
 * resolves the same kernel the browser does — one kernel, not an ambient
 * `local-binaries`/`binaries` copy plus a separate hermetic copy. It is
 * listed ahead of, not instead of, `local-binaries`/`binaries`: those keep
 * resolving non-kernel local outputs (built programs) that source-only-v1
 * does not carry.
 *
 * Freshness scope: `tools/xtask`'s `verify-fresh` pre-test check (run from
 * `./run.sh test`) only inspects `kernel.wasm` (the literal filename the
 * engine writes here and this tier's `candidatesFor` resolves unadjusted),
 * the one artifact here with an ABI to go stale (`__abi_version`). Everything
 * under `programs/` is a content-addressed generation the local-build engine
 * keys by cache key — a stale input there
 * is a cache-key mismatch the engine's normal rebuild path already catches,
 * not a silent-staleness hazard `verify-fresh` needs to separately guard.
 */
function binaryCandidateTiers(): BinaryCandidateTier[] {
  const tiers: BinaryCandidateTier[] = [];
  let sourceCheckout = false;
  try {
    const repo = resolverRepoRoot();
    sourceCheckout = true;
    const sourceOnlyRoot = join(repo, "local-binaries", "source-only-v1");
    if (existsSync(sourceOnlyRoot)) {
      tiers.push({
        label: "source-only-v1",
        root: sourceOnlyRoot,
        identity: "source-only-generation",
        // The engine writes real files here, not links into a shared cache,
        // so this tier would otherwise be refused for every multi-artifact
        // package the moment `pinPackageClosureIdentity` saw regular files.
        // Its identity is not the directory shape: it is the projection
        // authority in `.kandelo/`, which binds each member to a package,
        // cache key and sha256. `pinPackageClosureIdentity` checks exactly
        // that for this tier — see its `source-only-generation` branch.
        allowRegularFileClosure: true,
        candidatesFor(relPath: string): string[] {
          return [join(sourceOnlyRoot, applyDefaultArch(relPath))];
        },
      });
    }
    for (const [label, root] of [
      ["local-binaries", join(repo, "local-binaries")],
      ["binaries", join(repo, "binaries")],
    ] as const) {
      tiers.push({
        label,
        root,
        identity: label === "local-binaries"
          ? "local-generation"
          : "program-cache",
        allowRegularFileClosure: false,
        candidatesFor(relPath: string): string[] {
          return [join(root, applyDefaultArch(relPath))];
        },
      });
    }
  } catch {
    // Installed npm consumers do not carry a source repo root.
  }

  const root = join(packageRoot(), "wasm");
  tiers.push({
    label: "installed package",
    root,
    identity: "installed-package",
    allowRegularFileClosure: !sourceCheckout,
    candidatesFor(relPath: string): string[] {
      return packagedBinaryCandidates(relPath, root);
    },
  });
  return tiers;
}

/**
 * A cheap absence check for setup checks. A candidate is not proof of
 * admissibility: callers still need the resolver to validate its identity.
 * In particular an absent program need not first build the index checker.
 */
export function hasBinaryCandidate(relPath: string): boolean {
  const sourceOnlyRoot = sourceOnlyBinaryRoot();
  if (sourceOnlyRoot !== null) {
    return existsSync(join(sourceOnlyRoot, applyDefaultArch(relPath)));
  }
  return binaryCandidateTiers().some((tier) =>
    tier.candidatesFor(relPath).some((path) => existsSync(path))
  );
}

interface ProgramPackageClosureMember {
  packageName: string;
  relPath: string;
  sourceArtifact: string;
  cacheKey: string;
  forkInstrumentation: "auto" | "disabled" | null;
  /** A library's declared side module or variant (artifactPolicyApplies). */
  sideModule: boolean;
  originalWasm?: string;
  projectionIdentity: string;
}

interface ProgramPackageClosure {
  manifestPath: string;
  packageName: string;
  members: ProgramPackageClosureMember[];
}

export interface ProgramWasmArtifactPolicy {
  packageName: string;
  relPath: string;
  sourceArtifact: string;
  cacheKey: string;
  forkInstrumentation: "auto" | "disabled";
}

export interface ResolvedDirectProgramPackageArtifact {
  path: string;
  packageName: string;
  relPath: string;
  sourceArtifact: string;
  cacheKey: string;
  forkInstrumentation: "auto" | "disabled" | null;
  originalWasm?: string;
}

function manifestError(manifestPath: string, detail: string): Error {
  return new Error(`Invalid package manifest ${manifestPath}: ${detail}`);
}

/** Presence check that does not turn a dangling symlink into absence. */
function pathEntryExists(path: string): boolean {
  try {
    lstatSync(path);
    return true;
  } catch (error) {
    if (
      error instanceof Error
      && "code" in error
      && error.code === "ENOENT"
    ) return false;
    throw error;
  }
}

function portableArtifactPath(
  value: string,
  manifestPath: string,
  field: string,
): string {
  if (!isWellFormedUnicode(value)) {
    throw manifestError(
      manifestPath,
      `${field} must be well-formed Unicode`,
    );
  }
  if (
    value.length === 0
    || value.startsWith("/")
    || value.includes("\\")
    || value.includes("\0")
    || value.split("/").some((part) => !part || part === "." || part === "..")
  ) {
    throw manifestError(
      manifestPath,
      `${field} must be a normalized portable relative path`,
    );
  }
  return value;
}

function safeSinglePathComponent(
  value: string,
  manifestPath: string,
  field: string,
  allowAt = true,
): string {
  if (!isWellFormedUnicode(value)) {
    throw manifestError(
      manifestPath,
      `${field} must be well-formed Unicode`,
    );
  }
  if (
    value.length === 0
    || value === "."
    || value === ".."
    || value.includes("/")
    || value.includes("\\")
    || value.includes("\0")
    || (!allowAt && value.includes("@"))
  ) {
    throw manifestError(
      manifestPath,
      `${field} must be a safe single path component`,
    );
  }
  return value;
}

interface LegacyFlatOutputOwner {
  scalarOwners: Set<string>;
  packagePaths: Map<string, string>;
  shadowedOwners: Set<string>;
}

interface ProgramRegistryIndex {
  legacyFlatOutputs: Map<string, LegacyFlatOutputOwner>;
  forkInstrumentationDisabledOutputs: Map<string, string>;
  identities: Map<string, SelectedPackageProjectionIdentity>;
  unidentifiedPackages: Map<string, string>;
  packages: Map<string, SelectedProgramPackageProjection>;
  unprojectedPackages: Map<string, string>;
}

interface ProgramPackageProjectionMember {
  kind: "output" | "runtime-file";
  sourceArtifact: string;
  mirrorPath: string;
  outputName?: string;
  forkInstrumentation?: "auto" | "disabled";
  originalWasm?: string;
  guestPath?: string;
  mode?: number;
  /** A library's declared side module or grouped variant (`[[side_modules]]`). */
  sideModule?: true;
}

interface ProgramPackageProjection {
  manifestSha256: string;
  arches: string[];
  cacheKeys: Record<string, string>;
  dependencyClosures: Record<string, ProgramDependencyIdentity[]>;
  members: ProgramPackageProjectionMember[];
  /** Declared fictions (sdk/fictions), absent when the package declares none. */
  fictions?: ProgramFictionDeclaration[];
}

/**
 * A package's declared fiction: behaviour Kandelo reports as provided
 * without providing it, selected by the package for its executable links.
 * Provenance only; the resolver does not act on it.
 */
export interface ProgramFictionDeclaration {
  name: string;
  reason: string;
  /** `name:key=value,...` as declared. */
  selection: string;
}

function parseProgramFictionDeclarations(
  raw: unknown,
  indexPath: string,
  packageName: string,
): ProgramFictionDeclaration[] {
  const malformed = () => new Error(
    `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} has malformed fictions`,
  );
  if (!Array.isArray(raw) || raw.length === 0) throw malformed();
  const names = new Set<string>();
  return raw.map((entry): ProgramFictionDeclaration => {
    if (
      typeof entry !== "object"
      || entry === null
      || !hasExactObjectKeys(entry, ["name", "reason", "selection"])
    ) {
      throw malformed();
    }
    const { name, reason, selection } = entry as Record<string, unknown>;
    if (
      typeof name !== "string"
      || !/^[a-z0-9][a-z0-9_-]*$/.test(name)
      || names.has(name)
      || typeof reason !== "string"
      || reason.trim() === ""
      || typeof selection !== "string"
      || !selection.startsWith(`${name}:`)
    ) {
      throw malformed();
    }
    names.add(name);
    return { name, reason, selection };
  });
}

interface ProgramDependencyIdentity {
  packageName: string;
  manifestSha256: string;
  cacheKey: string;
}

interface PackageProjectionIdentity {
  manifestSha256: string;
  cacheKeys: Record<string, string>;
}

interface SelectedPackageProjectionIdentity extends PackageProjectionIdentity {
  packageName: string;
  policyPath: string;
  manifestPath?: string;
}

interface SelectedProgramPackageProjection extends ProgramPackageProjection {
  packageName: string;
  policyPath: string;
  manifestPath?: string;
}

interface LoadedProgramPackageProjection {
  identities: Map<string, PackageProjectionIdentity>;
  packages: Map<string, ProgramPackageProjection>;
  indexPath: string;
}

interface ProgramPackageProjectionParseOptions {
  requireExactIdentitySet?: boolean;
}

interface PhysicalProgramProjectionClaim {
  packageName: string;
  projection: ProgramPackageProjection;
  selected: boolean;
}

interface SelectedProgramPackageState {
  identities: Map<string, SelectedPackageProjectionIdentity>;
  unidentifiedPackages: Map<string, string>;
  packages: Map<string, SelectedProgramPackageProjection>;
  unprojectedPackages: Map<string, string>;
  physicalProgramClaims: PhysicalProgramProjectionClaim[];
}

const PROGRAM_PACKAGE_INDEX_FORMAT = "kandelo-program-packages-v2";
const PROGRAM_PACKAGE_INDEX_FILE = "program-packages.json";

type ProgramIndexContextChecker = (
  sourceRepoRoot: string,
  registryRoots: readonly string[],
) => void;

let programIndexContextCheckerForTests: ProgramIndexContextChecker | null = null;
let bundledProgramPackageIndexPathForTests: string | null = null;
let preparedProgramIndexChecker:
  | { sourceRepoRoot: string; xtaskPath: string }
  | null = null;
let programIndexFreshnessBoundaryDepth = 0;

/**
 * @internal Compatibility hook for test fixtures.
 *
 * Registry policy is deliberately uncached. Package directories and generated
 * projections can change while Vite or a long-lived Node process is running;
 * stale negative cache entries would let a newly package-owned nested path
 * fall through to scalar resolution.
 */
export function resetBinaryResolverManifestCacheForTests(): void {
  // No-op by design.
}

/**
 * @internal Test-only substitution for the Rust source-freshness boundary.
 *
 * Tests that author deliberately synthetic projections can replace the
 * external process while still asserting when and with which ordered roots
 * the boundary runs. Production callers always execute xtask's canonical
 * manifest/cache-key implementation.
 */
export function setProgramIndexContextCheckerForTests(
  checker: ProgramIndexContextChecker | null,
): void {
  programIndexContextCheckerForTests = checker;
}

/** @internal Test-only path substitution for installed package policy. */
export function setBundledProgramPackageIndexPathForTests(
  path: string | null,
): void {
  bundledProgramPackageIndexPathForTests = path;
}

function bundledProgramPackageIndexPath(): string {
  return bundledProgramPackageIndexPathForTests
    ?? join(packageRoot(), "wasm", PROGRAM_PACKAGE_INDEX_FILE);
}

function configuredProgramRegistryRoots(): string[] | null {
  if (Object.prototype.hasOwnProperty.call(
    process.env,
    "WASM_POSIX_DEPS_REGISTRY",
  )) {
    let sourceRepoRoot: string | null = null;
    return (process.env.WASM_POSIX_DEPS_REGISTRY ?? "")
      .split(":")
      .filter(Boolean)
      .map((entry) => {
        if (entry.startsWith("~/") && process.env.HOME !== undefined) {
          return join(process.env.HOME, entry.slice(2));
        }
        if (isAbsolute(entry)) return resolve(entry);
        sourceRepoRoot ??= resolverRepoRoot();
        return resolve(sourceRepoRoot, entry);
      });
  }
  let registryRoot: string;
  try {
    registryRoot = join(resolverRepoRoot(), "packages", "registry");
  } catch {
    return null;
  }
  let defaultRegistryCarriesPackagePolicy = false;
  if (pathEntryExists(registryRoot)) {
    if (!statSync(registryRoot).isDirectory()) return [registryRoot];
    defaultRegistryCarriesPackagePolicy = readdirSync(
      registryRoot,
      { withFileTypes: true },
    )
      .filter((entry) => entry.isDirectory() || entry.isSymbolicLink())
      .some((entry) =>
        pathEntryExists(join(registryRoot, entry.name, "package.toml"))
      );
  }
  if (
    !defaultRegistryCarriesPackagePolicy
    && completeSourceCheckoutRoot() === null
    && pathEntryExists(bundledProgramPackageIndexPath())
  ) {
    // WHY: a sealed Formula-test runtime carries fetched program generations
    // and the same bundled policy as the installed host package, but it is not
    // a complete source checkout. It may also carry implementation modules at
    // historical packages/registry paths without carrying package recipes.
    // Treat that incomplete runtime as an installed-policy consumer;
    // returning a partial source registry would discard package identity and
    // make safe cache symlinks look like anonymous scalar files. An explicit
    // WASM_POSIX_DEPS_REGISTRY remains authoritative via the branch above.
    return null;
  }
  return [registryRoot];
}

function completeSourceCheckoutRoot(): string | null {
  let sourceRepoRoot: string;
  try {
    sourceRepoRoot = resolverRepoRoot();
  } catch {
    return null;
  }
  if (
    !existsSync(join(sourceRepoRoot, "tools", "xtask", "Cargo.toml"))
    || !existsSync(join(sourceRepoRoot, "scripts", "dev-shell.sh"))
  ) return null;

  // An installed npm package can live below node_modules in an unrelated
  // Kandelo source checkout. Only source-owned module locations may execute
  // that checkout's policy checker: host/ for the shared TypeScript module,
  // and scripts/ for the generated standalone resolver bundle.
  try {
    const sourceModuleDir = realpathSync(currentModuleDir());
    const realRepoRoot = realpathSync(sourceRepoRoot);
    const sourceOwned = [
      join(realRepoRoot, "host"),
      join(realRepoRoot, "scripts"),
    ].some((ownedRoot) => {
      return existsSync(ownedRoot)
        && pathIsWithin(realpathSync(ownedRoot), sourceModuleDir)
    });
    return sourceOwned ? realRepoRoot : null;
  } catch {
    return null;
  }
}

function commandFailure(
  command: string,
  args: readonly string[],
  result: ReturnType<typeof spawnSync>,
): string {
  const detail = [
    typeof result.stderr === "string" ? result.stderr.trim() : "",
    typeof result.stdout === "string" ? result.stdout.trim() : "",
    result.error?.message ?? "",
  ].filter(Boolean).join("\n");
  // A child killed by a signal has no status and usually no output; name the
  // signal, or the failure cannot be diagnosed.
  const how = result.status !== null
    ? ` with status ${result.status}`
    : result.signal
      ? ` (terminated by ${result.signal})`
      : "";
  return `${command} ${args.join(" ")} failed${how}${detail ? `:\n${detail}` : ""}`;
}

function rustHostTarget(sourceRepoRoot: string): string {
  const inDevShell = process.env.KANDELO_DEV_SHELL_TOOL_PATH !== undefined;
  const command = inDevShell ? "rustc" : "bash";
  const args = inDevShell
    ? ["-vV"]
    : [join(sourceRepoRoot, "scripts", "dev-shell.sh"), "rustc", "-vV"];
  const result = spawnSync(command, args, {
    cwd: sourceRepoRoot,
    encoding: "utf8",
  });
  if (result.status !== 0) {
    throw new Error(commandFailure(command, args, result));
  }
  const host = result.stdout
    .split(/\r?\n/)
    .find((line) => line.startsWith("host: "))
    ?.slice("host: ".length)
    .trim();
  if (!host) {
    throw new Error(
      `Could not determine the Rust host target for ${sourceRepoRoot}`,
    );
  }
  return host;
}

function requireRegularXtask(path: string): string {
  try {
    if (lstatSync(path).isFile()) return realpathSync(path);
  } catch {
    // The caller below reports the complete preparation failure.
  }
  throw new Error(`Prepared xtask is not a regular file: ${path}`);
}

/** Compiler variables a caller may set for its own C builds (see below). */
const CHECKER_BUILD_SCRUBBED_ENV = [
  "CC",
  "CXX",
  "AR",
  "CFLAGS",
  "CXXFLAGS",
  "CPPFLAGS",
  "LDFLAGS",
] as const;

/**
 * The `xtask` binary that checks and regenerates the program index for
 * `sourceRepoRoot`: `WASM_POSIX_XTASK_BIN` when set, otherwise a release
 * build in a private target directory, prepared once per process. A change
 * to its Rust inputs makes that build take minutes, so a test runner prepares
 * it once and hands the path to its workers through `WASM_POSIX_XTASK_BIN`
 * (see host/test/global-setup.ts).
 */
export function prepareProgramIndexChecker(sourceRepoRoot: string): string {
  const explicit = process.env.WASM_POSIX_XTASK_BIN;
  if (explicit !== undefined) {
    const explicitPath = isAbsolute(explicit)
      ? resolve(explicit)
      : resolve(sourceRepoRoot, explicit);
    return requireRegularXtask(explicitPath);
  }
  if (preparedProgramIndexChecker?.sourceRepoRoot === sourceRepoRoot) {
    return requireRegularXtask(preparedProgramIndexChecker.xtaskPath);
  }

  const host = rustHostTarget(sourceRepoRoot);
  // WHY a private target directory and a scrubbed compiler environment: the
  // checker's dependency graph includes C build scripts (ring) whose
  // fingerprints depend on CC and friends. Callers inherit different values
  // (the dev shell sets CC=clang; conformance runners export an absolute
  // clang path), and every change invalidates the whole release build, which
  // takes about 100 s. Building into a directory nothing else writes, with
  // those variables removed, keeps its inputs identical across callers, so
  // after the first build every preparation is Cargo's no-op.
  const checkerTargetDir = join(sourceRepoRoot, "target", "program-index-checker");
  const xtaskPath = join(
    checkerTargetDir,
    host,
    "release",
    process.platform === "win32" ? "xtask.exe" : "xtask",
  );
  // A path left by an earlier checkout state is not evidence that it contains
  // the current checker. Cargo's incremental no-op is the preparation
  // contract; pay it once per long-lived resolver process, then execute the
  // resulting binary at every public source-policy boundary.
  const cargoArgs = [
    "build",
    "--release",
    "-p",
    "xtask",
    "--target",
    host,
    "--target-dir",
    checkerTargetDir,
    "--quiet",
  ];
  const inDevShell = process.env.KANDELO_DEV_SHELL_TOOL_PATH !== undefined;
  const command = inDevShell ? "cargo" : "bash";
  const args = inDevShell
    ? cargoArgs
    : [join(sourceRepoRoot, "scripts", "dev-shell.sh"), "cargo", ...cargoArgs];
  const env = { ...process.env };
  for (const name of CHECKER_BUILD_SCRUBBED_ENV) delete env[name];
  const result = spawnSync(command, args, {
    cwd: sourceRepoRoot,
    encoding: "utf8",
    env,
  });
  if (result.status !== 0) {
    throw new Error(commandFailure(command, args, result));
  }
  preparedProgramIndexChecker = {
    sourceRepoRoot,
    xtaskPath: requireRegularXtask(xtaskPath),
  };
  return preparedProgramIndexChecker.xtaskPath;
}

function ensureProgramIndexesInSourceContext(): void {
  const sourceRepoRoot = completeSourceCheckoutRoot();
  if (sourceRepoRoot === null) return;
  const registryRoots = configuredProgramRegistryRoots();
  if (registryRoots === null) return;
  if (programIndexContextCheckerForTests) {
    programIndexContextCheckerForTests(sourceRepoRoot, registryRoots);
    return;
  }

  const xtaskPath = prepareProgramIndexChecker(sourceRepoRoot);
  // WHY: the program index is a generated artifact (gitignored), not a
  // committed one, so a source checkout keeps it current by regenerating it
  // rather than failing when it drifts. A relocated, sealed xtask still
  // contains the checkout path where it was compiled; carry the
  // already-authenticated source root in argv so every package identity input
  // comes from this protected source projection, not from compile-time or
  // caller-controlled ambient state. `program-index-context-ensure` writes only
  // when the projection has drifted, so an already-current index is untouched.
  const args = [
    "build-deps",
    "program-index-context-ensure",
    "--source-repo-root",
    sourceRepoRoot,
  ];
  const result = spawnSync(xtaskPath, args, {
    cwd: sourceRepoRoot,
    encoding: "utf8",
    env: {
      ...process.env,
      WASM_POSIX_DEPS_REGISTRY: registryRoots.join(":"),
    },
  });
  if (result.status !== 0) {
    throw new Error(
      `Failed to generate the program package source projection:\n${
        commandFailure(xtaskPath, args, result)
      }`,
    );
  }
}

/**
 * Run `operation` inside one program-index freshness boundary: the index is
 * checked (and regenerated if stale) once, and resolver calls nested inside
 * reuse that check. Exported for batch callers such as
 * scripts/check-artifact-closures.ts, which resolves every package and would
 * otherwise pay the multi-second freshness check once per package.
 */
export function withProgramIndexFreshness<T>(operation: () => T): T {
  return withFreshProgramIndexes(["programs/"], operation);
}

function withFreshProgramIndexes<T>(
  relPaths: readonly string[],
  operation: () => T,
): T {
  // SourceOnly's emitted projection owns freshness. Regenerating the default
  // registry here cannot validate it and can outlast a deferred-read timeout.
  if (
    sourceOnlyPolicyEnabled()
    || programIndexFreshnessBoundaryDepth > 0
    || !relPaths.some((relPath) => relPath.startsWith("programs/"))
  ) {
    return operation();
  }
  programIndexFreshnessBoundaryDepth += 1;
  try {
    ensureProgramIndexesInSourceContext();
    return operation();
  } finally {
    programIndexFreshnessBoundaryDepth -= 1;
  }
}

function hasExactObjectKeys(
  value: object,
  expectedKeys: readonly string[],
): boolean {
  const actual = Object.keys(value).sort();
  const expected = [...expectedKeys].sort();
  return actual.length === expected.length
    && actual.every((key, index) => key === expected[index]);
}

function readProgramPackageProjection(
  indexPath: string,
): LoadedProgramPackageProjection {
  let raw: unknown;
  try {
    raw = JSON.parse(readFileSync(indexPath, "utf8"));
  } catch (error) {
    throw new Error(
      `Invalid program package index ${indexPath}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
  return parseProgramPackageProjection(raw, indexPath);
}

function parseProgramPackageProjection(
  raw: unknown,
  indexPath: string,
  options: ProgramPackageProjectionParseOptions = {},
): LoadedProgramPackageProjection {
  if (
    typeof raw !== "object"
    || raw === null
    || !hasExactObjectKeys(raw, ["format", "identities", "packages"])
    || (raw as { format?: unknown }).format !== PROGRAM_PACKAGE_INDEX_FORMAT
    || typeof (raw as { identities?: unknown }).identities !== "object"
    || (raw as { identities?: unknown }).identities === null
    || Array.isArray((raw as { identities?: unknown }).identities)
    || typeof (raw as { packages?: unknown }).packages !== "object"
    || (raw as { packages?: unknown }).packages === null
    || Array.isArray((raw as { packages?: unknown }).packages)
  ) {
    throw new Error(
      `Invalid program package index ${indexPath}: expected ${PROGRAM_PACKAGE_INDEX_FORMAT}`,
    );
  }

  const identities = new Map<string, PackageProjectionIdentity>();
  const rawIdentities = (raw as {
    identities: Record<string, unknown>;
  }).identities;
  for (const [packageName, rawIdentity] of Object.entries(rawIdentities)) {
    safeSinglePathComponent(packageName, indexPath, "identity package name", false);
    if (
      typeof rawIdentity !== "object"
      || rawIdentity === null
      || !hasExactObjectKeys(rawIdentity, ["manifestSha256", "cacheKeys"])
      || typeof (rawIdentity as { manifestSha256?: unknown }).manifestSha256
        !== "string"
      || !/^[a-f0-9]{64}$/.test(
        (rawIdentity as { manifestSha256: string }).manifestSha256,
      )
      || typeof (rawIdentity as { cacheKeys?: unknown }).cacheKeys !== "object"
      || (rawIdentity as { cacheKeys?: unknown }).cacheKeys === null
      || Array.isArray((rawIdentity as { cacheKeys?: unknown }).cacheKeys)
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: malformed identity ${JSON.stringify(packageName)}`,
      );
    }
    const cacheKeys = (rawIdentity as {
      cacheKeys: Record<string, unknown>;
    }).cacheKeys;
    if (
      !hasExactObjectKeys(cacheKeys, ["wasm32", "wasm64"])
      || Object.values(cacheKeys).some(
        (cacheKey) =>
          typeof cacheKey !== "string" || !/^[a-f0-9]{64}$/.test(cacheKey),
      )
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: identity ${JSON.stringify(packageName)} has invalid contextual cache keys`,
      );
    }
    identities.set(packageName, {
      manifestSha256: (rawIdentity as { manifestSha256: string }).manifestSha256,
      cacheKeys: cacheKeys as Record<string, string>,
    });
  }

  const packages = new Map<string, ProgramPackageProjection>();
  const rawPackages = (raw as { packages: Record<string, unknown> }).packages;
  for (const [packageName, rawPackage] of Object.entries(rawPackages)) {
    safeSinglePathComponent(packageName, indexPath, "package name", false);
    if (
      typeof rawPackage !== "object"
      || rawPackage === null
      || !hasExactObjectKeys(rawPackage, [
        "manifestSha256",
        "arches",
        "cacheKeys",
        "dependencyClosures",
        "members",
        ...(Object.hasOwn(rawPackage, "fictions") ? ["fictions"] : []),
      ])
      || !Array.isArray((rawPackage as { arches?: unknown }).arches)
      || typeof (rawPackage as { cacheKeys?: unknown }).cacheKeys !== "object"
      || (rawPackage as { cacheKeys?: unknown }).cacheKeys === null
      || Array.isArray((rawPackage as { cacheKeys?: unknown }).cacheKeys)
      || typeof (rawPackage as { dependencyClosures?: unknown })
        .dependencyClosures !== "object"
      || (rawPackage as { dependencyClosures?: unknown })
        .dependencyClosures === null
      || Array.isArray(
        (rawPackage as { dependencyClosures?: unknown }).dependencyClosures,
      )
      || !Array.isArray((rawPackage as { members?: unknown }).members)
      || typeof (rawPackage as { manifestSha256?: unknown }).manifestSha256
        !== "string"
      || !/^[a-f0-9]{64}$/.test(
        (rawPackage as { manifestSha256: string }).manifestSha256,
      )
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: malformed package ${JSON.stringify(packageName)}`,
      );
    }
    const arches = (rawPackage as { arches: unknown[] }).arches;
    if (
      arches.length === 0
      || new Set(arches).size !== arches.length
      || arches.some((arch) => typeof arch !== "string" || !ARCH_SEGMENTS.has(arch))
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} has invalid arches`,
      );
    }
    const cacheKeys = (rawPackage as {
      cacheKeys: Record<string, unknown>;
    }).cacheKeys;
    if (
      !hasExactObjectKeys(cacheKeys, arches as string[])
      || Object.values(cacheKeys).some(
        (cacheKey) =>
          typeof cacheKey !== "string" || !/^[a-f0-9]{64}$/.test(cacheKey),
      )
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} has invalid cache keys`,
      );
    }
    const dependencyClosures = (rawPackage as {
      dependencyClosures: Record<string, unknown>;
    }).dependencyClosures;
    if (!hasExactObjectKeys(dependencyClosures, arches as string[])) {
      throw new Error(
        `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} has invalid dependency closure arches`,
      );
    }
    const parsedDependencyClosures: Record<string, ProgramDependencyIdentity[]> =
      {};
    for (const arch of arches as string[]) {
      const rawClosure = dependencyClosures[arch];
      if (!Array.isArray(rawClosure)) {
        throw new Error(
          `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} has a malformed dependency closure for ${arch}`,
        );
      }
      // Dependency order is deliberately non-semantic. Rust emits a stable
      // order for reproducible checked-in JSON, while consumers require and
      // compare a unique package-identity set.
      const seenDependencies = new Set<string>();
      parsedDependencyClosures[arch] = rawClosure.map(
        (rawDependency, dependencyIndex): ProgramDependencyIdentity => {
          if (
            typeof rawDependency !== "object"
            || rawDependency === null
            || !hasExactObjectKeys(rawDependency, [
              "packageName",
              "manifestSha256",
              "cacheKey",
            ])
            || typeof (rawDependency as { packageName?: unknown }).packageName
              !== "string"
            || typeof (rawDependency as { manifestSha256?: unknown })
              .manifestSha256 !== "string"
            || !/^[a-f0-9]{64}$/.test(
              (rawDependency as { manifestSha256: string }).manifestSha256,
            )
            || typeof (rawDependency as { cacheKey?: unknown }).cacheKey
              !== "string"
            || !/^[a-f0-9]{64}$/.test(
              (rawDependency as { cacheKey: string }).cacheKey,
            )
          ) {
            throw new Error(
              `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} dependency ${dependencyIndex + 1} for ${arch} is malformed`,
            );
          }
          const dependency = rawDependency as unknown as ProgramDependencyIdentity;
          safeSinglePathComponent(
            dependency.packageName,
            indexPath,
            `${packageName} dependency packageName`,
            false,
          );
          if (
            dependency.packageName === packageName
            || seenDependencies.has(dependency.packageName)
          ) {
            throw new Error(
              `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} dependency closure for ${arch} must contain unique dependencies other than itself`,
            );
          }
          seenDependencies.add(dependency.packageName);
          const contextualIdentity = identities.get(dependency.packageName);
          if (
            !contextualIdentity
            || contextualIdentity.manifestSha256
              !== dependency.manifestSha256
            || contextualIdentity.cacheKeys[arch] !== dependency.cacheKey
          ) {
            throw new Error(
              `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} dependency ${JSON.stringify(dependency.packageName)} for ${arch} does not match the index's authoritative contextual identity`,
            );
          }
          return dependency;
        },
      );
    }
    const members = (rawPackage as { members: unknown[] }).members.map(
      (rawMember, memberIndex): ProgramPackageProjectionMember => {
        if (
          typeof rawMember !== "object"
          || rawMember === null
          || (
            (rawMember as { kind?: unknown }).kind !== "output"
            && (rawMember as { kind?: unknown }).kind !== "runtime-file"
          )
          || typeof (rawMember as { sourceArtifact?: unknown }).sourceArtifact
            !== "string"
          || typeof (rawMember as { mirrorPath?: unknown }).mirrorPath !== "string"
        ) {
          throw new Error(
            `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} member ${memberIndex + 1} is malformed`,
          );
        }
        const member = rawMember as Record<string, unknown>;
        const expectedMemberKeys = member.kind === "output"
          ? [
            "kind",
            "sourceArtifact",
            "mirrorPath",
            "outputName",
            "forkInstrumentation",
            ...(Object.hasOwn(member, "originalWasm") ? ["originalWasm"] : []),
          ]
          : [
            "kind",
            "sourceArtifact",
            "mirrorPath",
            "guestPath",
            "mode",
            ...(Object.hasOwn(member, "sideModule") ? ["sideModule"] : []),
          ];
        if (!hasExactObjectKeys(member, expectedMemberKeys)) {
          throw new Error(
            `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} member ${memberIndex + 1} has unknown or missing fields`,
          );
        }
        portableArtifactPath(
          member.sourceArtifact as string,
          indexPath,
          `${packageName} sourceArtifact`,
        );
        portableArtifactPath(
          member.mirrorPath as string,
          indexPath,
          `${packageName} mirrorPath`,
        );
        if (member.kind === "output") {
          if (
            typeof member.outputName !== "string"
            || (
              member.forkInstrumentation !== "auto"
              && member.forkInstrumentation !== "disabled"
            )
          ) {
            throw new Error(
              `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} output member lacks outputName or forkInstrumentation`,
            );
          }
          safeSinglePathComponent(
            member.outputName,
            indexPath,
            `${packageName} outputName`,
          );
          if (Object.hasOwn(member, "originalWasm")) {
            if (typeof member.originalWasm !== "string") {
              throw new Error(`Invalid program package index ${indexPath}: originalWasm must be a portable artifact path`);
            }
            portableArtifactPath(member.originalWasm, indexPath, `${packageName} originalWasm`);
          }
        } else if (
          typeof member.guestPath !== "string"
          || !isWellFormedUnicode(member.guestPath)
          || !member.guestPath.startsWith("/")
          || !Number.isInteger(member.mode)
          || (member.mode as number) < 0
          || (member.mode as number) > 0o777
          || (Object.hasOwn(member, "sideModule") && member.sideModule !== true)
        ) {
          throw new Error(
            `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} runtime member lacks valid guestPath or mode, or has an invalid sideModule`,
          );
        }
        return member as unknown as ProgramPackageProjectionMember;
      },
    );
    if (
      members.length === 0
      || members.some((member) => member.mirrorPath.split("/")[0] === ".originals")
      || new Set(members.map((member) => member.sourceArtifact)).size
        !== members.length
      || new Set(members.map((member) => member.mirrorPath)).size
        !== members.length
      || (
        members.length === 1
        && members[0]!.mirrorPath.includes("/")
      )
      || (
        members.length > 1
        && members.some(
          (member) => !member.mirrorPath.startsWith(`${packageName}/`),
        )
      )
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} members are empty, collide, or violate scalar/package-directory layout`,
      );
    }
    const originalArtifacts: string[] = [];
    for (const member of members) {
      if (member.originalWasm === undefined) continue;
      for (const artifact of [...members.map((member) => member.sourceArtifact), ...originalArtifacts]) {
        if (artifact === member.originalWasm || artifact.startsWith(`${member.originalWasm}/`) || member.originalWasm.startsWith(`${artifact}/`)) {
          throw new Error(`Invalid program package index ${indexPath}: originalWasm collides with another artifact`);
        }
      }
      originalArtifacts.push(member.originalWasm);
    }
    const manifestSha256 =
      (rawPackage as { manifestSha256: string }).manifestSha256;
    const identity = identities.get(packageName);
    if (
      !identity
      || identity.manifestSha256 !== manifestSha256
      || (arches as string[]).some(
        (arch) => identity.cacheKeys[arch] !== cacheKeys[arch],
      )
    ) {
      throw new Error(
        `Invalid program package index ${indexPath}: package ${JSON.stringify(packageName)} does not match its contextual package identity`,
      );
    }
    const fictions = Object.hasOwn(rawPackage, "fictions")
      ? parseProgramFictionDeclarations(
        (rawPackage as { fictions: unknown }).fictions,
        indexPath,
        packageName,
      )
      : undefined;
    packages.set(packageName, {
      manifestSha256,
      arches: arches as string[],
      cacheKeys: cacheKeys as Record<string, string>,
      dependencyClosures: parsedDependencyClosures,
      members,
      ...(fictions ? { fictions } : {}),
    });
  }
  const requiredIdentities = new Set(packages.keys());
  for (const projection of packages.values()) {
    for (const closure of Object.values(projection.dependencyClosures)) {
      for (const dependency of closure) {
        requiredIdentities.add(dependency.packageName);
      }
    }
  }
  if (
    options.requireExactIdentitySet
    && (
      identities.size !== requiredIdentities.size
      || [...identities.keys()].some((name) => !requiredIdentities.has(name))
    )
  ) {
    throw new Error(
      `Invalid program package index ${indexPath}: identities must be the exact package/dependency identity set`,
    );
  }
  return { identities, packages, indexPath };
}

const SOURCE_ONLY_RESOLUTION_POLICY = "source-only-v1";
const SOURCE_ONLY_PROJECTION_FORMAT =
  "kandelo-source-only-program-projection-v1";
const SOURCE_ONLY_PROJECTION_REL_PATH =
  ".kandelo/source-only-program-projection-v1.json";
const SOURCE_ONLY_PROJECTION_MAX_BYTES = 16 * 1024 * 1024;
// Vite and Node ultimately need one artifact resident in memory. Keep a
// deterministic ceiling well above today's largest browser rootfs while an
// aggregate remains untrusted input.
const SOURCE_ONLY_MEMBER_MAX_BYTES = 512 * 1024 * 1024;

interface SourceOnlyProjectionMember {
  sourceArtifact: string;
  mirrorPath: string;
  mode: number;
  size: number;
  sha256: string;
  forkInstrumentation: "auto" | "disabled" | null;
  associatedOriginal: boolean;
  /** A library's declared side module or variant (artifactPolicyApplies). */
  sideModule: boolean;
}

function originalCompanionRelPath(packageName: string, arch: string, cacheKey: string, artifact: string): string {
  return `programs/${arch}/.originals/${packageName}/${cacheKey}/${artifact}`;
}

export interface ProgramOriginalWasmArtifact {
  packageName: string;
  relPath: string;
  sourceArtifact: string;
  cacheKey: string;
  mode: number;
  size: number;
  sha256: string;
}

export interface ResolvedProgramOriginalWasmArtifact extends ProgramOriginalWasmArtifact {
  path: string;
}

interface SourceOnlyProjectionNode {
  packageName: string;
  targetArch: string;
  manifestSha256: string;
  cacheKeySha256: string;
  cacheReceiptSha256: string;
  members: SourceOnlyProjectionMember[];
}

interface LoadedSourceOnlyProjection {
  root: string;
  projectionPath: string;
  projection: LoadedProgramPackageProjection;
  nodes: SourceOnlyProjectionNode[];
  ownerByMirrorPath: Map<string, SourceOnlyProjectionNode>;
}

/** Immutable bytes captured from one fully validated SourceOnly node. */
export interface SourceOnlyBinarySnapshot {
  relPath: string;
  sha256: string;
  bytes: Uint8Array;
}

/**
 * A receipt authority parsed once and reused while it stays current. Each
 * batch of captures is validated against one in-memory authority, so a batch
 * never mixes two generations. When a producer replaces the aggregate (a
 * partial or local build rewrites the projection and its members), the next
 * batch reads the new authority: a long-lived consumer such as the dev
 * server then serves the new members instead of failing every rebuilt one
 * as "member size is A, expected B" until it restarts.
 */
export interface SourceOnlyBinarySnapshotSession {
  snapshots(
    relPaths: readonly string[],
    maxTotalBytes: number,
  ): Array<SourceOnlyBinarySnapshot | null>;
  /**
   * The identity of the authority the next batch will read (re-checked on
   * each call). It changes when the producer replaced the aggregate, so a
   * consumer that retains captures knows to drop them.
   */
  authority?(): string;
}

function sourceOnlyPolicyEnabled(): boolean {
  return process.env.WASM_POSIX_RESOLUTION_POLICY
    === SOURCE_ONLY_RESOLUTION_POLICY;
}

/**
 * Return the sole browser/Node artifact root under SourceOnlyV1.
 *
 * The spelling is deliberately required to already be canonical. Accepting a
 * lexical alias here would let the producer and consumer describe different
 * directory capabilities even when they happen to reach the same inode.
 */
export function sourceOnlyBinaryRoot(): string | null {
  if (!sourceOnlyPolicyEnabled()) return null;
  const configured = process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
  if (configured === undefined || configured.length === 0) {
    throw new Error(
      `${SOURCE_ONLY_RESOLUTION_POLICY} requires WASM_POSIX_SOURCE_ONLY_BINARY_ROOT`,
    );
  }
  if (!isAbsolute(configured)) {
    throw new Error(
      `WASM_POSIX_SOURCE_ONLY_BINARY_ROOT must be absolute under ${SOURCE_ONLY_RESOLUTION_POLICY}: ${JSON.stringify(configured)}`,
    );
  }
  const lexical = resolve(configured);
  if (lexical !== configured) {
    throw new Error(
      `WASM_POSIX_SOURCE_ONLY_BINARY_ROOT must use its normalized canonical spelling: ${JSON.stringify(configured)}`,
    );
  }
  try {
    const metadata = lstatSync(lexical);
    if (!metadata.isDirectory() || metadata.isSymbolicLink()) {
      throw new Error("root is not a real directory");
    }
    const canonical = realpathSync(lexical);
    if (canonical !== lexical) {
      throw new Error(`canonical path is ${canonical}`);
    }
    return canonical;
  } catch (error) {
    throw new Error(
      `Invalid WASM_POSIX_SOURCE_ONLY_BINARY_ROOT ${JSON.stringify(configured)}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
}

type FileMetadata = ReturnType<typeof fstatSync>;

function sameStableFileMetadata(
  left: FileMetadata,
  right: FileMetadata,
): boolean {
  return left.dev === right.dev
    && left.ino === right.ino
    && left.nlink === right.nlink
    && left.mode === right.mode
    && left.size === right.size
    && left.mtimeMs === right.mtimeMs
    && left.ctimeMs === right.ctimeMs;
}

function requireStableNamedFile(
  path: string,
  opened: FileMetadata,
  label: string,
): void {
  const named = lstatSync(path);
  if (
    !named.isFile()
    || named.isSymbolicLink()
    || realpathSync(path) !== resolve(path)
    || !sameStableFileMetadata(opened, named)
  ) {
    throw new Error(`${label} changed or crosses a symlink: ${path}`);
  }
}

function readStableProjectionAuthority(path: string): Buffer {
  let descriptor: number | null = null;
  try {
    descriptor = openSync(
      path,
      fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0),
    );
    const before = fstatSync(descriptor);
    if (!before.isFile()) {
      throw new Error("authority is not a regular file");
    }
    if ((before.mode & 0o7777) !== 0o644) {
      throw new Error(
        `authority mode is ${(before.mode & 0o7777).toString(8)}, expected 644`,
      );
    }
    if (
      before.size < 0
      || !Number.isSafeInteger(before.size)
      || before.size > SOURCE_ONLY_PROJECTION_MAX_BYTES
    ) {
      throw new Error(
        `authority is ${before.size} bytes, exceeding the ${SOURCE_ONLY_PROJECTION_MAX_BYTES}-byte limit`,
      );
    }
    const bytes = Buffer.alloc(before.size);
    let offset = 0;
    while (offset < bytes.length) {
      const count = readSync(
        descriptor,
        bytes,
        offset,
        bytes.length - offset,
        offset,
      );
      if (count === 0) throw new Error("authority ended during its stable read");
      offset += count;
    }
    const after = fstatSync(descriptor);
    if (!sameStableFileMetadata(before, after)) {
      throw new Error("authority changed during its stable read");
    }
    requireStableNamedFile(path, after, "Source-only projection authority");
    return bytes;
  } catch (error) {
    throw new Error(
      `Invalid source-only projection authority ${path}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  } finally {
    if (descriptor !== null) closeSync(descriptor);
  }
}

function comparePortableTuple(
  left: readonly string[],
  right: readonly string[],
): number {
  for (let index = 0; index < Math.max(left.length, right.length); index++) {
    const leftValue = left[index] ?? "";
    const rightValue = right[index] ?? "";
    const comparison = Buffer.compare(
      Buffer.from(leftValue, "utf8"),
      Buffer.from(rightValue, "utf8"),
    );
    if (comparison !== 0) return comparison;
  }
  return 0;
}

interface SourceOnlyClaimedPathNode {
  ownerPath: string | null;
  firstDescendantPath: string | null;
  children: Map<string, SourceOnlyClaimedPathNode>;
}

function emptySourceOnlyClaimedPathNode(): SourceOnlyClaimedPathNode {
  return {
    ownerPath: null,
    firstDescendantPath: null,
    children: new Map(),
  };
}

/** Claim one portable path in time linear in its component count. */
function claimSourceOnlyMirrorPath(
  root: SourceOnlyClaimedPathNode,
  mirrorPath: string,
  projectionPath: string,
): void {
  let cursor = root;
  const lineage = [root];
  for (const component of mirrorPath.split("/")) {
    if (cursor.ownerPath !== null) {
      throw sourceOnlyProjectionError(
        projectionPath,
        `materialized member paths conflict: ${JSON.stringify(cursor.ownerPath)} and ${JSON.stringify(mirrorPath)}`,
      );
    }
    let child = cursor.children.get(component);
    if (child === undefined) {
      child = emptySourceOnlyClaimedPathNode();
      cursor.children.set(component, child);
    }
    cursor = child;
    lineage.push(cursor);
  }
  const conflict = cursor.ownerPath ?? cursor.firstDescendantPath;
  if (conflict !== null) {
    throw sourceOnlyProjectionError(
      projectionPath,
      `materialized member paths conflict: ${JSON.stringify(conflict)} and ${JSON.stringify(mirrorPath)}`,
    );
  }
  cursor.ownerPath = mirrorPath;
  for (const node of lineage) node.firstDescendantPath ??= mirrorPath;
}

function sourceOnlyProjectionError(path: string, detail: string): Error {
  return new Error(`Invalid source-only projection authority ${path}: ${detail}`);
}

function readSourceOnlyProjection(): LoadedSourceOnlyProjection {
  const root = sourceOnlyBinaryRoot();
  if (root === null) {
    throw new Error("Source-only projection requested outside source-only-v1");
  }
  return readSourceOnlyProjectionAt(root);
}

/**
 * Parse the SourceOnly projection authority that lives inside `root`.
 *
 * Split out from `readSourceOnlyProjection` so the ambient
 * `source-only-generation` candidate tier can authenticate a package closure
 * out of the generation it is already offering, without asserting the
 * `WASM_POSIX_RESOLUTION_POLICY=source-only-v1` *policy*. Those are different
 * claims: the policy says "serve nothing that is not in this projection",
 * which is the browser build's hermetic contract; the tier only needs "these
 * exact bytes belong to this package generation", which the same authority
 * answers. `root` must already be the canonical generation root.
 */
function readSourceOnlyProjectionAt(root: string): LoadedSourceOnlyProjection {
  const metadataRoot = join(root, ".kandelo");
  try {
    const metadata = lstatSync(metadataRoot);
    if (
      !metadata.isDirectory()
      || metadata.isSymbolicLink()
      || realpathSync(metadataRoot) !== metadataRoot
    ) {
      throw new Error("metadata parent is not a canonical real directory");
    }
  } catch (error) {
    throw sourceOnlyProjectionError(
      join(root, SOURCE_ONLY_PROJECTION_REL_PATH),
      `invalid .kandelo directory: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
  const projectionPath = join(root, SOURCE_ONLY_PROJECTION_REL_PATH);
  let raw: unknown;
  try {
    const bytes = readStableProjectionAuthority(projectionPath);
    let json: string;
    try {
      json = new TextDecoder("utf-8", {
        fatal: true,
        ignoreBOM: true,
      }).decode(bytes);
    } catch {
      throw new Error("authority is not valid UTF-8");
    }
    raw = JSON.parse(json);
  } catch (error) {
    if (
      error instanceof Error
      && error.message.startsWith("Invalid source-only projection authority")
    ) throw error;
    throw sourceOnlyProjectionError(
      projectionPath,
      error instanceof Error ? error.message : String(error),
    );
  }
  if (
    typeof raw !== "object"
    || raw === null
    || Array.isArray(raw)
    || !hasExactObjectKeys(raw, [
      "format",
      "projection",
      "graphAuthoritySha256",
      "nodes",
    ])
    || (raw as { format?: unknown }).format !== SOURCE_ONLY_PROJECTION_FORMAT
    || typeof (raw as { graphAuthoritySha256?: unknown })
      .graphAuthoritySha256 !== "string"
    || !/^[a-f0-9]{64}$/.test(
      (raw as { graphAuthoritySha256: string }).graphAuthoritySha256,
    )
    || !Array.isArray((raw as { nodes?: unknown }).nodes)
  ) {
    throw sourceOnlyProjectionError(
      projectionPath,
      `expected exact ${SOURCE_ONLY_PROJECTION_FORMAT} fields`,
    );
  }

  const projection = parseProgramPackageProjection(
    (raw as { projection: unknown }).projection,
    `${projectionPath}#projection`,
    { requireExactIdentitySet: true },
  );
  for (const [packageName, packageProjection] of projection.packages) {
    if (
      packageProjection.arches.some((arch, index, arches) =>
        index > 0
        && comparePortableTuple([arches[index - 1]!], [arch]) >= 0
      )
    ) {
      throw sourceOnlyProjectionError(
        projectionPath,
        `program projection ${JSON.stringify(packageName)} architectures are not canonically sorted`,
      );
    }
  }
  const nodes: SourceOnlyProjectionNode[] = [];
  const nodeByKey = new Map<string, SourceOnlyProjectionNode>();
  const ownerByMirrorPath = new Map<string, SourceOnlyProjectionNode>();
  const claimedMirrorPaths = emptySourceOnlyClaimedPathNode();
  let previousNodeTuple: readonly string[] | null = null;
  const rawNodes = (raw as { nodes: unknown[] }).nodes;
  for (const [nodeIndex, rawNode] of rawNodes.entries()) {
    if (
      typeof rawNode !== "object"
      || rawNode === null
      || Array.isArray(rawNode)
      || !hasExactObjectKeys(rawNode, [
        "node",
        "manifestSha256",
        "cacheKeySha256",
        "cacheReceiptSha256",
        "members",
      ])
      || typeof (rawNode as { node?: unknown }).node !== "object"
      || (rawNode as { node?: unknown }).node === null
      || Array.isArray((rawNode as { node?: unknown }).node)
      || !hasExactObjectKeys(
        (rawNode as { node: object }).node,
        ["kind", "name", "targetArch"],
      )
      || (rawNode as { node: { kind?: unknown } }).node.kind !== "package"
      || typeof (rawNode as { node: { name?: unknown } }).node.name !== "string"
      || typeof (rawNode as { node: { targetArch?: unknown } }).node.targetArch
        !== "string"
      || !ARCH_SEGMENTS.has(
        (rawNode as { node: { targetArch: string } }).node.targetArch,
      )
      || !Array.isArray((rawNode as { members?: unknown }).members)
    ) {
      throw sourceOnlyProjectionError(
        projectionPath,
        `node ${nodeIndex + 1} is malformed`,
      );
    }
    const packageName = (rawNode as { node: { name: string } }).node.name;
    const targetArch =
      (rawNode as { node: { targetArch: string } }).node.targetArch;
    safeSinglePathComponent(
      packageName,
      projectionPath,
      `node ${nodeIndex + 1} package name`,
      false,
    );
    const nodeTuple = [packageName, targetArch] as const;
    if (
      previousNodeTuple !== null
      && comparePortableTuple(previousNodeTuple, nodeTuple) >= 0
    ) {
      throw sourceOnlyProjectionError(
        projectionPath,
        "nodes must be uniquely sorted by (name, targetArch)",
      );
    }
    previousNodeTuple = nodeTuple;
    const nodeRecord = rawNode as Record<string, unknown>;
    for (const digestField of [
      "manifestSha256",
      "cacheKeySha256",
      "cacheReceiptSha256",
    ] as const) {
      if (
        typeof nodeRecord[digestField] !== "string"
        || !/^[a-f0-9]{64}$/.test(nodeRecord[digestField] as string)
      ) {
        throw sourceOnlyProjectionError(
          projectionPath,
          `node ${nodeIndex + 1} has invalid ${digestField}`,
        );
      }
    }
    const identity = projection.identities.get(packageName);
    if (identity && (
      identity.manifestSha256 !== nodeRecord.manifestSha256
      || identity.cacheKeys[targetArch] !== nodeRecord.cacheKeySha256
    )) {
      throw sourceOnlyProjectionError(
        projectionPath,
        `node ${JSON.stringify(packageName)} (${targetArch}) does not match the projection identity`,
      );
    }

    const members: SourceOnlyProjectionMember[] = [];
    let previousMemberTuple: readonly string[] | null = null;
    for (
      const [memberIndex, rawMember] of
        (nodeRecord.members as unknown[]).entries()
    ) {
      if (
        typeof rawMember !== "object"
        || rawMember === null
        || Array.isArray(rawMember)
        || !hasExactObjectKeys(rawMember, [
          "sourceArtifact",
          "mirrorPath",
          "mode",
          "size",
          "sha256",
        ])
        || typeof (rawMember as { sourceArtifact?: unknown }).sourceArtifact
          !== "string"
        || typeof (rawMember as { mirrorPath?: unknown }).mirrorPath !== "string"
        || !Number.isInteger((rawMember as { mode?: unknown }).mode)
        || (rawMember as { mode: number }).mode < 0
        || (rawMember as { mode: number }).mode > 0o7777
        || !Number.isSafeInteger((rawMember as { size?: unknown }).size)
        || (rawMember as { size: number }).size < 0
        || (rawMember as { size: number }).size
          > SOURCE_ONLY_MEMBER_MAX_BYTES
        || typeof (rawMember as { sha256?: unknown }).sha256 !== "string"
        || !/^[a-f0-9]{64}$/.test(
          (rawMember as { sha256: string }).sha256,
        )
      ) {
        throw sourceOnlyProjectionError(
          projectionPath,
          `node ${JSON.stringify(packageName)} member ${memberIndex + 1} is malformed or exceeds the ${SOURCE_ONLY_MEMBER_MAX_BYTES}-byte artifact limit`,
        );
      }
      const memberRecord = rawMember as {
        sourceArtifact: string;
        mirrorPath: string;
        mode: number;
        size: number;
        sha256: string;
      };
      portableArtifactPath(
        memberRecord.sourceArtifact,
        projectionPath,
        `${packageName} sourceArtifact`,
      );
      requirePortableResolverPath(memberRecord.mirrorPath);
      const memberTuple = [
        memberRecord.mirrorPath,
        memberRecord.sourceArtifact,
      ] as const;
      if (
        previousMemberTuple !== null
        && comparePortableTuple(previousMemberTuple, memberTuple) >= 0
      ) {
        throw sourceOnlyProjectionError(
          projectionPath,
          `node ${JSON.stringify(packageName)} members must be uniquely sorted by (mirrorPath, sourceArtifact)`,
        );
      }
      previousMemberTuple = memberTuple;
      claimSourceOnlyMirrorPath(
        claimedMirrorPaths,
        memberRecord.mirrorPath,
        projectionPath,
      );
      const member: SourceOnlyProjectionMember = {
        ...memberRecord,
        forkInstrumentation: null,
        associatedOriginal: false,
        sideModule: false,
      };
      members.push(member);
    }
    const node: SourceOnlyProjectionNode = {
      packageName,
      targetArch,
      manifestSha256: nodeRecord.manifestSha256 as string,
      cacheKeySha256: nodeRecord.cacheKeySha256 as string,
      cacheReceiptSha256: nodeRecord.cacheReceiptSha256 as string,
      members,
    };
    const projectedProgram = projection.packages.get(packageName);
    const isExactProgramNode =
      projectedProgram?.arches.includes(targetArch) ?? false;
    const isRootMirrorNode =
      !projection.packages.has(packageName)
      && packageName === "kernel"
      && members.length === 1
      && !members[0]!.mirrorPath.includes("/");
    // Modules the local-build engine projects at the root but the package
    // resolver does not model: today only the standalone VFS image writer,
    // which `crates/kandelo-image-module/build-wasm.sh` builds out-of-band and
    // which carries no `packages/registry/<name>/build.toml`, so it never
    // appears in the v2 `projection.packages` map. Admit it as its own
    // root-level member node so every host resolves it through the same pinned
    // projection as `kernel.wasm`.
    //
    // This must list every module in `CORESIDENT_SIDE_MODULES`
    // (`tools/xtask/src/local_build.rs`; a cargo test checks the two agree).
    // A module the engine projects but this table omits makes the WHOLE
    // manifest unreadable, because the parse throws before any binary
    // resolves.
    //
    // An explicit allowlist rather than "any root-level member": this
    // check is what stops an arbitrary node in an untrusted projection from
    // claiming a root path, so it must enumerate what is permitted.
    const standaloneModuleArtifacts: Record<string, readonly string[]> = {
      "kandelo-image-module": [
        "kandelo_image_module32.wasm",
        "kandelo_image_module_positioned32.wasm",
      ],
      "kandelo-program-policy": ["kandelo_program_policy32.wasm"],
      "kandelo-gpu-executor": ["kandelo_gpu_executor32.wasm"],
    };
    const allowedStandaloneArtifacts = standaloneModuleArtifacts[packageName];
    const isStandaloneModuleNode =
      !projection.packages.has(packageName)
      && allowedStandaloneArtifacts !== undefined
      && members.length === allowedStandaloneArtifacts.length
      && allowedStandaloneArtifacts.every((path) =>
        members.some((member) => member.mirrorPath === path));
    if (!isExactProgramNode && !isRootMirrorNode && !isStandaloneModuleNode) {
      throw sourceOnlyProjectionError(
        projectionPath,
        `node ${JSON.stringify(packageName)} (${targetArch}) is neither an exact v2 program node nor a root-mirror package`,
      );
    }
    const nodeKey = `${packageName}\0${targetArch}`;
    nodeByKey.set(nodeKey, node);
    for (const member of members) ownerByMirrorPath.set(member.mirrorPath, node);
    nodes.push(node);
  }

  for (const [packageName, packageProjection] of projection.packages) {
    for (const arch of packageProjection.arches) {
      const node = nodeByKey.get(`${packageName}\0${arch}`);
      if (!node) {
        throw sourceOnlyProjectionError(
          projectionPath,
          `program projection ${JSON.stringify(packageName)} (${arch}) has no aggregate node`,
        );
      }
      const expectedByPath = new Map<string, {
        declaration: ProgramPackageProjectionMember;
        sourceArtifact: string;
        associatedOriginal: boolean;
      }>(
        packageProjection.members.map((member) => [
          `programs/${arch}/${member.mirrorPath}`,
          { declaration: member, sourceArtifact: member.sourceArtifact, associatedOriginal: false },
        ]),
      );
      for (const member of packageProjection.members) {
        if (member.originalWasm === undefined) continue;
        expectedByPath.set(originalCompanionRelPath(packageName, arch, node.cacheKeySha256, member.originalWasm), {
          declaration: member,
          sourceArtifact: member.originalWasm,
          associatedOriginal: true,
        });
      }
      if (
        node.members.length !== expectedByPath.size
        || node.members.some((member) => {
          const expected = expectedByPath.get(member.mirrorPath);
          if (!expected || expected.sourceArtifact !== member.sourceArtifact) {
            return true;
          }
          if (expected.associatedOriginal && (member.mode & 0o7333) !== 0) {
            return true;
          }
          if (!expected.associatedOriginal && expected.declaration.kind === "runtime-file" && expected.declaration.mode !== member.mode) {
            return true;
          }
          member.associatedOriginal = expected.associatedOriginal;
          member.forkInstrumentation = !expected.associatedOriginal && expected.declaration.kind === "output"
            ? expected.declaration.forkInstrumentation ?? null
            : null;
          member.sideModule = !expected.associatedOriginal && expected.declaration.kind === "runtime-file"
            && expected.declaration.sideModule === true;
          return false;
        })
      ) {
        throw sourceOnlyProjectionError(
          projectionPath,
          `aggregate node ${JSON.stringify(packageName)} (${arch}) is not a 1:1 materialization of its program projection`,
        );
      }
    }
  }

  return { root, projectionPath, projection, nodes, ownerByMirrorPath };
}

function validateSourceOnlyMember(
  loaded: LoadedSourceOnlyProjection,
  member: SourceOnlyProjectionMember,
  captureBytes = false,
): { path: string; bytes: Buffer | null } {
  const candidate = join(loaded.root, ...member.mirrorPath.split("/"));
  let descriptor: number | null = null;
  try {
    descriptor = openSync(
      candidate,
      fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0),
    );
    const before = fstatSync(descriptor);
    if (!before.isFile()) throw new Error("member is not a regular file");
    if ((before.mode & 0o7777) !== member.mode) {
      throw new Error(
        `member mode is ${(before.mode & 0o7777).toString(8)}, expected ${member.mode.toString(8)}`,
      );
    }
    if (before.size !== member.size) {
      throw new Error(
        `member size is ${before.size}, expected ${member.size}`,
      );
    }
    const inspectArtifactBytes = !member.associatedOriginal && !member.sideModule && (
      member.mirrorPath.endsWith(".wasm")
      || member.mirrorPath.endsWith(".vfs")
      || member.mirrorPath.endsWith(".vfs.zst")
      || member.mirrorPath.endsWith(".kandelo-disk"));
    const retainedBytes = captureBytes || inspectArtifactBytes
      ? Buffer.alloc(member.size)
      : null;
    const chunk = retainedBytes ??
      Buffer.alloc(Math.min(1024 * 1024, Math.max(1, member.size)));
    const digest = createHash("sha256");
    let offset = 0;
    while (offset < member.size) {
      const bufferOffset = retainedBytes === null ? 0 : offset;
      const count = readSync(
        descriptor,
        chunk,
        bufferOffset,
        Math.min(chunk.length, member.size - offset),
        offset,
      );
      if (count === 0) throw new Error("member ended during its stable read");
      digest.update(chunk.subarray(bufferOffset, bufferOffset + count));
      offset += count;
    }
    const after = fstatSync(descriptor);
    if (!sameStableFileMetadata(before, after)) {
      throw new Error("member changed during its stable read");
    }
    requireStableNamedFile(candidate, after, "Source-only materialized member");
    const actualSha256 = digest.digest("hex");
    if (actualSha256 !== member.sha256) {
      throw new Error(
        `member sha256 is ${actualSha256}, expected ${member.sha256}`,
      );
    }
    if (
      retainedBytes !== null
      && !member.associatedOriginal
      && hasBinaryArtifactPolicyFailuresForBytes(
        retainedBytes,
        member.mirrorPath,
        member.forkInstrumentation,
        member.sideModule,
      )
    ) {
      throw new Error("member is rejected by artifact policy");
    }
    return {
      path: candidate,
      bytes: captureBytes ? retainedBytes : null,
    };
  } catch (error) {
    throw new Error(
      `Source-only package member ${JSON.stringify(member.mirrorPath)} is invalid: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  } finally {
    if (descriptor !== null) closeSync(descriptor);
  }
}

function resolveSourceOnlyBinary(
  relPath: string,
  loaded = readSourceOnlyProjection(),
): string {
  const adjusted = applyDefaultArch(relPath);
  const owner = loaded.ownerByMirrorPath.get(adjusted);
  if (!owner) {
    throw new BinaryNotFoundError(
      `Package artifacts not found in source-only projection: ${adjusted}`,
    );
  }
  const validated = validateSourceOnlyNode(loaded, owner);
  const resolved = validated.get(adjusted);
  if (!resolved) {
    throw new Error(
      `Source-only package closure for ${JSON.stringify(owner.packageName)} omitted ${JSON.stringify(adjusted)}`,
    );
  }
  return resolved;
}

function validateSourceOnlyNode(
  loaded: LoadedSourceOnlyProjection,
  owner: SourceOnlyProjectionNode,
): Map<string, string> {
  const validated = new Map<string, string>();
  for (const member of owner.members) {
    validated.set(
      member.mirrorPath,
      validateSourceOnlyMember(loaded, member).path,
    );
  }
  return validated;
}

export function createSourceOnlyBinarySnapshotSession():
  SourceOnlyBinarySnapshotSession {
  if (!sourceOnlyPolicyEnabled()) {
    throw new Error(
      "Source-only binary snapshots require source-only-v1 resolution",
    );
  }
  // The aggregate's file identity. A producer replaces it atomically
  // (a new inode) or rewrites it (a new size or mtime); either changes this.
  const projectionPath = join(
    sourceOnlyBinaryRoot()!,
    SOURCE_ONLY_PROJECTION_REL_PATH,
  );
  const fileIdentity = (): string => {
    const metadata = statSync(projectionPath, { bigint: true });
    return `${metadata.dev}:${metadata.ino}:${metadata.size}:${metadata.mtimeNs}:${metadata.ctimeNs}`;
  };
  let identity = fileIdentity();
  let loaded = readSourceOnlyProjection();
  const current = (): LoadedSourceOnlyProjection => {
    const now = fileIdentity();
    if (now !== identity) {
      // Read after the stat: if the file changes again in between, the
      // next call sees a newer identity and reads once more.
      loaded = readSourceOnlyProjection();
      identity = now;
    }
    return loaded;
  };
  return {
    authority() {
      current();
      return identity;
    },
    snapshots(relPaths, maxTotalBytes) {
      const loaded = current();
      if (!Number.isSafeInteger(maxTotalBytes) || maxTotalBytes < 0) {
        throw new Error(
          `SourceOnly snapshot total-byte limit must be a non-negative safe integer: ${maxTotalBytes}`,
        );
      }
      const adjustedPaths = relPaths.map(applyDefaultArch);
      const requestedPaths = new Set(adjustedPaths);
      let requestedBytes = 0;
      for (const adjusted of requestedPaths) {
        const owner = loaded.ownerByMirrorPath.get(adjusted);
        const member = owner?.members.find(
          (candidate) => candidate.mirrorPath === adjusted,
        );
        if (member === undefined) continue;
        requestedBytes += member.size;
        if (requestedBytes > maxTotalBytes) {
          throw new Error(
            `SourceOnly snapshot batch exceeds the ${maxTotalBytes}-byte total retained-byte limit`,
          );
        }
      }

      const capturedByPath = new Map<string, SourceOnlyBinarySnapshot>();
      const requestedOwners = new Set<SourceOnlyProjectionNode>();
      for (const adjusted of requestedPaths) {
        const owner = loaded.ownerByMirrorPath.get(adjusted);
        if (owner !== undefined) requestedOwners.add(owner);
      }
      for (const owner of requestedOwners) {
        for (const member of owner.members) {
          const capture = requestedPaths.has(member.mirrorPath);
          const validated = validateSourceOnlyMember(loaded, member, capture);
          if (!capture) continue;
          if (validated.bytes === null) {
            throw new Error(
              `Source-only snapshot capture omitted ${JSON.stringify(member.mirrorPath)}`,
            );
          }
          capturedByPath.set(member.mirrorPath, {
            relPath: member.mirrorPath,
            sha256: member.sha256,
            bytes: validated.bytes,
          });
        }
      }
      return adjustedPaths.map((adjusted) =>
        capturedByPath.get(adjusted) ?? null
      );
    },
  };
}

/**
 * Capture one aggregate-owned artifact while validating its complete owning
 * node. Prefer a session for multiple captures so they share one authority.
 */
export function snapshotSourceOnlyBinary(
  relPath: string,
): SourceOnlyBinarySnapshot {
  const adjusted = applyDefaultArch(relPath);
  const captured = createSourceOnlyBinarySnapshotSession().snapshots(
    [adjusted],
    SOURCE_ONLY_MEMBER_MAX_BYTES,
  )[0];
  if (captured === null) {
    throw new BinaryNotFoundError(
      `Package artifacts not found in source-only projection: ${adjusted}`,
    );
  }
  return captured;
}

function programPackageProjectionIdentity(
  projection: ProgramPackageProjection,
): string {
  return JSON.stringify({
    manifestSha256: projection.manifestSha256,
    arches: projection.arches,
    cacheKeys: Object.fromEntries(
      projection.arches.map((arch) => [arch, projection.cacheKeys[arch]]),
    ),
    dependencyClosures: Object.fromEntries(
      projection.arches.map((arch) => [
        arch,
        [...projection.dependencyClosures[arch]!].sort((left, right) =>
          left.packageName < right.packageName
            ? -1
            : left.packageName > right.packageName
            ? 1
            : 0
        ),
      ]),
    ),
    members: projection.members.map((member) =>
      member.kind === "output"
        ? {
          kind: member.kind,
          sourceArtifact: member.sourceArtifact,
          mirrorPath: member.mirrorPath,
          outputName: member.outputName,
          forkInstrumentation: member.forkInstrumentation,
          ...(member.originalWasm === undefined ? {} : { originalWasm: member.originalWasm }),
        }
        : {
          kind: member.kind,
          sourceArtifact: member.sourceArtifact,
          mirrorPath: member.mirrorPath,
          guestPath: member.guestPath,
          mode: member.mode,
          ...(member.sideModule === undefined ? {} : { sideModule: member.sideModule }),
        }
    ),
  });
}

function bundledProgramPackageProjection(): LoadedProgramPackageProjection | null {
  const indexPath = bundledProgramPackageIndexPath();
  return pathEntryExists(indexPath)
    ? readProgramPackageProjection(indexPath)
    : null;
}

/**
 * An explicit registry remains the authored policy source. The projection
 * shipped beside installed bytes is independent identity evidence, but its
 * namespaces must not fall through to generic scalar lookup merely because a
 * custom registry omitted them.
 */
function bundledProgramClaimForPath(adjusted: string): string | null {
  const loaded = bundledProgramPackageProjection();
  if (!loaded) return null;
  const components = adjusted.split("/");
  if (
    components[0] !== "programs"
    || !ARCH_SEGMENTS.has(components[1]!)
  ) return null;
  const arch = components[1]!;
  if (components.length >= 4) {
    const packageName = components[2]!;
    const projection = loaded.packages.get(packageName);
    return projection?.arches.includes(arch) ? packageName : null;
  }
  if (components.length !== 3) return null;
  const flatName = components[2]!;
  for (const [packageName, projection] of loaded.packages) {
    if (
      projection.arches.includes(arch)
      && projection.members.some(
        (member) =>
          member.kind === "output"
          && member.mirrorPath.split("/").at(-1) === flatName,
      )
    ) return packageName;
  }
  return null;
}

function rejectUnselectedBundledProgramClaim(adjusted: string): void {
  const packageName = bundledProgramClaimForPath(adjusted);
  if (packageName) {
    throw new Error(
      `Installed package resolver path ${JSON.stringify(adjusted)} is owned by ` +
        `${JSON.stringify(packageName)}, but that package is not selected by ` +
        `the configured program registry`,
    );
  }
}

function selectedProgramPackageState(): SelectedProgramPackageState {
  const roots = configuredProgramRegistryRoots();
  const identities = new Map<string, SelectedPackageProjectionIdentity>();
  const unidentifiedPackages = new Map<string, string>();
  const packages = new Map<string, SelectedProgramPackageProjection>();
  const unprojectedPackages = new Map<string, string>();
  const physicalProgramClaims: PhysicalProgramProjectionClaim[] = [];

  if (roots === null) {
    const indexPath = bundledProgramPackageIndexPath();
    if (!pathEntryExists(indexPath)) {
      return {
        identities,
        unidentifiedPackages,
        packages,
        unprojectedPackages,
        physicalProgramClaims,
      };
    }
    const loaded = readProgramPackageProjection(indexPath);
    for (const [packageName, identity] of loaded.identities) {
      identities.set(packageName, {
        ...identity,
        packageName,
        policyPath: `${loaded.indexPath}#identities.${packageName}`,
      });
    }
    for (const [packageName, projection] of loaded.packages) {
      physicalProgramClaims.push({
        packageName,
        projection,
        selected: true,
      });
      packages.set(packageName, {
        ...projection,
        packageName,
        policyPath: `${loaded.indexPath}#${packageName}`,
      });
    }
    return {
      identities,
      unidentifiedPackages,
      packages,
      unprojectedPackages,
      physicalProgramClaims,
    };
  }

  const claimed = new Set<string>();
  let authoritativeIdentities:
    | Map<string, PackageProjectionIdentity>
    | null = null;
  let authoritativePackages:
    | Map<string, ProgramPackageProjection>
    | null = null;
  for (const root of roots) {
    if (!pathEntryExists(root)) continue;
    if (!statSync(root).isDirectory()) {
      throw new Error(`Program registry root is not a directory: ${root}`);
    }
    const indexPath = join(root, PROGRAM_PACKAGE_INDEX_FILE);
    if (!pathEntryExists(indexPath)) {
      throw new Error(
        `Program registry ${root} is missing ${PROGRAM_PACKAGE_INDEX_FILE}; generate it with xtask build-deps program-index`,
      );
    }
    const loaded = readProgramPackageProjection(indexPath);
    // The highest-priority existing root was generated against the complete
    // ordered registry path. It owns both contextual identities and program
    // projections for every first-hit package, including lower-root programs
    // rekeyed by a dependency-only override. Lower indexes retain suffix-
    // context projections as fallbacks and namespace evidence only.
    authoritativeIdentities ??= loaded.identities;
    authoritativePackages ??= loaded.packages;
    const entries = readdirSync(root, { withFileTypes: true })
      .filter((entry) => entry.isDirectory() || entry.isSymbolicLink())
      .sort((left, right) => left.name.localeCompare(right.name));
    for (const entry of entries) {
      const packageName = entry.name;
      const manifestPath = join(root, packageName, "package.toml");
      if (!pathEntryExists(manifestPath)) continue;
      let isFile = false;
      try {
        isFile = statSync(manifestPath).isFile();
      } catch {
        isFile = false;
      }
      if (!isFile) continue;
      const physicalProjection = loaded.packages.get(packageName);
      const selected = !claimed.has(packageName);
      if (physicalProjection) {
        physicalProgramClaims.push({
          packageName,
          projection: physicalProjection,
          selected,
        });
      }
      if (!selected) continue;
      claimed.add(packageName);
      const identity = authoritativeIdentities.get(packageName);
      if (identity) {
        identities.set(packageName, {
          ...identity,
          packageName,
          manifestPath,
          policyPath: manifestPath,
        });
      } else {
        unidentifiedPackages.set(packageName, manifestPath);
      }
      const projection = authoritativePackages.get(packageName);
      if (!projection) {
        unprojectedPackages.set(packageName, manifestPath);
        continue;
      }
      packages.set(packageName, {
        ...projection,
        packageName,
        manifestPath,
        policyPath: manifestPath,
      });
    }
  }
  return {
    identities,
    unidentifiedPackages,
    packages,
    unprojectedPackages,
    physicalProgramClaims,
  };
}

function verifySelectedPackageIdentity(
  identity: SelectedPackageProjectionIdentity,
): void {
  if (!identity.manifestPath) return;
  let bytes: Buffer;
  try {
    bytes = readFileSync(identity.manifestPath);
  } catch (error) {
    throw new Error(
      `Program package identity cannot verify ${identity.manifestPath}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (digest !== identity.manifestSha256) {
    throw new Error(
      `Program package identity is stale for ${identity.manifestPath}; regenerate ${PROGRAM_PACKAGE_INDEX_FILE}`,
    );
  }
}

function verifySelectedProgramPackage(
  projection: SelectedProgramPackageProjection,
): void {
  if (!projection.manifestPath) return;
  let bytes: Buffer;
  try {
    bytes = readFileSync(projection.manifestPath);
  } catch (error) {
    throw new Error(
      `Program package projection cannot verify ${projection.manifestPath}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
  const digest = createHash("sha256").update(bytes).digest("hex");
  if (digest !== projection.manifestSha256) {
    throw new Error(
      `Program package projection is stale for ${projection.manifestPath}; regenerate ${PROGRAM_PACKAGE_INDEX_FILE}`,
    );
  }
}

function selectedProgramPackage(
  packageName: string,
): SelectedProgramPackageProjection | null {
  const index = programRegistryIndex();
  const projection = index.packages.get(packageName);
  if (projection) {
    verifySelectedProgramPackage(projection);
    return projection;
  }
  const manifestPath = index.unprojectedPackages.get(packageName);
  if (manifestPath) {
    throw new Error(
      `Package ${JSON.stringify(packageName)} is selected at ${manifestPath} but is absent from ${PROGRAM_PACKAGE_INDEX_FILE}; regenerate the registry projection`,
    );
  }
  return null;
}

function verifyProgramDependencyContext(
  projection: SelectedProgramPackageProjection,
  arch: string,
): void {
  const expectedDependencies = projection.dependencyClosures[arch];
  if (!expectedDependencies) {
    throw manifestError(
      projection.policyPath,
      `package ${JSON.stringify(projection.packageName)} lacks a dependency identity closure for ${arch}`,
    );
  }
  const state = selectedProgramPackageState();
  const selectedProgramIdentity = state.identities.get(projection.packageName);
  if (!selectedProgramIdentity) {
    const unidentified = state.unidentifiedPackages.get(projection.packageName);
    throw new Error(
      `Program package ${JSON.stringify(projection.packageName)} has no authoritative ` +
        `contextual identity for ${arch}${
          unidentified ? ` at ${unidentified}` : ""
        }; regenerate ${PROGRAM_PACKAGE_INDEX_FILE} with the exact ordered registry roots`,
    );
  }
  verifySelectedPackageIdentity(selectedProgramIdentity);
  const selectedProgramCacheKey = selectedProgramIdentity.cacheKeys[arch];
  if (
    selectedProgramIdentity.manifestSha256 !== projection.manifestSha256
    || selectedProgramCacheKey !== projection.cacheKeys[arch]
  ) {
    throw new Error(
      `Program package ${JSON.stringify(projection.packageName)} was projected with ` +
        `manifest ${projection.manifestSha256} and cache key ${projection.cacheKeys[arch]}` +
        ` for ${arch}, but the authoritative first-hit registry context at ` +
        `${selectedProgramIdentity.policyPath} requires manifest ` +
        `${selectedProgramIdentity.manifestSha256} and cache key ` +
        `${selectedProgramCacheKey ?? "<missing>"}. Regenerate this program projection ` +
        `with the exact ordered registry roots; the highest-priority index must ` +
        `carry the complete combined-context projection rather than relying on ` +
        `a lower suffix-context build identity.`,
    );
  }
  for (const expected of expectedDependencies) {
    const selected = state.identities.get(expected.packageName);
    if (!selected) {
      const unidentified = state.unidentifiedPackages.get(expected.packageName);
      if (unidentified) {
        throw new Error(
          `Program package ${JSON.stringify(projection.packageName)} was generated against ` +
            `dependency ${JSON.stringify(expected.packageName)}, but the first-hit package at ` +
            `${unidentified} has no contextual identity in ${PROGRAM_PACKAGE_INDEX_FILE}`,
        );
      }
      throw new Error(
        `Program package ${JSON.stringify(projection.packageName)} was generated against ` +
          `dependency ${JSON.stringify(expected.packageName)}, but that dependency is absent ` +
          `from the configured first-hit registry roots`,
      );
    }
    verifySelectedPackageIdentity(selected);
    const selectedCacheKey = selected.cacheKeys[arch];
    if (
      selected.manifestSha256 !== expected.manifestSha256
      || selectedCacheKey !== expected.cacheKey
    ) {
      throw new Error(
        `Program package ${JSON.stringify(projection.packageName)} has a contextual cache ` +
          `identity mismatch for ${arch}: its projection expects dependency ` +
          `${JSON.stringify(expected.packageName)} manifest ${expected.manifestSha256} ` +
          `and cache key ${expected.cacheKey}, but first-hit selection at ` +
          `${selected.policyPath} provides manifest ${selected.manifestSha256} and cache key ` +
          `${selectedCacheKey ?? "<missing>"}. Regenerate the program projection with the ` +
          `exact ordered registry roots; the complete highest-priority projection must ` +
          `bind every selected program to the same combined dependency context.`,
      );
    }
  }
}

function programRegistryIndex(): ProgramRegistryIndex {
  const state = selectedProgramPackageState();
  const { physicalProgramClaims, ...selectedState } = state;
  const index: ProgramRegistryIndex = {
    ...selectedState,
    legacyFlatOutputs: new Map(),
    forkInstrumentationDisabledOutputs: new Map(),
  };
  const resolverPaths: Array<{
    arch: string;
    path: string;
    packageName: string;
  }> = [];
  for (const projection of state.packages.values()) {
    const packageOwned = projection.members.length > 1;
    for (const arch of projection.arches) {
      for (const member of projection.members) {
        const conflict = resolverPaths.find(
          (previous) =>
            previous.arch === arch
            && (
              previous.path === member.mirrorPath
              || previous.path.startsWith(`${member.mirrorPath}/`)
              || member.mirrorPath.startsWith(`${previous.path}/`)
            ),
        );
        if (conflict) {
          throw new Error(
            `Program resolver paths programs/${arch}/${conflict.path} and programs/${arch}/${member.mirrorPath} conflict between selected packages ${JSON.stringify(conflict.packageName)} and ${JSON.stringify(projection.packageName)}`,
          );
        }
        resolverPaths.push({
          arch,
          path: member.mirrorPath,
          packageName: projection.packageName,
        });
        if (member.kind !== "output") continue;
        const flatPath = member.mirrorPath.split("/").at(-1)!;
        const key = `${arch}/${flatPath}`;
        let owner = index.legacyFlatOutputs.get(key);
        if (!owner) {
          owner = {
            scalarOwners: new Set(),
            packagePaths: new Map(),
            shadowedOwners: new Set(),
          };
          index.legacyFlatOutputs.set(key, owner);
        }
        if (packageOwned) {
          owner.packagePaths.set(
            `programs/${arch}/${member.mirrorPath}`,
            projection.packageName,
          );
        } else {
          owner.scalarOwners.add(projection.packageName);
        }
        if (member.forkInstrumentation === "disabled") {
          index.forkInstrumentationDisabledOutputs.set(
            `${arch}/${member.mirrorPath}`,
            projection.packageName,
          );
        }
      }
    }
  }
  // A lower physical program can be shadowed by a higher package of another
  // kind (or by a different program layout). Its old flat mirror path must
  // remain a fail-closed namespace claim; otherwise generic scalar lookup
  // could serve stale bytes that bypass the actual first-hit package. A
  // selected lower program reprojected by the authoritative top index already
  // has active claims for the same manifest-owned members.
  for (
    const { packageName, projection, selected } of physicalProgramClaims
  ) {
    if (selected && state.packages.has(packageName)) continue;
    for (const arch of projection.arches) {
      for (const member of projection.members) {
        if (member.kind !== "output") continue;
        const flatPath = member.mirrorPath.split("/").at(-1)!;
        const key = `${arch}/${flatPath}`;
        let owner = index.legacyFlatOutputs.get(key);
        if (!owner) {
          owner = {
            scalarOwners: new Set(),
            packagePaths: new Map(),
            shadowedOwners: new Set(),
          };
          index.legacyFlatOutputs.set(key, owner);
        }
        owner.shadowedOwners.add(packageName);
      }
    }
  }

  return index;
}

/**
 * Reject the former flat spelling of an output that now belongs to a
 * multi-member package directory. Without this migration guard, a stale
 * `programs/<arch>/<output>` symlink can enter scalar lookup and bypass the
 * package closure. A flat spelling remains valid when a true single-member
 * package owns the same output name.
 */
function selectedFlatProgramPackage(
  adjusted: string,
): SelectedProgramPackageProjection | null {
  const components = adjusted.split("/");
  if (
    components.length !== 3
    || components[0] !== "programs"
    || !ARCH_SEGMENTS.has(components[1]!)
  ) return null;
  const owner = programRegistryIndex().legacyFlatOutputs.get(
    `${components[1]}/${components[2]}`,
  );
  if (!owner) return null;
  for (const packageName of owner.scalarOwners) {
    const projection = selectedProgramPackage(packageName);
    if (projection) return projection;
  }
  for (const packageName of owner.packagePaths.values()) {
    selectedProgramPackage(packageName);
  }
  if (owner.packagePaths.size > 0) {
    throw new Error(
      `Legacy flat resolver path ${JSON.stringify(adjusted)} belongs to a multi-member package; use ${[...owner.packagePaths.keys()].sort().map((path) => JSON.stringify(path)).join(" or ")}`,
    );
  }
  for (const packageName of owner.shadowedOwners) {
    const projection = selectedProgramPackage(packageName);
    if (projection) return projection;
    throw new Error(
      `Legacy flat resolver path ${JSON.stringify(adjusted)} is claimed by ` +
        `a lower-root program package ${JSON.stringify(packageName)}, but its ` +
        `first-hit selected package does not project that program; stale scalar ` +
        `mirror fallback is forbidden`,
    );
  }
  return null;
}

function closureForProjection(
  projection: SelectedProgramPackageProjection,
  arch: string,
  adjusted: string,
): ProgramPackageClosure {
  if (!projection.arches.includes(arch)) {
    throw manifestError(
      projection.policyPath,
      `package ${JSON.stringify(projection.packageName)} does not declare resolver artifacts for ${arch}`,
    );
  }
  const cacheKey = projection.cacheKeys[arch];
  if (!cacheKey) {
    throw manifestError(
      projection.policyPath,
      `package ${JSON.stringify(projection.packageName)} lacks a cache identity for ${arch}`,
    );
  }
  verifyProgramDependencyContext(projection, arch);
  const projectionIdentity = programPackageProjectionIdentity(projection);
  const members: ProgramPackageClosureMember[] = projection.members.map(
    (member) => ({
      packageName: projection.packageName,
      relPath: `programs/${arch}/${member.mirrorPath}`,
      sourceArtifact: member.sourceArtifact,
      cacheKey,
      forkInstrumentation: member.kind === "output"
        ? member.forkInstrumentation ?? null
        : null,
      sideModule: member.kind === "runtime-file" && member.sideModule === true,
      ...(member.originalWasm === undefined ? {} : { originalWasm: member.originalWasm }),
      projectionIdentity,
    }),
  );
  if (!members.some((member) => member.relPath === adjusted)) {
    throw manifestError(
      projection.policyPath,
      `resolver path ${JSON.stringify(adjusted)} is not a declared member of package ${JSON.stringify(projection.packageName)}`,
    );
  }
  return {
    manifestPath: projection.policyPath,
    packageName: projection.packageName,
    members,
  };
}

function discoverProgramPackageClosure(
  relPath: string,
): ProgramPackageClosure | null {
  const adjusted = applyDefaultArch(relPath);
  const components = adjusted.split("/");
  if (
    components[0] === "programs"
    && !hasSourceCheckout()
    && bundledProgramPackageProjection() === null
  ) {
    throw new Error(
      `Installed host package is missing wasm/${PROGRAM_PACKAGE_INDEX_FILE}; ` +
        `program artifacts cannot be resolved without packaged policy`,
    );
  }
  if (components.length === 3) {
    const projection = selectedFlatProgramPackage(adjusted);
    if (projection) {
      return closureForProjection(projection, components[1]!, adjusted);
    }
    rejectUnselectedBundledProgramClaim(adjusted);
    return null;
  }
  if (
    components.length < 4
    || components[0] !== "programs"
    || !ARCH_SEGMENTS.has(components[1]!)
  ) return null;
  const arch = components[1]!;
  const packageDirectory = components[2]!;
  const projection = selectedProgramPackage(packageDirectory);
  if (!projection) {
    rejectUnselectedBundledProgramClaim(adjusted);
    return null;
  }
  return closureForProjection(projection, arch, adjusted);
}

/**
 * Return every output and runtime file when `relPath` names a projected
 * program package. Even a one-member package carries an exact selected cache
 * identity; packages with multiple members additionally resolve as one
 * all-or-nothing closure.
 *
 * An absent registry directory means the path is not package-owned. Once the
 * directory exists, a missing, unreadable, or incomplete manifest is an error
 * rather than permission to fall back to single-output resolution.
 */
export function programOutputClosureRelPaths(relPath: string): string[] | null {
  if (sourceOnlyPolicyEnabled()) {
    const loaded = readSourceOnlyProjection();
    const owner = loaded.ownerByMirrorPath.get(applyDefaultArch(relPath));
    return owner?.members.map((member) => member.mirrorPath) ?? null;
  }
  return withFreshProgramIndexes([relPath], () => {
    const adjusted = applyDefaultArch(relPath);
    const closure = discoverProgramPackageClosure(isOriginalCompanionPath(adjusted)
      ? originalCompanionRequest(adjusted).executableRel : relPath);
    if (!closure) return null;
    const paths = closure.members.map(member => member.relPath);
    const originals = closure.members.filter(member => member.originalWasm !== undefined);
    if (originals.length === 0) return paths;

    // A retained original belongs to the tier that supplied its executable.
    // The legacy index and the local SourceOnly receipt can have different keys.
    const selected = tryResolveBinarySetFromTiers(paths, closure.members);
    const loaded = selected && sourceOnlyProjectionForExecutable(paths[0]!, selected[0]!);
    if (loaded) {
      const owner = loaded.ownerByMirrorPath.get(paths[0]!);
      if (!owner || owner.packageName !== closure.packageName) {
        throw new Error("Original lookup lost its selected SourceOnly package");
      }
      return [...paths, ...owner.members.filter(member => member.associatedOriginal)
        .map(member => member.mirrorPath)];
    }
    const arch = adjusted.split("/")[1]!;
    return [...paths, ...originals.map(member =>
      originalCompanionRelPath(closure.packageName, arch, member.cacheKey, member.originalWasm!))];
  });
}

export function programOriginalWasmArtifact(relPath: string): ProgramOriginalWasmArtifact | null {
  if (!sourceOnlyPolicyEnabled()) return null;
  const loaded = readSourceOnlyProjection();
  const adjusted = applyDefaultArch(relPath);
  const owner = loaded.ownerByMirrorPath.get(adjusted);
  if (!owner) return null;
  const projected = loaded.projection.packages.get(owner.packageName);
  const output = projected?.members.find((member) =>
    member.kind === "output" && `programs/${owner.targetArch}/${member.mirrorPath}` === adjusted
  );
  if (output?.originalWasm === undefined) return null;
  const originalPath = originalCompanionRelPath(owner.packageName, owner.targetArch, owner.cacheKeySha256, output.originalWasm);
  const original = owner.members.find((member) => member.mirrorPath === originalPath && member.associatedOriginal);
  if (!original) throw sourceOnlyProjectionError(loaded.projectionPath, "declared original companion is absent from its selected package closure");
  return {
    packageName: owner.packageName,
    relPath: originalPath,
    sourceArtifact: original.sourceArtifact,
    cacheKey: owner.cacheKeySha256,
    mode: original.mode,
    size: original.size,
    sha256: original.sha256,
  };
}

export function resolveProgramOriginalWasmArtifact(
  relPath: string,
  expectedPackageName: string,
  resolvedExecutablePath: string,
  directDependencyRoot?: string,
): ResolvedProgramOriginalWasmArtifact | null {
  if (directDependencyRoot !== undefined) {
    const executable = resolveDirectProgramPackageArtifact(relPath, expectedPackageName, directDependencyRoot);
    if (realpathSync(resolvedExecutablePath) !== executable.path) {
      throw new Error("Original lookup executable does not match its selected direct package artifact");
    }
    if (executable.originalWasm === undefined) return null;
    const root = canonicalRootForArtifact(executable.path, executable.sourceArtifact);
    if (root === null) throw new Error("Original lookup lost its selected canonical package root");
    const originalPath = join(root, ...executable.originalWasm.split("/"));
    const identity = readStableArtifactIdentity(originalPath);
    if ((identity.mode & 0o7333) !== 0) throw new Error("Original companion must be read-only and non-executable");
    const current = resolveDirectProgramPackageArtifact(relPath, expectedPackageName, directDependencyRoot);
    if (current.path !== executable.path || current.cacheKey !== executable.cacheKey || current.originalWasm !== executable.originalWasm) {
      throw new Error("Original lookup package authority changed during its read");
    }
    const arch = applyDefaultArch(relPath).split("/")[1]!;
    return { path: originalPath, packageName: expectedPackageName,
      relPath: originalCompanionRelPath(expectedPackageName, arch, executable.cacheKey, executable.originalWasm),
      sourceArtifact: executable.originalWasm, cacheKey: executable.cacheKey, ...identity };
  }
  if (!sourceOnlyPolicyEnabled()) {
    return withFreshProgramIndexes([relPath], () => {
      const closure = discoverProgramPackageClosure(relPath);
      if (!closure) return null;
      if (closure.packageName !== expectedPackageName) throw new Error("Original lookup package does not own the requested executable");
      const output = closure.members.find((member) => member.relPath === applyDefaultArch(relPath));
      if (output?.originalWasm === undefined) return null;
      const canonical = realpathSync(resolvedExecutablePath);
      const loaded = sourceOnlyProjectionForExecutable(applyDefaultArch(relPath), canonical);
      if (loaded) return resolveSourceOnlyOriginal(loaded, relPath, expectedPackageName, canonical);
      const root = canonicalRootForArtifact(canonical, output.sourceArtifact);
      if (root === null) throw new Error("Original lookup executable lost its canonical package root");
      return resolveProgramOriginalWasmArtifact(relPath, expectedPackageName, canonical, root);
    });
  }
  return resolveSourceOnlyOriginal(readSourceOnlyProjection(), relPath, expectedPackageName, resolvedExecutablePath);
}

function ambientSourceOnlyTier(): BinaryCandidateTier | undefined {
  return binaryCandidateTiers().find(tier => tier.identity === "source-only-generation");
}

function sourceOnlyProjectionForExecutable(
  relPath: string,
  canonical: string,
): LoadedSourceOnlyProjection | null {
  const tier = ambientSourceOnlyTier();
  return tier && join(tier.root, relPath) === canonical ? readSourceOnlyProjectionAt(tier.root) : null;
}

function resolveSourceOnlyOriginal(
  loaded: LoadedSourceOnlyProjection,
  relPath: string,
  expectedPackageName: string,
  resolvedExecutablePath: string,
): ResolvedProgramOriginalWasmArtifact | null {
  const adjusted = applyDefaultArch(relPath);
  const owner = loaded.ownerByMirrorPath.get(adjusted);
  if (!owner) return null;
  if (owner.packageName !== expectedPackageName) throw new Error("Original lookup package does not own the requested executable");
  const projected = loaded.projection.packages.get(owner.packageName);
  const output = projected?.members.find((member) => member.kind === "output" && `programs/${owner.targetArch}/${member.mirrorPath}` === adjusted);
  if (output?.originalWasm === undefined) return null;
  const declaredExecutable = owner.members.find((member) => member.mirrorPath === adjusted && !member.associatedOriginal);
  const executable = readStableArtifactIdentity(resolvedExecutablePath);
  if (!declaredExecutable || executable.size !== declaredExecutable.size || executable.sha256 !== declaredExecutable.sha256) {
    throw new Error("Original lookup executable differs from its selected package receipt");
  }
  const originalRelPath = originalCompanionRelPath(owner.packageName, owner.targetArch, owner.cacheKeySha256, output.originalWasm);
  const declaredOriginal = owner.members.find((member) => member.mirrorPath === originalRelPath && member.associatedOriginal);
  if (!declaredOriginal) throw new Error("Original lookup receipt omits its declared companion");
  const originalPath = join(loaded.root, ...originalRelPath.split("/"));
  const identity = readStableArtifactIdentity(originalPath);
  if ((identity.mode & 0o7333) !== 0 || identity.mode !== declaredOriginal.mode || identity.size !== declaredOriginal.size || identity.sha256 !== declaredOriginal.sha256) {
    throw new Error("Original companion differs from its selected package receipt");
  }
  return { path: originalPath, packageName: owner.packageName, relPath: originalRelPath,
    sourceArtifact: output.originalWasm, cacheKey: owner.cacheKeySha256, ...identity };
}

/**
 * Return the selected package policy for one executable Wasm resolver path.
 *
 * VFS builders use this to bind a path-scoped validation declaration to the
 * same generated package projection that owns the resolved bytes. Returning
 * `null` means the path is not package-owned; a package-owned runtime file is
 * rejected because only declared executable outputs carry fork policy.
 */
export function programWasmArtifactPolicy(
  relPath: string,
): ProgramWasmArtifactPolicy | null {
  if (isOriginalCompanionPath(applyDefaultArch(relPath))) throw new Error("Original companion is not a declared executable program output");
  if (sourceOnlyPolicyEnabled()) {
    const loaded = readSourceOnlyProjection();
    const adjusted = applyDefaultArch(relPath);
    const owner = loaded.ownerByMirrorPath.get(adjusted);
    const member = owner?.members.find(
      (candidate) => candidate.mirrorPath === adjusted,
    );
    if (!owner || !member || !adjusted.endsWith(".wasm")) return null;
    if (
      member.forkInstrumentation === null
      && adjusted.startsWith("programs/")
    ) {
      throw sourceOnlyProjectionError(
        loaded.projectionPath,
        `resolver path ${JSON.stringify(adjusted)} is not a declared executable output`,
      );
    }
    if (member.forkInstrumentation === null) return null;
    return {
      packageName: owner.packageName,
      relPath: adjusted,
      sourceArtifact: member.sourceArtifact,
      cacheKey: owner.cacheKeySha256,
      forkInstrumentation: member.forkInstrumentation,
    };
  }
  return withFreshProgramIndexes([relPath], () => {
    const adjusted = applyDefaultArch(relPath);
    if (!adjusted.endsWith(".wasm")) return null;
    const closure = discoverProgramPackageClosure(adjusted);
    if (!closure) return null;
    const member = closure.members.find(({ relPath }) => relPath === adjusted);
    if (!member) {
      throw manifestError(
        closure.manifestPath,
        `resolver path ${JSON.stringify(adjusted)} is absent from its discovered package closure`,
      );
    }
    if (member.forkInstrumentation === null) {
      throw manifestError(
        closure.manifestPath,
        `resolver path ${JSON.stringify(adjusted)} is not a declared executable output`,
      );
    }
    return {
      packageName: member.packageName,
      relPath: member.relPath,
      sourceArtifact: member.sourceArtifact,
      cacheKey: member.cacheKey,
      forkInstrumentation: member.forkInstrumentation,
    };
  });
}

/**
 * Resolve one xtask direct program dependency from its immutable cache
 * generation, binding the returned bytes to the selected package projection.
 *
 * The direct-dependency environment variable is a transport hint, not package
 * authority. Its root must be the exact selected cache generation and every
 * projected member must still occupy its declared source-artifact path.
 */
export function resolveDirectProgramPackageArtifact(
  relPath: string,
  expectedPackageName: string,
  directDependencyRoot: string,
): ResolvedDirectProgramPackageArtifact {
  return withFreshProgramIndexes([relPath], () => {
    const adjusted = applyDefaultArch(relPath);
    const closure = discoverProgramPackageClosure(adjusted);
    if (!closure) {
      throw new Error(
        `Direct dependency artifact ${JSON.stringify(adjusted)} is not owned ` +
          "by a selected generated program package",
      );
    }
    if (closure.packageName !== expectedPackageName) {
      throw new Error(
        `Direct dependency artifact ${JSON.stringify(adjusted)} is owned by ` +
          `package ${JSON.stringify(closure.packageName)}, not ` +
          JSON.stringify(expectedPackageName),
      );
    }
    if (!isAbsolute(directDependencyRoot)) {
      throw new Error(
        `Direct dependency ${JSON.stringify(expectedPackageName)} root must ` +
          `be absolute: ${JSON.stringify(directDependencyRoot)}`,
      );
    }

    let canonicalRoot: string;
    try {
      const metadata = lstatSync(directDependencyRoot);
      if (!metadata.isDirectory() || metadata.isSymbolicLink()) {
        throw new Error("root is not a real directory");
      }
      canonicalRoot = realpathSync(directDependencyRoot);
    } catch (error) {
      throw new Error(
        `Direct dependency ${JSON.stringify(expectedPackageName)} root is ` +
          `invalid: ${
            error instanceof Error ? error.message : String(error)
          }`,
      );
    }

    const generationFailure = mutableGenerationIdentityFailure(
      {
        label: "xtask direct dependency",
        root: binaryProgramCacheRoot(),
        identity: "program-cache",
        allowRegularFileClosure: false,
        candidatesFor: () => [],
      },
      canonicalRoot,
      closure.members,
    );
    if (generationFailure) {
      throw new Error(
        `Direct dependency ${JSON.stringify(expectedPackageName)} does not ` +
          `name its selected immutable package generation: ${generationFailure}`,
      );
    }

    const pinnedMembers = new Map<string, string>();
    for (const member of closure.members) {
      const candidate = join(
        canonicalRoot,
        ...member.sourceArtifact.split("/"),
      );
      try {
        const metadata = lstatSync(candidate);
        if (!metadata.isFile() || metadata.isSymbolicLink()) {
          throw new Error("member is not a regular non-symlink file");
        }
        const pinned = realpathSync(candidate);
        if (
          canonicalRootForArtifact(pinned, member.sourceArtifact) !==
            canonicalRoot
        ) {
          throw new Error(
            `member does not occupy declared source artifact ` +
              JSON.stringify(member.sourceArtifact),
          );
        }
        if (
          hasBinaryArtifactPolicyFailures(
            pinned,
            member.relPath,
            member.forkInstrumentation,
            member.sideModule,
          )
        ) {
          throw new Error("member is rejected by artifact policy");
        }
        pinnedMembers.set(member.relPath, pinned);
      } catch (error) {
        throw new Error(
          `Direct dependency ${JSON.stringify(expectedPackageName)} member ` +
            `${JSON.stringify(member.relPath)} is invalid: ${
              error instanceof Error ? error.message : String(error)
            }`,
        );
      }
    }

    const member = closure.members.find(
      (candidate) => candidate.relPath === adjusted,
    );
    const path = pinnedMembers.get(adjusted);
    if (!member || !path) {
      throw new Error(
        `Direct dependency package ${JSON.stringify(expectedPackageName)} ` +
          `omits requested projected member ${JSON.stringify(adjusted)}`,
      );
    }
    return {
      path,
      packageName: member.packageName,
      relPath: member.relPath,
      sourceArtifact: member.sourceArtifact,
      cacheKey: member.cacheKey,
      forkInstrumentation: member.forkInstrumentation,
      ...(member.originalWasm === undefined ? {} : { originalWasm: member.originalWasm }),
    };
  });
}

function stripProgramArch(relPath: string): string | null {
  const adjusted = applyDefaultArch(relPath);
  for (const prefix of ["programs/wasm32/", "programs/wasm64/"]) {
    if (adjusted.startsWith(prefix)) return adjusted.slice(prefix.length);
  }
  return null;
}

function disablesForkInstrumentation(relPath: string): boolean {
  const adjusted = applyDefaultArch(relPath);
  for (const arch of ARCH_SEGMENTS) {
    const prefix = `programs/${arch}/`;
    if (adjusted.startsWith(prefix)) {
      const packageName = programRegistryIndex()
        .forkInstrumentationDisabledOutputs.get(
          `${arch}/${adjusted.slice(prefix.length)}`,
        );
      if (!packageName) return false;
      return selectedProgramPackage(packageName) !== null;
    }
  }
  return false;
}

function requiredExportsForRelPath(relPath: string): readonly string[] | undefined {
  const adjusted = applyDefaultArch(relPath);
  if (adjusted === "kernel.wasm") {
    return HOST_ADAPTER_REQUIRED_KERNEL_EXPORTS;
  }

  const programRel = stripProgramArch(adjusted);
  if (programRel && programRel.endsWith(".wasm")) {
    return EXECUTABLE_PROGRAM_REQUIRED_EXPORTS;
  }

  return undefined;
}

const LEGACY_KERNEL_EXEC_EXPORTS = Object.freeze([
  "kernel_exec_prepare",
  "kernel_exec_setup",
  "kernel_exec_setup_for_thread",
  "kernel_execve",
  "kernel_execveat",
] as const);

function forbiddenExportsForRelPath(
  relPath: string,
): readonly string[] | undefined {
  return applyDefaultArch(relPath) === "kernel.wasm"
    ? LEGACY_KERNEL_EXEC_EXPORTS
    : undefined;
}

function hasWasmArtifactPolicyFailures(
  path: string,
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): boolean {
  if (!artifactPolicyApplies(relPath, sideModule)) return false;
  try {
    return hasWasmArtifactPolicyFailuresForBytes(
      readFileSync(path),
      relPath,
      capturedForkInstrumentation,
    );
  } catch {
    // A path declared as executable Wasm must remain fail-closed when its
    // bytes or policy metadata cannot be inspected.
    return true;
  }
}

/**
 * Whether the executable-program artifact policy judges `relPath`.
 *
 * It judges every member named `.wasm` except a library's declared side
 * modules: an executable needs its entry point and ABI export, and may
 * require only the program extensions every backend supports. A library's
 * side module and its grouped variant (`[[side_modules]]`, such as
 * libudev-zero's `libudev-shared.wasm`; `sideModule` in the projection) have
 * no `_start`, and the variant requires the memory-group extensions only a
 * grouped Worker supplies. The loader that maps a side module judges it
 * there (inspection at dlopen; a variant's identity, layout and ABI in
 * runtime-core's side-module variant admission), as for a run-time file named
 * `.so`, which this policy never read. A program's own `[[runtime_files]]`
 * named `.wasm` (a helper executable) stays judged: the exemption once
 * covered every run-time file (review 9h M7).
 */
function artifactPolicyApplies(relPath: string, sideModule: boolean): boolean {
  return relPath.endsWith(".wasm") && !sideModule;
}

function hasWasmArtifactPolicyFailuresForBytes(
  bytes: Uint8Array,
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): boolean {
  if (!artifactPolicyApplies(relPath, sideModule)) return false;
  try {
    const programBytes = new ArrayBuffer(bytes.byteLength);
    new Uint8Array(programBytes).set(bytes);
    const forkDisabled = capturedForkInstrumentation === undefined
      ? disablesForkInstrumentation(relPath)
      : capturedForkInstrumentation === "disabled";
    return describeWasmArtifactPolicyFailures(programBytes, {
      expectedAbi: ABI_VERSION,
      requiredExports: requiredExportsForRelPath(relPath),
      forbiddenExports: forbiddenExportsForRelPath(relPath),
      requireForkInstrumentation: forkDisabled ? false : undefined,
      forbidForkInstrumentation: forkDisabled,
    }).length > 0;
  } catch {
    return true;
  }
}

// An image's declared kernel ABI is not judged here. This resolver chooses
// files; it used to parse a VFS image header to refuse a mismatched
// `kernelAbi`, which needed a filesystem implementation on the host. The
// kernel now performs that refusal when it loads the image
// (`image_policy::check_declared_abi`, reached from `rootfs::load_image`) and
// answers `EPROTO`, because the image is not malformed: it speaks a different
// version of the contract. What the resolver gives up is choosing a different
// tier's image when a local one is stale; no image is published to a second
// tier today, so that choice has nothing to choose between.

function hasBinaryArtifactPolicyFailures(
  path: string,
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): boolean {
  return hasWasmArtifactPolicyFailures(
    path,
    relPath,
    capturedForkInstrumentation,
    sideModule,
  );
}

function hasBinaryArtifactPolicyFailuresForBytes(
  bytes: Uint8Array,
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): boolean {
  return hasWasmArtifactPolicyFailuresForBytes(
    bytes,
    relPath,
    capturedForkInstrumentation,
    sideModule,
  );
}

function chooseBinaryCandidate(
  candidates: string[],
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): string | null {
  const existing = candidates.filter(pathEntryExists);
  if (existing.length === 0) return null;

  return existing.find((candidate) => {
    try {
      return statSync(candidate).isFile()
        && !hasBinaryArtifactPolicyFailures(
          candidate,
          relPath,
          capturedForkInstrumentation,
          sideModule,
        );
    } catch {
      return false;
    }
  }) ?? null;
}

function pinScalarCandidate(
  candidate: string,
  relPath: string,
  capturedForkInstrumentation?: "auto" | "disabled" | null,
  sideModule = false,
): string {
  try {
    const metadata = lstatSync(candidate);
    if (!metadata.isSymbolicLink()) return candidate;
    const pinned = realpathSync(candidate);
    if (
      !statSync(pinned).isFile()
      || hasBinaryArtifactPolicyFailures(
        pinned,
        relPath,
        capturedForkInstrumentation,
        sideModule,
      )
    ) {
      throw new Error("canonical target is not an accepted regular file");
    }
    if (
      applyDefaultArch(relPath).startsWith("programs/")
      && isResolverOwnedProgramGenerationTarget(pinned)
    ) {
      throw new Error(
        "resolver-owned program generation has no matching selected package projection",
      );
    }
    return pinned;
  } catch (error) {
    throw new Error(
      `Binary changed or became invalid while pinning ${relPath}: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
}

function isResolverOwnedProgramGenerationTarget(path: string): boolean {
  const roots = [binaryProgramCacheRoot(), binaryLibraryCacheRoot()];
  try {
    roots.push(
      join(
        resolverRepoRoot(),
        "local-binaries",
        ".kandelo-local-generations",
      ),
    );
  } catch {
    // Installed consumers have no local source-build generation namespace.
  }
  return roots.some((root) => {
    try {
      return pathEntryExists(root)
        && pathIsWithin(realpathSync(root), path);
    } catch {
      return false;
    }
  });
}

function pathIsWithin(root: string, path: string): boolean {
  const pathFromRoot = relative(root, path);
  return pathFromRoot === ""
    || (
      pathFromRoot !== ".."
      && !pathFromRoot.startsWith(`..${sep}`)
      && !isAbsolute(pathFromRoot)
    );
}

function canonicalRootForArtifact(
  resolvedTarget: string,
  sourceArtifact: string,
): string | null {
  const parts = sourceArtifact.split("/");
  let root = resolvedTarget;
  for (let index = 0; index < parts.length; index++) root = dirname(root);
  return resolve(root, ...parts) === resolvedTarget ? root : null;
}

function mutableGenerationIdentityFailure(
  tier: BinaryCandidateTier,
  sharedRoot: string,
  members: readonly ProgramPackageClosureMember[],
): string | null {
  const [programs, arch] = members[0]!.relPath.split("/");
  const packageName = members[0]!.packageName;
  if (
    programs !== "programs"
    || !ARCH_SEGMENTS.has(arch!)
    || !packageName
    || members.some((member) => member.packageName !== packageName)
  ) return "declared package members do not share a valid program namespace";
  if (!statSync(sharedRoot).isDirectory()) {
    return "shared package generation root is not a directory";
  }
  const cacheKey = members[0]!.cacheKey;
  if (
    !/^[a-f0-9]{64}$/.test(cacheKey)
    || members.some((member) => member.cacheKey !== cacheKey)
  ) {
    return "declared package members do not share one valid cache identity";
  }

  if (tier.identity === "local-generation") {
    const expectedParentPath = join(
      tier.root,
      ".kandelo-local-generations",
      arch!,
      packageName,
      cacheKey,
    );
    if (!pathEntryExists(expectedParentPath)) {
      return "local mirror targets are not one direct immutable local generation";
    }
    const expectedParent = realpathSync(expectedParentPath);
    return dirname(sharedRoot) === expectedParent
      ? null
      : "local mirror targets are not one direct immutable local generation";
  }
  if (tier.identity === "program-cache") {
    // A program's generation lives in the cache's program namespace; a
    // library's side modules link into the library's generation in its
    // library namespace (binaryLibraryCacheRoot).
    const expectedParents = [binaryProgramCacheRoot(), binaryLibraryCacheRoot()]
      .filter((path) => pathEntryExists(path))
      .map((path) => realpathSync(path));
    const generationName = basename(sharedRoot);
    // `xtask`'s `canonical_path`: `<name>-<version>-rev<N>-<arch>-abi<N>-<key>`.
    const hasCanonicalName = generationName.startsWith(`${packageName}-`)
      && new RegExp(`-rev[0-9]+-${arch}-abi[0-9]+-${cacheKey}$`).test(generationName);
    return expectedParents.includes(dirname(sharedRoot)) && hasCanonicalName
      ? null
      : "fetched mirror targets are not one canonical program-cache generation";
  }
  return "installed-package symlink closures are not an immutable installed identity";
}

interface PinnedPackageClosure {
  paths: string[];
}

interface RejectedPackageClosure {
  failure: string;
}

/**
 * Verify that a selected multi-member package is one generation and return
 * canonical member paths inside that generation. Returning the mirror paths
 * would reopen a time-of-check/time-of-use race: the live package directory
 * can be atomically replaced after validation, changing what those strings
 * name before a caller reads them.
 */
/**
 * Pin a package closure inside the local SourceOnly generation.
 *
 * The generation holds regular files, so the directory shape proves nothing.
 * Its authority is `.kandelo/source-only-program-projection-v1.json`, which
 * names each member's owning package, that package's cache key, and the
 * member's sha256. Validating through it is the same check
 * `resolveSourceOnlyBinary` performs under the hermetic browser policy — one
 * owning node for the whole closure, then per-member digest and
 * artifact-policy verification — so the tier is accepted on the strength of
 * the producer's receipt rather than on the file being where it was expected.
 */
function pinSourceOnlyGenerationClosure(
  tier: BinaryCandidateTier,
  selected: readonly string[],
  members: readonly ProgramPackageClosureMember[],
): PinnedPackageClosure | RejectedPackageClosure {
  let loaded: LoadedSourceOnlyProjection;
  try {
    loaded = readSourceOnlyProjectionAt(tier.root);
  } catch (error) {
    return {
      failure: `source-only projection is unusable: ${
        error instanceof Error ? error.message : String(error)
      }`,
    };
  }
  const owner = loaded.ownerByMirrorPath.get(members[0]!.relPath);
  if (!owner) {
    return {
      failure: `source-only projection does not own ${members[0]!.relPath}`,
    };
  }
  // One projection node owns the whole closure, exactly as one canonical
  // generation owns a symlink closure. A member the projection attributes to
  // a different package would mix two generations' bytes under one identity.
  for (const member of members) {
    if (loaded.ownerByMirrorPath.get(member.relPath) !== owner) {
      return {
        failure:
          "declared members are not one source-only package projection node",
      };
    }
  }
  if (owner.packageName !== members[0]!.packageName) {
    return {
      failure: `source-only projection attributes ${members[0]!.relPath} to ${
        JSON.stringify(owner.packageName)
      }, not ${JSON.stringify(members[0]!.packageName)}`,
    };
  }
  let validated: Map<string, string>;
  try {
    validated = validateSourceOnlyNode(loaded, owner);
  } catch (error) {
    return {
      failure: `source-only package member is invalid: ${
        error instanceof Error ? error.message : String(error)
      }`,
    };
  }
  const pinnedPaths: string[] = [];
  for (let index = 0; index < members.length; index++) {
    const resolved = validated.get(members[index]!.relPath);
    if (resolved === undefined) {
      return {
        failure: `source-only package closure omitted ${members[index]!.relPath}`,
      };
    }
    // The tier offered `selected[index]`; the projection validated its own
    // mirror path. They must be the same file, or the closure that was
    // checked is not the closure the caller would read.
    if (realpathSync(resolved) !== realpathSync(selected[index]!)) {
      return {
        failure: `source-only projection validated a different file for ${members[index]!.relPath}`,
      };
    }
    pinnedPaths.push(resolved);
  }
  return { paths: pinnedPaths };
}

function pinPackageClosureIdentity(
  tier: BinaryCandidateTier,
  selected: readonly string[],
  members: readonly ProgramPackageClosureMember[],
): PinnedPackageClosure | RejectedPackageClosure {
  if (selected.length !== members.length) {
    return { failure: "internal member/path count mismatch" };
  }

  try {
    const linkKinds = selected.map((candidate) => {
      const metadata = lstatSync(candidate);
      if (metadata.isSymbolicLink()) return "symlink" as const;
      if (metadata.isFile()) return "file" as const;
      return "other" as const;
    });
    if (linkKinds.includes("other")) {
      return {
        failure: "a selected mirror member is neither a regular file nor a symlink",
      };
    }
    const allSymlinks = linkKinds.every((kind) => kind === "symlink");
    const allFiles = linkKinds.every((kind) => kind === "file");
    if (!allSymlinks && !allFiles) {
      return {
        failure: "regular files and symlinks cannot share one package identity",
      };
    }

    if (allFiles) {
      if (!tier.allowRegularFileClosure) {
        return {
          failure: "a mutable source-checkout wasm tree is not an installed package identity",
        };
      }
      if (tier.identity === "source-only-generation") {
        return pinSourceOnlyGenerationClosure(tier, selected, members);
      }
      const packageName = members[0]!.packageName;
      const projectionIdentity = members[0]!.projectionIdentity;
      if (
        members.some(
          (member) =>
            member.packageName !== packageName
            || member.projectionIdentity !== projectionIdentity,
        )
      ) {
        return {
          failure: "declared members do not share one selected package projection",
        };
      }
      const bundled = bundledProgramPackageProjection();
      const bundledProjection = bundled?.packages.get(packageName);
      if (
        !bundledProjection
        || programPackageProjectionIdentity(bundledProjection)
          !== projectionIdentity
      ) {
        return {
          failure: "installed bytes do not match the selected package projection",
        };
      }
      const installedRoot = realpathSync(tier.root);
      const pinnedPaths: string[] = [];
      for (const candidate of selected) {
        const resolvedCandidate = realpathSync(candidate);
        if (
          !pathIsWithin(installedRoot, resolvedCandidate)
          || !statSync(resolvedCandidate).isFile()
        ) {
          return {
            failure: "an installed-package member escapes its immutable wasm tree",
          };
        }
        pinnedPaths.push(resolvedCandidate);
      }
      return { paths: pinnedPaths };
    }

    let sharedRoot: string | null = null;
    const pinnedPaths: string[] = [];
    for (let index = 0; index < selected.length; index++) {
      const resolvedTarget = realpathSync(selected[index]!);
      if (!statSync(resolvedTarget).isFile()) {
        return {
          failure: `${members[index]!.relPath} does not resolve to a regular file`,
        };
      }
      const canonicalRoot = canonicalRootForArtifact(
        resolvedTarget,
        members[index]!.sourceArtifact,
      );
      if (!canonicalRoot) {
        return {
          failure: `${members[index]!.relPath} does not target its declared source artifact ${members[index]!.sourceArtifact}`,
        };
      }
      if (sharedRoot === null) {
        sharedRoot = canonicalRoot;
      } else if (canonicalRoot !== sharedRoot) {
        return {
          failure: "member symlinks target different canonical package generations",
        };
      }
      pinnedPaths.push(resolvedTarget);
    }
    const generationFailure = mutableGenerationIdentityFailure(
      tier,
      sharedRoot!,
      members,
    );
    if (generationFailure) return { failure: generationFailure };
    return { paths: pinnedPaths };
  } catch (error) {
    return {
      failure: `cannot inspect package identity: ${
        error instanceof Error ? error.message : String(error)
      }`,
    };
  }
}

function samePackageClosure(
  left: ProgramPackageClosure,
  right: ProgramPackageClosure,
): boolean {
  if (
    left.manifestPath !== right.manifestPath
    || left.members.length !== right.members.length
  ) {
    return false;
  }
  const rightByPath = new Map(
    right.members.map((member) => [
      member.relPath,
      `${member.packageName}\0${member.sourceArtifact}\0${member.cacheKey}\0${member.forkInstrumentation ?? ""}\0${member.projectionIdentity}`,
    ]),
  );
  return left.members.every(
    (member) =>
      rightByPath.get(member.relPath)
        === `${member.packageName}\0${member.sourceArtifact}\0${member.cacheKey}\0${member.forkInstrumentation ?? ""}\0${member.projectionIdentity}`,
  );
}

function closureMembersForRequestedSet(
  relPaths: readonly string[],
): ProgramPackageClosureMember[] | null {
  let closure: ProgramPackageClosure | null = null;
  for (const relPath of relPaths) {
    const discovered = discoverProgramPackageClosure(relPath);
    if (!discovered) continue;
    if (closure && !samePackageClosure(closure, discovered)) {
      throw new Error(
        "A binary set cannot combine members from different package closures",
      );
    }
    closure = discovered;
  }
  if (!closure) return null;

  const requested = new Set(relPaths.map(applyDefaultArch));
  const declared = new Set(closure.members.map((member) => member.relPath));
  if (
    requested.size !== relPaths.length
    || requested.size !== declared.size
    || [...declared].some((relPath) => !requested.has(relPath))
  ) {
    throw new Error(
      `Package ${closure.packageName} must resolve its complete declared ` +
        `closure: ${[...declared].join(", ")}`,
    );
  }
  const memberByPath = new Map(
    closure.members.map((member) => [member.relPath, member]),
  );
  return relPaths.map((relPath) => memberByPath.get(applyDefaultArch(relPath))!);
}

export function resolveBinary(relPath: string): string {
  if (sourceOnlyPolicyEnabled()) return resolveSourceOnlyBinary(relPath);
  return withFreshProgramIndexes([relPath], () =>
    resolveBinaryInFreshProgramContext(relPath)
  );
}

function resolveBinaryInFreshProgramContext(relPath: string): string {
  const adjusted = applyDefaultArch(relPath);
  if (isOriginalCompanionPath(adjusted)) return resolveOriginalCompanionAsset(adjusted);
  const packageClosure = discoverProgramPackageClosure(adjusted);
  if (packageClosure) {
    const selected = tryResolveBinarySetFromTiers(
      packageClosure.members.map((member) => member.relPath),
      packageClosure.members,
    );
    if (selected) {
      return selected[
        packageClosure.members.findIndex((member) => member.relPath === adjusted)
      ]!;
    }
    // The package scan already checked every member in every tier. Never
    // re-enter scalar lookup for a package-owned path: a concurrent publisher
    // could otherwise create one member between the two scans and bypass the
    // closure/identity contract.
    throw new BinaryNotFoundError(
      `Package artifacts not found for ${packageClosure.packageName}: ${adjusted}`,
    );
  }
  const checked: string[] = [];
  const candidates: string[] = [];
  for (const tier of binaryCandidateTiers()) {
    for (const candidate of tier.candidatesFor(relPath)) {
      checked.push(candidate);
      candidates.push(candidate);
    }
  }
  const candidate = chooseBinaryCandidate(candidates, relPath);
  if (candidate) return pinScalarCandidate(candidate, relPath);
  if (candidates.some(pathEntryExists)) {
    throw new Error(
      `Binary exists but was rejected by artifact policy: ${relPath}\n` +
        checked.map((p) => `  checked: ${p}`).join("\n"),
    );
  }
  throw new BinaryNotFoundError(
    `Binary not found: ${relPath}\n` +
      checked.map((p) => `  checked: ${p}`).join("\n") +
      `\n  Run ./run.sh setup, build example/test fixtures with scripts/dev-shell.sh bash scripts/build-programs.sh, or install a package that includes wasm/${relPath}.`
  );
}

function isOriginalCompanionPath(relPath: string): boolean {
  const components = relPath.split("/");
  return components[0] === "programs" && ARCH_SEGMENTS.has(components[1]!) && components[2] === ".originals";
}

function originalCompanionRequest(adjusted: string): { packageName: string; executableRel: string } {
  const components = adjusted.split("/");
  const arch = components[1]!;
  const packageName = components[3];
  const projection = packageName === undefined ? null : selectedProgramPackage(packageName);
  const cacheKey = projection?.cacheKeys[arch];
  if (projection && cacheKey !== undefined) {
    const output = projection.members.find(member => member.kind === "output" &&
      member.originalWasm !== undefined && originalCompanionRelPath(projection.packageName, arch, cacheKey, member.originalWasm) === adjusted);
    if (output) return { packageName: projection.packageName, executableRel: `programs/${arch}/${output.mirrorPath}` };
  }

  const tier = ambientSourceOnlyTier();
  if (tier) {
    const loaded = readSourceOnlyProjectionAt(tier.root);
    const owner = loaded.ownerByMirrorPath.get(adjusted);
    const projected = owner && loaded.projection.packages.get(owner.packageName);
    const output = owner && projected?.members.find(member => member.kind === "output" &&
      member.originalWasm !== undefined && originalCompanionRelPath(owner.packageName, arch, owner.cacheKeySha256, member.originalWasm) === adjusted);
    if (owner && output) return { packageName: owner.packageName, executableRel: `programs/${arch}/${output.mirrorPath}` };
  }
  throw new Error(`Original companion is not owned by the selected package generation: ${adjusted}`);
}

function originalCompanionForExecutable(adjusted: string, executable: string): string {
  const request = originalCompanionRequest(adjusted);
  const original = resolveProgramOriginalWasmArtifact(request.executableRel, request.packageName, executable);
  if (!original || original.relPath !== adjusted) throw new Error(`Original companion association changed during resolution: ${adjusted}`);
  return original.path;
}

function resolveOriginalCompanionAsset(adjusted: string): string {
  const request = originalCompanionRequest(adjusted);
  return originalCompanionForExecutable(adjusted, resolveBinaryInFreshProgramContext(request.executableRel));
}

/**
 * Like `resolveBinary` but returns `null` instead of throwing when the
 * binary is absent. Callers choose how to handle the miss.
 */
export function tryResolveBinary(relPath: string): string | null {
  try {
    return resolveBinary(relPath);
  } catch (error) {
    if (error instanceof BinaryNotFoundError) return null;
    throw error;
  }
}

/**
 * The image builder's `lazy_url_prefix` for resolver-served lazy assets
 * (`images/rootfs/packages.kandelo-manifest`). The prefix drift test in
 * `host/test/binary-resolver.test.ts` keeps producer and consumer aligned.
 */
export const LAZY_BINARIES_URL_PREFIX = "binaries/";

/**
 * The resolver relPath a lazy asset URL names, or `null` when the URL is not
 * resolver-eligible. A manifest's `lazy_url=` may percent-encode path
 * segments, so segments decode before the portable-path check. A URL whose decoded
 * remainder is not a portable resolver path (aliases such as `..`, `.`, empty
 * segments, malformed encoding) never reaches the resolver.
 */
function decodedLazyAssetRelPath(url: string): string | null {
  const relative = url.replace(/^\/+/, "");
  let decoded: string;
  try {
    // Shell files and archives use the same image-owned reference grammar
    // as browser deployments. Resolve that identity without rewriting the
    // image or falling back to an unrelated literal checkout file.
    const encoded = relative.startsWith(LAZY_BINARIES_URL_PREFIX)
      ? relative.slice(LAZY_BINARIES_URL_PREFIX.length)
      : normalizeImageOwnedLazyReference(relative).slice("assets/".length);
    decoded = encoded
      .split("/")
      .map(decodeURIComponent)
      .join("/");
  } catch {
    return null;
  }
  return isPortableResolverPath(decoded) ? decoded : null;
}

/**
 * Lazy asset URLs come from VFS images, which are untrusted input: a `..`
 * segment could name any host file for the Node fetcher to read into the
 * guest. Reject the escape loudly instead of serving it.
 */
function literalLazyAssetPath(url: string): string {
  const relative = url.replace(/^\/+/, "");
  if (
    relative.includes("\0")
    || relative.split(/[/\\]/).some((part) => part === "..")
  ) {
    throw new Error(
      `Lazy asset URL must name a path inside the repository root: ${
        JSON.stringify(url)
      }`,
    );
  }
  return join(resolverRepoRoot(), relative);
}

/**
 * Absolute path serving an image-relative lazy asset URL on this host.
 *
 * VFS images name lazy assets by their deployment URL — `binaries/<relPath>`,
 * from the image builder's `lazy_url_prefix` (`images/rootfs/packages.kandelo-manifest`).
 * A deployed site really serves that path; a source checkout serves it
 * through the resolver tiers, the same ordered
 * `source-only-v1` → `local-binaries` → `binaries` lookup that selected the
 * image itself.
 *
 * Error contract: a genuine absence (`BinaryNotFoundError`) falls back to the
 * literal repo path, so a relative URL the resolver does not carry keeps its
 * historical meaning and a missing artifact surfaces as the fetcher's 404 —
 * under the default policy that literal path is a candidate the resolver
 * already checked and found absent. Every other resolver failure (artifact
 * policy rejection, an incomplete package closure, projection validation) is
 * rethrown with the URL attached: serving the literal bytes instead would
 * bypass the identity checks the resolver refused on.
 *
 * Boundary: resolution reads the tier state at call time, and plain lazy
 * files carry no content hash, so a tier rebuilt after the image was built
 * can serve bytes the image never recorded. Lazy archives and trees carry
 * SHA-256 and fail loudly on that divergence in `MemoryFileSystem`.
 */
export function resolveLazyAssetPath(url: string): string {
  const relPath = decodedLazyAssetRelPath(url);
  if (relPath === null) return literalLazyAssetPath(url);
  try {
    return resolveBinary(relPath);
  } catch (error) {
    if (error instanceof BinaryNotFoundError && !isOriginalCompanionPath(applyDefaultArch(relPath))) return literalLazyAssetPath(url);
    throw new Error(
      `Lazy asset ${JSON.stringify(url)} failed to resolve: ${
        error instanceof Error ? error.message : String(error)
      }`,
    );
  }
}

export type LazyAssetResolution = { path: string } | { error: Error };

/**
 * Resolve every image lazy asset URL after one source-projection freshness
 * check, capturing per-URL failures instead of throwing.
 *
 * The Node host starts this on the first lazy read in a resolver worker:
 * `resolveBinary` can shell out to the canonical Rust freshness checker,
 * so the syscall worker must not run this blocking checkpoint. A lazy read
 * awaits the completed checkpoint. A captured error is rethrown by the fetcher
 * only when its URL is actually fetched, so a latent bad artifact does not
 * abort boot.
 */
export function resolveLazyAssetPaths(
  urls: readonly string[],
): Map<string, LazyAssetResolution> {
  const relPaths = urls.flatMap((url) => decodedLazyAssetRelPath(url) ?? []);
  const resolutions = new Map<string, LazyAssetResolution>();
  withFreshProgramIndexes(relPaths, () => {
    for (const url of urls) {
      if (resolutions.has(url)) continue;
      try {
        resolutions.set(url, { path: resolveLazyAssetPath(url) });
      } catch (error) {
        resolutions.set(url, {
          error: error instanceof Error ? error : new Error(String(error)),
        });
      }
    }
  });
  return resolutions;
}

/**
 * Resolve several independent optional artifacts after one source-projection
 * freshness check.
 *
 * Unlike `tryResolveBinarySet`, these paths do not need to belong to one
 * package closure and the returned entries may independently be `null`.
 * Each package-owned path still resolves its complete declared closure from
 * one verified generation. Requests for multiple members of the same package
 * share that one pinned closure, so an atomic live-mirror replacement cannot
 * mix generations inside the returned batch. This API exists for consumers
 * such as the example runner that load many unrelated optional programs at
 * one synchronous boundary; invoking the canonical Rust freshness checker
 * once per program would make module startup scale with the number of
 * optional commands.
 */
export function tryResolveBinaries(
  relPaths: readonly string[],
): Array<string | null> {
  return resolveIndependentBinaries(relPaths).map((result) => {
    if (result instanceof Error) throw result;
    return result;
  });
}

export function resolveIndependentBinaries(
  relPaths: readonly string[],
): Array<string | null | Error> {
  const normalized = relPaths.map((path) => {
    try {
      return applyDefaultArch(path);
    } catch (error) {
      return error instanceof Error ? error : new Error(String(error));
    }
  });
  if (normalized.some((path) => path instanceof Error)) {
    const selected = resolveIndependentBinaries(normalized.filter((path): path is string => typeof path === "string"));
    let position = 0;
    return normalized.map((path) => path instanceof Error ? path : selected[position++]!);
  }
  if (sourceOnlyPolicyEnabled()) {
    const loaded = readSourceOnlyProjection();
    const resolvedByPath = new Map<string, string | Error>();
    const requestedOwners = new Set<SourceOnlyProjectionNode>();
    for (const relPath of relPaths) {
      const owner = loaded.ownerByMirrorPath.get(applyDefaultArch(relPath));
      if (owner) requestedOwners.add(owner);
    }
    for (const owner of requestedOwners) {
      try {
        for (const [relPath, path] of validateSourceOnlyNode(loaded, owner)) {
          resolvedByPath.set(relPath, path);
        }
      } catch (error) {
        for (const member of owner.members) {
          resolvedByPath.set(member.mirrorPath, error instanceof Error ? error : new Error(String(error)));
        }
      }
    }
    return relPaths.map((relPath) =>
      resolvedByPath.get(applyDefaultArch(relPath)) ?? null
    );
  }
  return withFreshProgramIndexes(relPaths, () => {
    if (relPaths.some(path => isOriginalCompanionPath(applyDefaultArch(path)))) {
      const results = new Array<string | null | Error>(relPaths.length).fill(null);
      const ordinary: string[] = [];
      const indices: number[] = [];
      relPaths.forEach((path, index) => {
        try {
          const adjusted = applyDefaultArch(path);
          ordinary.push(isOriginalCompanionPath(adjusted) ? originalCompanionRequest(adjusted).executableRel : path);
          indices.push(index);
        } catch (error) {
          results[index] = error instanceof Error ? error : new Error(String(error));
        }
      });
      const selected = resolveIndependentBinaries(ordinary);
      selected.forEach((path, position) => {
        const index = indices[position]!;
        try {
          const adjusted = applyDefaultArch(relPaths[index]!);
          results[index] = typeof path === "string" && isOriginalCompanionPath(adjusted)
            ? originalCompanionForExecutable(adjusted, path) : path;
        } catch (error) {
          results[index] = error instanceof Error ? error : new Error(String(error));
        }
      });
      return results;
    }
    const results = new Array<string | null | Error>(relPaths.length).fill(null);
    const independentRequests: Array<{
      index: number;
      relPath: string;
    }> = [];
    const packageGroups: Array<{
      closure: ProgramPackageClosure;
      requests: Array<{
        index: number;
        adjustedRelPath: string;
      }>;
    }> = [];

    for (const [index, relPath] of relPaths.entries()) {
      const adjustedRelPath = applyDefaultArch(relPath);
      let closure: ProgramPackageClosure | null;
      try {
        closure = discoverProgramPackageClosure(adjustedRelPath);
      } catch (error) {
        results[index] = error instanceof Error ? error : new Error(String(error));
        continue;
      }
      if (!closure) {
        independentRequests.push({ index, relPath });
        continue;
      }
      let group = packageGroups.find((candidate) =>
        samePackageClosure(candidate.closure, closure)
      );
      if (!group) {
        group = { closure, requests: [] };
        packageGroups.push(group);
      }
      group.requests.push({ index, adjustedRelPath });
    }

    for (const { closure, requests } of packageGroups) {
      // Resolve the declared closure once, then map every requested member
      // from those pinned paths. Re-resolving member-by-member would reopen a
      // race with the publisher's atomic live-directory replacement.
      let selected: string[] | null;
      try {
        selected = tryResolveBinarySetFromTiers(
          closure.members.map((member) => member.relPath),
          closure.members,
        );
      } catch (error) {
        for (const request of requests) {
          results[request.index] = error instanceof Error ? error : new Error(String(error));
        }
        continue;
      }
      if (selected === null) continue;
      const selectedByRelPath = new Map(
        closure.members.map((member, index) => [
          member.relPath,
          selected[index]!,
        ]),
      );
      for (const request of requests) {
        const resolved = selectedByRelPath.get(request.adjustedRelPath);
        if (resolved === undefined) {
          throw new Error(
            `Internal package projection omitted ${request.adjustedRelPath}`,
          );
        }
        results[request.index] = resolved;
      }
    }

    for (const { index, relPath } of independentRequests) {
      try {
        results[index] = resolveBinaryInFreshProgramContext(relPath);
      } catch (error) {
        if (error instanceof BinaryNotFoundError) continue;
        results[index] = error instanceof Error ? error : new Error(String(error));
      }
    }
    return results;
  });
}

/**
 * Resolve a related artifact set from one complete provenance tier.
 *
 * A partial or policy-invalid local tier is skipped as a whole when a later
 * tier is complete. If artifacts exist across the candidate roots but no
 * single root contains an accepted complete set, this throws instead of
 * silently composing a package from unrelated builds. It returns `null` only
 * when none of the requested artifacts exists in any tier.
 *
 * Returned paths preserve `relPaths` order and share one verified provenance
 * identity. For symlink-backed package closures they are canonical generation
 * member paths, not mutable live-mirror paths. The fetched cache still assumes
 * no concurrent force-rebuild or stale-entry repair of the same cache key.
 */
export function tryResolveBinarySet(relPaths: readonly string[]): string[] | null {
  if (sourceOnlyPolicyEnabled()) {
    if (relPaths.length === 0) return [];
    const loaded = readSourceOnlyProjection();
    const owned = relPaths.map((relPath) =>
      loaded.ownerByMirrorPath.has(applyDefaultArch(relPath))
    );
    if (owned.every((value) => !value)) return null;
    if (owned.some((value) => !value)) {
      throw new Error(
        "Package artifact closure is incomplete in the source-only projection",
      );
    }
    const resolvedByPath = new Map<string, string>();
    const requestedOwners = new Set(
      relPaths.map((relPath) =>
        loaded.ownerByMirrorPath.get(applyDefaultArch(relPath))!
      ),
    );
    for (const owner of requestedOwners) {
      for (const [relPath, path] of validateSourceOnlyNode(loaded, owner)) {
        resolvedByPath.set(relPath, path);
      }
    }
    return relPaths.map((relPath) =>
      resolvedByPath.get(applyDefaultArch(relPath))!
    );
  }
  return withFreshProgramIndexes(relPaths, () => {
    if (relPaths.some(path => isOriginalCompanionPath(applyDefaultArch(path)))) {
      const ordinary = relPaths.map(path => {
        const adjusted = applyDefaultArch(path);
        return isOriginalCompanionPath(adjusted) ? originalCompanionRequest(adjusted).executableRel : path;
      });
      const unique = [...new Set(ordinary.map(applyDefaultArch))];
      const selected = tryResolveBinarySet(unique);
      if (selected === null) return null;
      const pinned = new Map(unique.map((path, index) => [path, selected[index]!]));
      return relPaths.map((request, index) => {
        const path = pinned.get(applyDefaultArch(ordinary[index]!))!;
        const adjusted = applyDefaultArch(request);
        return isOriginalCompanionPath(adjusted) ? originalCompanionForExecutable(adjusted, path) : path;
      });
    }
    const closureMembers = closureMembersForRequestedSet(relPaths);
    return tryResolveBinarySetFromTiers(relPaths, closureMembers);
  });
}

function tryResolveBinarySetFromTiers(
  relPaths: readonly string[],
  closureMembers: readonly ProgramPackageClosureMember[] | null,
): string[] | null {
  if (relPaths.length === 0) return [];

  let anyExisting = false;
  const incomplete: string[] = [];
  for (const tier of binaryCandidateTiers()) {
    const selected: string[] = [];
    const unavailable: string[] = [];
    if (closureMembers) {
      const [programs, arch, packageName] = closureMembers[0]!.relPath.split("/");
      if (programs === "programs" && arch && packageName) {
        anyExisting ||= pathEntryExists(join(tier.root, programs, arch, packageName));
      }
    }
    for (const [index, relPath] of relPaths.entries()) {
      const candidates = tier.candidatesFor(relPath);
      const existing = candidates.filter(pathEntryExists);
      anyExisting ||= existing.length > 0;
      const candidate = chooseBinaryCandidate(
        candidates,
        relPath,
        closureMembers?.[index]?.forkInstrumentation,
        closureMembers?.[index]?.sideModule,
      );
      if (candidate) {
        selected.push(candidate);
      } else if (existing.length > 0) {
        unavailable.push(`${relPath} (rejected by artifact policy)`);
      } else {
        unavailable.push(`${relPath} (missing)`);
      }
    }
    if (unavailable.length === 0 && closureMembers) {
      const identity = pinPackageClosureIdentity(
        tier,
        selected,
        closureMembers,
      );
      if ("failure" in identity) {
        unavailable.push(`shared package identity rejected: ${identity.failure}`);
      } else {
        const rejectedPinnedMembers = identity.paths.flatMap((path, index) =>
          hasBinaryArtifactPolicyFailures(
            path,
            relPaths[index]!,
            closureMembers[index]!.forkInstrumentation,
            closureMembers[index]!.sideModule,
          )
            ? [relPaths[index]!]
            : []
        );
        if (rejectedPinnedMembers.length > 0) {
          unavailable.push(
            `pinned package generation rejected by artifact policy: ${rejectedPinnedMembers.join(", ")}`,
          );
        } else {
          return identity.paths;
        }
      }
    }
    if (unavailable.length === 0) {
      return selected.map((path, index) =>
        pinScalarCandidate(
          path,
          relPaths[index]!,
          closureMembers?.[index]?.forkInstrumentation,
          closureMembers?.[index]?.sideModule,
        )
      );
    }
    incomplete.push(
      `  ${tier.label} (${tier.root}): ${unavailable.join(", ")}`,
    );
  }

  if (!anyExisting) return null;
  throw new Error(
    "Package artifact closure is incomplete: no single provenance tier " +
      "contains every accepted artifact, and tiers will not be mixed.\n" +
      incomplete.join("\n"),
  );
}

/** Returns the absolute path of binaries/ whether or not it exists. */
export function binariesDir(): string {
  return join(resolverRepoRoot(), "binaries");
}

/** Returns the absolute path of local-binaries/ whether or not it exists. */
export function localBinariesDir(): string {
  return join(resolverRepoRoot(), "local-binaries");
}
