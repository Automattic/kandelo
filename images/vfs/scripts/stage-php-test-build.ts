/** Prepare the PHP PHPT suite and its package artifacts for the native image composer. */
import {
  chmodSync,
  copyFileSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  readlinkSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { createHash, type Hash } from "node:crypto";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { findRepoRoot, tryResolveBinary } from "../../../host/src/binary-resolver";
import { preparePhpTestFixtures } from "./php-test-fixtures";
import { ensureSourceExtract } from "./source-extract-helper";
import {
  prepareRuntimeMetadataXtask,
  readPackageRuntimeFileContract,
  resolvePackageRuntimeFile,
} from "../../../scripts/package-runtime-file";

const DEFAULT_FS_MAX_BYTES = 2 * 1024 * 1024 * 1024;

function hashInputPath(
  hash: Hash,
  label: string,
  path: string | null | undefined,
): void {
  hash.update(`input\0${label}\0`);
  if (!path || !existsSync(path)) {
    hash.update("missing\0");
    return;
  }
  const root = path;
  const visit = (current: string) => {
    const st = lstatSync(current);
    const rel = relative(root, current) || ".";
    hash.update(`${rel}\0${st.mode & 0o7777}\0`);
    if (st.isSymbolicLink()) {
      hash.update(`link\0${readlinkSync(current)}\0`);
    } else if (st.isDirectory()) {
      hash.update("dir\0");
      for (const entry of readdirSync(current).sort()) {
        if (entry === ".git" || entry === ".deps" || entry === ".libs") continue;
        visit(join(current, entry));
      }
    } else if (st.isFile()) {
      hash.update("file\0");
      hash.update(readFileSync(current));
    } else {
      hash.update("unsupported\0");
    }
  };
  visit(path);
}

interface PhpTestFingerprintInputs {
  sourceRoot: string;
  fixtureRoot: string;
  rootfsPath: string;
  phpPath: string;
  phpFpmPath?: string;
  extensionDirectories: readonly string[];
  intlPath?: string;
  icuPath?: string;
  runtimeContract?: {
    artifact: string;
    guestPath: string;
    mode: number;
  };
  maximumBytes: number;
}

function phpTestVfsFingerprint(inputs: PhpTestFingerprintInputs): string {
  const hash = createHash("sha256");
  hash.update(`php-test-vfs-v3\0max=${inputs.maximumBytes}\0`);
  hashInputPath(hash, "builder", fileURLToPath(import.meta.url));
  hashInputPath(
    hash,
    "fixture-preparation",
    join(dirname(fileURLToPath(import.meta.url)), "php-test-fixtures.ts"),
  );
  const repo = fileURLToPath(new URL("../../..", import.meta.url));
  for (const path of [
    "images/vfs/scripts/build-php-test-vfs-image.sh",
    "images/vfs/manifests/products/php-test.kandelo-manifest",
    "tools/xtask/src/vfs_image_build.rs",
    "tools/xtask/src/vfs_image_build",
    "crates/runtime-core/src",
    "Cargo.lock",
  ]) hashInputPath(hash, path, join(repo, path));
  hashInputPath(hash, "source", inputs.sourceRoot);
  hashInputPath(hash, "fixtures", inputs.fixtureRoot);
  hashInputPath(hash, "rootfs", inputs.rootfsPath);
  hashInputPath(hash, "php", inputs.phpPath);
  hashInputPath(hash, "php-fpm", inputs.phpFpmPath);
  for (const [index, extensionDir] of inputs.extensionDirectories.entries()) {
    hashInputPath(hash, `extensions-${index}`, extensionDir);
  }
  hashInputPath(hash, "intl", inputs.intlPath);
  hashInputPath(hash, "intl-icu-data", inputs.icuPath);
  if (inputs.runtimeContract !== undefined) {
    const runtime = inputs.runtimeContract;
    hash.update(
      `runtime-contract\0${runtime.artifact}\0${runtime.guestPath}\0${runtime.mode}\0`,
    );
  }
  return hash.digest("hex");
}

function collectPhptDirs(root: string): string[] {
  const dirs = new Set<string>();
  function walk(dir: string) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      if (entry.name === ".git" || entry.name === ".deps" || entry.name === ".libs") continue;
      const full = join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(full);
      } else if (entry.isFile() && entry.name.endsWith(".phpt")) {
        dirs.add(dir);
      }
    }
  }
  walk(root);
  // Some PHPTs include helper fixtures from extension directories that do not
  // themselves contain .phpt files. Keep those directories in the browser VFS
  // so SKIPIF sections behave like they do against a complete php-src tree.
  for (const rel of ["ext/dl_test/tests"]) {
    const full = join(root, rel);
    if (existsSync(full)) dirs.add(full);
  }
  return [...dirs].sort();
}

