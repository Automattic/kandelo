/**
 * Finds built files such as `kernel.wasm` and `programs/bash/bash.wasm`.
 *
 * In a source checkout this is only a client: the rules are Rust
 * (`crates/artifact-resolver`), reached through `xtask resolve-artifacts`, one
 * process per call. `tools/xtask/src/resolve_artifacts.rs` says why there is no
 * resident process and when to reconsider that; one could go behind these
 * functions without changing a caller. Until then, ask for several files in
 * one call: each call that names a program checks the program index again.
 *
 * WHY TypeScript: the Node host, its tests and Vite call it synchronously from
 * JavaScript, and the installed npm package has no xtask. That package holds a
 * fixed set of files, so there a file is found by its name alone.
 */

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

function currentModuleDir(): string {
  if (typeof __dirname !== "undefined") return __dirname;
  return import.meta.url ? dirname(fileURLToPath(import.meta.url)) : process.cwd();
}

/**
 * Whether `dir` is a Kandelo checkout. The package name matters: an installed
 * host package may lie below an unrelated Cargo and npm workspace.
 */
function isRepoRoot(dir: string): boolean {
  try {
    return /^\s*\[workspace\]/m.test(readFileSync(join(dir, "Cargo.toml"), "utf8"))
      && JSON.parse(readFileSync(join(dir, "package.json"), "utf8"))?.name === "kandelo";
  } catch {
    return false;
  }
}

/** The checkout at or above `startFrom`, or above this module. */
export function findRepoRoot(startFrom?: string): string {
  let dir = resolve(startFrom ?? currentModuleDir());
  for (;;) {
    if (isRepoRoot(dir)) return dir;
    const parent = dirname(dir);
    if (parent === dir) {
      throw new Error("Could not find repo root (expected workspace Cargo.toml + package.json)");
    }
    dir = parent;
  }
}

function binaryTree(name: string): string {
  return join(findRepoRoot(process.env.WASM_POSIX_BINARY_RESOLVER_REPO_ROOT || undefined), name);
}

/** Returns the absolute path of binaries/ whether or not it exists. */
export function binariesDir(): string {
  return binaryTree("binaries");
}

/** Returns the absolute path of local-binaries/ whether or not it exists. */
export function localBinariesDir(): string {
  return binaryTree("local-binaries");
}

/** The host package's directory: `host/` in a checkout. */
function packageRoot(): string {
  return dirname(currentModuleDir());
}

/** The checkout this module belongs to, or null in an installed package. */
function ownCheckout(): string | null {
  const parent = dirname(packageRoot());
  return basename(packageRoot()) === "host" && isRepoRoot(parent) ? realpathSync(parent) : null;
}

function run(command: string, args: string[], cwd: string, input?: string): string {
  const result = spawnSync(command, args, {
    cwd, input, encoding: "utf8", maxBuffer: 256 * 1024 * 1024,
  });
  if (result.status === 0) return result.stdout;
  const how = result.signal ? `was killed by ${result.signal}` : `exited with ${result.status}`;
  const detail = result.error?.message ?? result.stderr.trim();
  throw new Error(`${command} ${args.join(" ")} ${how}: ${detail}`);
}

let preparedXtask: { checkout: string; path: string } | null = null;

/**
 * An xtask built from `checkout`, prepared once per process. After a change to
 * its Rust sources that build takes minutes, so a test runner does it first
 * and gives its workers the path in `WASM_POSIX_XTASK_BIN`.
 */
export function prepareXtask(checkout: string): string {
  const given = process.env.WASM_POSIX_XTASK_BIN;
  if (given) return resolve(checkout, given);
  if (preparedXtask?.checkout !== checkout) {
    const path = run("bash", [join(checkout, "scripts/prepare-xtask.sh")], checkout).trim();
    preparedXtask = { checkout, path };
  }
  return preparedXtask.path;
}

/**
 * Where downloaded program packages are kept, as `default_cache_root` in
 * tools/xtask/src/build_deps.rs has it. Vite needs it before any lookup, and
 * starting up must not build xtask.
 */
export function binaryProgramCacheRoot(): string {
  const { WASM_POSIX_BINARY_CACHE_ROOT: given, XDG_CACHE_HOME: xdg, HOME: home } = process.env;
  const root = given !== undefined
    ? resolve(findRepoRoot(), given)
    : xdg !== undefined ? resolve(xdg, "kandelo") : home ? resolve(home, ".cache/kandelo") : "/tmp/kandelo";
  return join(root, "programs");
}

export interface ProgramOriginal {
  path: string;
  packageName: string;
  relPath: string;
  sourceArtifact: string;
  cacheKey: string;
  mode: number;
  size: number;
  sha256: string;
}

/** `Request` and `Answer` in tools/xtask/src/resolve_artifacts.rs. */
type Request =
  | { resolve: string }
  | { lazyUrl: string }
  | { original: { path: string; package: string; executable: string } };
interface Answer {
  path?: string;
  sha256?: string;
  size?: number;
  original?: ProgramOriginal | null;
  missing?: string;
  error?: string;
}

function ask(requests: Request[]): Answer[] {
  if (requests.length === 0) return [];
  const checkout = ownCheckout();
  if (checkout === null) return requests.map(askInstalledPackage);
  const args = ["resolve-artifacts", "--source-repo-root", checkout, "--batch"];
  const output = run(prepareXtask(checkout), args, checkout, JSON.stringify({ requests }));
  return (JSON.parse(output) as { answers: Answer[] }).answers;
}

function askInstalledPackage(request: Request): Answer {
  if (!("resolve" in request)) return { error: "This lookup needs a Kandelo source checkout" };
  const root = join(packageRoot(), "wasm");
  const path = resolve(root, request.resolve);
  if (relative(root, path).split(sep)[0] === "..") {
    return { error: `Not a file of the installed package: ${request.resolve}` };
  }
  return existsSync(path) ? { path } : { missing: `Binary not found: ${path}` };
}

/** Nothing carries the artifact, as opposed to carrying one that is refused. */
export class BinaryNotFoundError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "BinaryNotFoundError";
  }
}

function pathOrError(answer: Answer): string | Error {
  if (answer.path !== undefined) return answer.path;
  return answer.missing !== undefined
    ? new BinaryNotFoundError(answer.missing)
    : new Error(answer.error);
}

/** Resolve several files that must all exist. */
export function resolveBinaries(relPaths: readonly string[]): string[] {
  return ask(relPaths.map((path) => ({ resolve: path }))).map((answer) => {
    const path = pathOrError(answer);
    if (path instanceof Error) throw path;
    return path;
  });
}

/**
 * Resolve one file, e.g. `kernel.wasm` or `programs/git/git.wasm`. `programs/x`
 * means the wasm32 build; name `programs/wasm64/x` for the other one.
 */
export function resolveBinary(relPath: string): string {
  return resolveBinaries([relPath])[0]!;
}

/** Like `resolveBinaries`, with each absent file as null and each refusal as its error. */
export function resolveIndependentBinaries(relPaths: readonly string[]): Array<string | null | Error> {
  return ask(relPaths.map((path) => ({ resolve: path }))).map((answer) =>
    answer.missing === undefined ? pathOrError(answer) : null
  );
}

/** Like `resolveBinaries`, with null for each file nothing carries. */
export function tryResolveBinaries(relPaths: readonly string[]): Array<string | null> {
  return resolveIndependentBinaries(relPaths).map((path) => {
    if (path instanceof Error) throw path;
    return path;
  });
}

/** Like `resolveBinary`, with null for a file nothing carries. */
export function tryResolveBinary(relPath: string): string | null {
  return tryResolveBinaries([relPath])[0]!;
}

/** Resolve files that are only useful together: all of them, or null if there are none. */
export function tryResolveBinarySet(relPaths: readonly string[]): string[] | null {
  const paths = tryResolveBinaries(relPaths);
  const found = paths.filter((path) => path !== null);
  if (found.length === paths.length) return found;
  if (found.length === 0) return null;
  throw new Error(`Artifact set is incomplete, missing ${relPaths.filter((_, i) => paths[i] === null).join(", ")}`);
}