const SUPPORT_FILE_PATTERN =
  /\.(?:inc|php|phtml|pem|crt|csr|key|cnf|ini|txt|dat|data|json|xml|xsd|dtd|rng|csv|sql|stub)$/i;

function isTestPath(relPath: string): boolean {
  return relPath.split(/[\\/]+/).includes("tests");
}

function isSupportFileName(name: string): boolean {
  return SUPPORT_FILE_PATTERN.test(name);
}

function directoryHasSupportFiles(sourceRoot: string, dir: string): boolean {
  const relDir = relative(sourceRoot, dir);
  if (!relDir || !isTestPath(relDir)) return false;
  for (const entry of readdirSync(dir)) {
    if (!isSupportFileName(entry)) continue;
    try {
      if (statSync(join(dir, entry)).isFile()) return true;
    } catch {
      // Ignore unreadable or disappearing entries.
    }
  }
  return false;
}

function collectPhptSupportDirs(sourceRoot: string, phptDirs: string[]): string[] {
  const dirs = new Set<string>();
  const phptDirSet = new Set(phptDirs);
  for (const phptDir of phptDirs) {
    let current = dirname(phptDir);
    while (current !== sourceRoot && current.startsWith(sourceRoot)) {
      if (!phptDirSet.has(current) && directoryHasSupportFiles(sourceRoot, current)) {
        dirs.add(current);
      }
      const parent = dirname(current);
      if (parent === current) break;
      current = parent;
    }
  }
  return [...dirs].sort();
}

function copySupportFiles(
  sourceRoot: string,
  dir: string,
  mount: string,
): number {
  const relDir = relative(sourceRoot, dir);
  const destDir = join(mount, relDir);
  mkdirSync(destDir, { recursive: true, mode: 0o755 });
  let count = 0;
  for (const entry of readdirSync(dir)) {
    if (!isSupportFileName(entry)) continue;
    const relPath = relDir ? `${relDir}/${entry}` : entry;
    if (shouldExclude(sourceRoot, relPath)) continue;
    const full = join(dir, entry);
    if (stageFixture(full, join(destDir, entry))) count++;
  }
  return count;
}

function shouldExclude(sourceRoot: string, relPath: string): boolean {
  const base = relPath.split("/").pop() ?? relPath;
  if (relPath.includes("/.git/") || relPath.includes("/.deps/") || relPath.includes("/.libs/")) return true;
  if (base.startsWith(".nfs")) return true;
  if (isGeneratedPhptArtifact(sourceRoot, relPath)) return true;
  if (base.endsWith(".o") || base.endsWith(".lo") || base.endsWith(".la") || base.endsWith(".a")) return true;
  if (base === "php" || base === "phpdbg" || base === "php-cgi" || base === "php-fpm") {
    try {
      const st = statSync(join(sourceRoot, relPath));
      return st.size > 1024 * 1024;
    } catch {
      return true;
    }
  }
  return false;
}

function isGeneratedPhptArtifact(sourceRoot: string, relPath: string): boolean {
  const slash = relPath.lastIndexOf("/");
  const dir = slash >= 0 ? relPath.slice(0, slash) : "";
  const base = slash >= 0 ? relPath.slice(slash + 1) : relPath;

  // Some PHPTs create a same-stem directory next to the test and then remove
  // it from --CLEAN--. If a long browser run is interrupted during the test,
  // the source checkout/cache can retain a huge generated directory; baking it
  // into the immutable browser VFS changes the next run's initial state. Keep
  // small same-stem directories because upstream also uses that convention for
  // legitimate helper fixtures (for example ext/phar/tests/bug53872/).
  if (base && existsSync(join(sourceRoot, dir, `${base}.phpt`))) {
    try {
      const full = join(sourceRoot, relPath);
      const st = statSync(full);
      if (st.isDirectory() && readdirSync(full).length >= 100) {
        return true;
      }
    } catch {
      // Fall through to the file-artifact checks below.
    }
  }

  for (const suffix of [".skip.php", ".clean.php", ".php"]) {
    if (!base.endsWith(suffix)) continue;
    const stem = base.slice(0, -suffix.length);
    if (stem && existsSync(join(sourceRoot, dir, `${stem}.phpt`))) return true;
  }

  // Same-stem archives and databases are often committed PHPT fixtures. The
  // staging-copy lifecycle prevents this builder from contaminating its source
  // tree, so filename heuristics must not discard those legitimate inputs.
  return false;
}

function stageFixture(source: string, destination: string): boolean {
  const stat = lstatSync(source);
  if (stat.isSymbolicLink()) {
    symlinkSync(readlinkSync(source), destination);
  } else if (stat.isFile()) {
    copyFileSync(source, destination);
    chmodSync(destination, stat.mode & 0o7777);
  } else {
    return false;
  }
  return true;
}

function stageTestTree(sourceRoot: string, directory: string, destination: string): number {
  mkdirSync(destination, { recursive: true, mode: 0o755 });
  let count = 0;
  for (const child of readdirSync(directory, { withFileTypes: true })) {
    const source = join(directory, child.name);
    if (shouldExclude(sourceRoot, relative(sourceRoot, source))) continue;
    const target = join(destination, child.name);
    if (child.isDirectory()) {
      mkdirSync(target, { recursive: true });
      count += stageTestTree(sourceRoot, source, target);
      chmodSync(target, lstatSync(source).mode & 0o7777);
    } else if (stageFixture(source, target)) {
      count++;
    }
  }
  return count;
}

function prepareTests(sourceDirectory: string, fixtureDirectory: string, mount: string): void {
  const stagingRoot = mkdtempSync(join(tmpdir(), "kandelo-php-vfs-source-"));
  const phpSrc = join(stagingRoot, "php-src");
  try {
    cpSync(sourceDirectory, phpSrc, {
      recursive: true,
      dereference: false,
      filter: (path) => {
        const base = path.split(/[\\/]/).pop();
        return base !== ".git" && base !== ".deps" && base !== ".libs";
      },
    });
    preparePhpTestFixtures(phpSrc, fixtureDirectory);
    const phptDirs = collectPhptDirs(phpSrc);
    const supportDirs = collectPhptSupportDirs(phpSrc, phptDirs);
    let fileCount = 0;
    mkdirSync(mount, { recursive: true });
    for (const directory of phptDirs) {
      fileCount += stageTestTree(phpSrc, directory, join(mount, relative(phpSrc, directory)));
    }
    for (const directory of supportDirs) {
      fileCount += copySupportFiles(phpSrc, directory, mount);
    }
    console.log(`Staged ${fileCount} PHP test and fixture files`);
  } finally {
    rmSync(stagingRoot, { recursive: true, force: true });
  }
}