export type LazyAssetResolution = { path: string } | { error: Error };

/** The file each lazy address of an image names, or why it cannot be served. */
export function resolveLazyAssetPaths(urls: readonly string[]): Map<string, LazyAssetResolution> {
  const answers = ask(urls.map((url) => ({ lazyUrl: url }))).map(pathOrError);
  return new Map(urls.map((url, index) => {
    const path = answers[index]!;
    return [url, path instanceof Error ? { error: path } : { path }];
  }));
}

/** The program a resolved one was instrumented from, or null when its package keeps none. */
export function resolveProgramOriginalWasmArtifact(
  relPath: string,
  packageName: string,
  executable: string,
): ProgramOriginal | null {
  const [answer] = ask([{ original: { path: relPath, package: packageName, executable } }]);
  if (answer!.original === undefined) throw new Error(answer!.error);
  return answer!.original;
}

/** The tree the source-only policy serves from, or null under the default policy. */
export function sourceOnlyBinaryRoot(): string | null {
  if (process.env.WASM_POSIX_RESOLUTION_POLICY !== "source-only-v1") return null;
  const root = process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT;
  if (!root) throw new Error("source-only-v1 requires WASM_POSIX_SOURCE_ONLY_BINARY_ROOT");
  return root;
}

export interface SourceOnlyBinarySnapshot {
  relPath: string;
  sha256: string;
  bytes: Uint8Array;
}

export interface SourceOnlyBinarySnapshotSession {
  /** The files' bytes, or null for one the receipt does not list. */
  snapshots(relPaths: readonly string[], maxTotalBytes: number): Array<SourceOnlyBinarySnapshot | null>;
  /** Changes when a build replaces the receipt, so a caller can drop what it kept. */
  authority?(): string;
}

/** Reads files of the source-only tree and checks the bytes against its receipt. */
export function createSourceOnlyBinarySnapshotSession(): SourceOnlyBinarySnapshotSession {
  const root = sourceOnlyBinaryRoot();
  if (root === null) throw new Error("Source-only binary snapshots require source-only-v1 resolution");
  return {
    authority() {
      const receipt = join(root, ".kandelo/source-only-program-projection-v1.json");
      const { dev, ino, size, mtimeNs, ctimeNs } = statSync(receipt, { bigint: true });
      return [dev, ino, size, mtimeNs, ctimeNs].join(":");
    },
    snapshots(relPaths, maxTotalBytes) {
      const unique = [...new Set(relPaths)];
      const answers = ask(unique.map((path) => ({ resolve: path })));
      if (answers.reduce((total, { size = 0 }) => total + size, 0) > maxTotalBytes) {
        throw new Error(`SourceOnly snapshot batch exceeds the ${maxTotalBytes}-byte limit`);
      }
      const captured = new Map(unique.map((relPath, index) => {
        const answer = answers[index]!;
        if (answer.missing !== undefined) return [relPath, null];
        const path = pathOrError(answer);
        if (path instanceof Error) throw path;
        const bytes = readFileSync(path);
        const sha256 = createHash("sha256").update(bytes).digest("hex");
        if (sha256 !== answer.sha256) throw new Error(`Source-only file changed while it was read: ${path}`);
        return [relPath, { relPath: relative(root, path).split(sep).join("/"), sha256, bytes }];
      }));
      return relPaths.map((relPath) => captured.get(relPath)!);
    },
  };
}

/** Read one file of the source-only tree. */
export function snapshotSourceOnlyBinary(relPath: string): SourceOnlyBinarySnapshot {
  const [snapshot] = createSourceOnlyBinarySnapshotSession().snapshots([relPath], Number.MAX_SAFE_INTEGER);
  if (snapshot === null) throw new BinaryNotFoundError(`Not in the source-only tree: ${relPath}`);
  return snapshot!;
}