function main(): void {
  const repositoryRoot = findRepoRoot();
  const fixtureRoot = join(repositoryRoot, "tests/php-fixtures");
  const localSource = join(repositoryRoot, "packages/registry/php/php-src");
  const phpInput = process.env.WASM_POSIX_DEP_PHP_DIR;
  const runtime = phpInput === undefined
    ? resolvePackageRuntimeFile(repositoryRoot, "php", "icu.dat")
    : {
      ...readPackageRuntimeFileContract(repositoryRoot, "php", "icu.dat"),
      hostPath: join(phpInput, "icu.dat"),
      closureHostPaths: new Map(["php.wasm", "php-fpm.wasm", "intl.so"].map(
        name => [`php/${name}`, join(phpInput, name)],
      )),
    };
  const phpPath = process.env.PHP_WASM ?? runtime?.closureHostPaths.get("php/php.wasm")
    ?? join(localSource, "sapi/cli/php");
  const extensionDirectories = [
    dirname(phpPath),
    ...((process.env.PHP_EXTENSION_DIR ?? "").split(delimiter)
      .map((path) => path.trim()).filter(Boolean)),
  ];
  const phpFpmPath = process.env.PHP_FPM_WASM ??
    runtime?.closureHostPaths.get("php/php-fpm.wasm");
  const intlPath = runtime?.closureHostPaths.get("php/intl.so") ??
    [...extensionDirectories].reverse().map((dir) => join(dir, "intl.so"))
      .find((path) => existsSync(path));
  const rootfsPath = process.env.ROOTFS_VFS ?? tryResolveBinary("rootfs.kandelo-disk") ??
    tryResolveBinary("programs/rootfs.kandelo-disk") ?? join(repositoryRoot, "host/wasm/rootfs.kandelo-disk");
  const sourceRoot = process.env.PHP_SOURCE_DIR ?? ensureSourceExtract(
    "php",
    repositoryRoot,
    existsSync(localSource) ? localSource : undefined,
  );
  const maximumBytes = Number(process.env.PHP_TEST_VFS_MAX_BYTES ?? DEFAULT_FS_MAX_BYTES);
  const fingerprint = phpTestVfsFingerprint({
    sourceRoot,
    fixtureRoot,
    rootfsPath,
    phpPath,
    ...(phpFpmPath === undefined ? {} : { phpFpmPath }),
    extensionDirectories,
    ...(intlPath === undefined ? {} : { intlPath }),
    ...(runtime === undefined ? {} : { icuPath: runtime.hostPath }),
    ...(runtime === undefined
      ? {}
      : {
          runtimeContract: {
            artifact: runtime.artifact,
            guestPath: runtime.guestPath,
            mode: runtime.mode,
          },
        }),
    maximumBytes,
  });
  if (process.argv.includes("--print-fingerprint")) {
    process.stdout.write(`${fingerprint}\n`);
    return;
  }
  const staging = process.argv[2];
  if (!staging) throw new Error("Usage: stage-php-test-build.ts DESTINATION | --print-fingerprint");
  if (!Number.isSafeInteger(maximumBytes) || maximumBytes < 0) {
    throw new Error("PHP_TEST_VFS_MAX_BYTES must be a non-negative safe integer");
  }
  const extensions = new Map<string, string>();
  for (const directory of extensionDirectories) {
    if (!existsSync(directory)) continue;
    for (const entry of readdirSync(directory).sort()) {
      if (entry.endsWith(".so")) extensions.set(entry, join(directory, entry));
    }
  }
  if (intlPath !== undefined) {
    if (runtime === undefined) {
      throw new Error("PHP intl.so is present without its declared icu.dat runtime file");
    }
    extensions.set("intl.so", intlPath);
  }
  if (extensions.has("intl.so") !== (runtime !== undefined)) {
    throw new Error("PHP intl.so and icu.dat must be supplied together");
  }
  const extensionTree = join(staging, "extensions");
  mkdirSync(extensionTree);
  for (const [name, path] of extensions) {
    if (!/^[A-Za-z0-9_+-]+\.so$/.test(name) || statSync(path).size === 0) {
      throw new Error(`PHP extension input is invalid: ${name}`);
    }
    const output = join(extensionTree, name);
    copyFileSync(path, output);
    chmodSync(output, 0o755);
  }
  if (statSync(phpPath).size === 0) throw new Error("PHP executable input is empty");
  const inputs = {
    "base-path": resolve(rootfsPath),
    "php-path": resolve(phpPath),
    "xtask-path": prepareRuntimeMetadataXtask(repositoryRoot),
    "maximum-bytes": String(maximumBytes),
    ...(phpFpmPath === undefined ? {} : { "fpm-path": resolve(phpFpmPath) }),
    ...(runtime === undefined ? {} : { "icu-path": resolve(runtime.hostPath) }),
  };
  for (const [name, value] of Object.entries(inputs)) writeFileSync(join(staging, name), value);
  prepareTests(sourceRoot, fixtureRoot, join(staging, "phpt"));
  writeFileSync(join(staging, "metadata.json"), `${JSON.stringify({
    version: 1,
    fingerprint,
    generatedAt: new Date().toISOString(),
  }, null, 2)}\n`);
}

main();
