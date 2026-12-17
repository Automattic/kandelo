#!/usr/bin/env node
// Find the file that serves each rootfs package output, and its retained
// original, for `xtask vfs-image prepare-rootfs --sources`.
//
// WHY TypeScript: the answers come from the repository's binary resolver
// (host/src/binary-resolver.ts), which is still TypeScript because the Node
// host and the npm package run it. The image's recorded digests must describe
// the bytes the hosts later serve, so this asks that same resolver instead of
// keeping a second lookup. Everything else -- reading the package list,
// digesting outputs, checking originals against the programs that reference
// them, writing manifest lines, building the image -- is Rust. Removal
// condition: the resolver is ported to Rust and prepare-rootfs calls it
// directly (local plan, campaign R).
import { createHash } from "node:crypto";
import { lstatSync, readFileSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { spawnSync } from "node:child_process";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function usage() {
  return [
    "Usage: node scripts/resolve-rootfs-package-sources.mjs --xtask <path> --packages <fragment> --out <json> [options]",
    "",
    "  --binaries-dir <path>         take outputs only from this artifact tree",
    "  --original-inputs-out <path>  write the retained originals the resolver",
    "                                found as a kandelo-dependency-original-inputs file",
    "",
    "Without --binaries-dir, every output is resolved by scripts/resolve-binary.sh,",
    "the resolver the hosts serve lazy outputs from.",
    "",
  ].join("\n");
}

function parseArgs(argv) {
  const values = {};
  const names = new Set(["--xtask", "--packages", "--out", "--binaries-dir", "--original-inputs-out"]);
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") return "help";
    if (!names.has(arg) || values[arg] !== undefined) throw new Error(`unknown or repeated argument: ${arg}`);
    const value = argv[++i];
    if (!value) throw new Error(`${arg} requires a value`);
    values[arg] = value;
  }
  for (const required of ["--xtask", "--packages", "--out"]) {
    if (!values[required]) throw new Error(`${required} is required`);
  }
  return values;
}

/**
 * A resolver path is also a URL path below `binaries/`, so it must have one
 * spelling: canonical, NFC, and free of control characters. (Rust checks the
 * rest of the grammar; NFC needs Unicode tables xtask does not carry.)
 */
function requireBinaryPath(value, context) {
  const segments = value.split("/");
  if (
    value.startsWith("/") || value.includes("\\") || /[\u0000-\u001f\u007f\s]/.test(value) ||
    /^[A-Za-z]:\//.test(value) ||
    segments.some((segment) => segment === "" || segment === "." || segment === "..") ||
    value.normalize("NFC") !== value
  ) {
    throw new Error(`${context}: binary must be a canonical NFC relative POSIX path without control characters`);
  }
  try {
    for (const segment of segments) encodeURIComponent(segment);
  } catch {
    throw new Error(`${context}: binary contains ill-formed Unicode`);
  }
  return value;
}

/** The package outputs the fragment declares, as Rust's parser reads them. */
function packageOutputs(xtask, packages) {
  const result = spawnSync(xtask, ["vfs-image", "entries", packages, "--json"], {
    cwd: repoRoot, encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(result.stderr.trim());
  return JSON.parse(result.stdout).entries
    .filter((entry) => entry.kind === "node" && entry.type === "f" && entry.artifact !== undefined)
    .map((entry) => ({
      package: entry.package,
      binary: requireBinaryPath(entry.artifact, `${entry.location}: package ${entry.package} output`),
    }));
}

function resolveWithin(root, binaryRel) {
  const candidate = resolve(root, binaryRel);
  const fromRoot = relative(root, candidate);
  if (fromRoot === "" || fromRoot === ".." || fromRoot.startsWith(`..${sep}`) || isAbsolute(fromRoot)) {
    throw new Error(`binary path escapes its artifact tree: ${binaryRel}`);
  }
  return candidate;
}

function requireRegularFile(path, binaryRel, treeName) {
  let linkStat;
  try {
    linkStat = lstatSync(path);
  } catch (e) {
    if (e?.code === "ENOENT") return false;
    throw e;
  }
  let targetStat;
  try {
    targetStat = statSync(path);
  } catch (e) {
    const detail = e?.code ? ` (${e.code})` : "";
    throw new Error(`binary in ${treeName} is not a usable regular file${detail}: ${binaryRel}\n  path: ${path}`);
  }
  if (!targetStat.isFile()) {
    const kind = linkStat.isSymbolicLink() ? "symlink target" : "filesystem node";
    throw new Error(`binary in ${treeName} is not a regular file (${kind}): ${binaryRel}\n  path: ${path}`);
  }
  return true;
}

function resolveFromSelectedTree(binaryRel, binariesDir) {
  const selectedRoot = resolve(repoRoot, binariesDir);
  const selected = resolveWithin(selectedRoot, binaryRel);
  if (requireRegularFile(selected, binaryRel, "selected artifact tree")) return selected;
  throw new Error(
    `binary not found for rootfs package output: ${binaryRel}\n` +
      `  checked selected artifact tree: ${selected}\n` +
      `  Resolve the package into ${selectedRoot} before building the rootfs.`,
  );
}

/**
 * Ask the repository's binary resolver for every output at once.
 *
 * The image records a digest and size for each lazy output, and the host
 * serves that output later by asking the resolver. The digest is only correct
 * if it describes the bytes the host will serve, so both answers must come
 * from one resolution process. An earlier private lookup (`local-binaries/`,
 * then `binaries/`) disagreed with the resolver's local-build tier, and every
 * `/bin/sh` read then failed its digest with EIO.
 *
 * One call for all outputs: the resolver checks the program-package
 * projection's freshness once per call, not once per output.
 */
function resolveThroughResolver(binaryRels) {
  if (binaryRels.length === 0) return [];
  const result = spawnSync("bash", [resolve(repoRoot, "scripts/resolve-binary.sh"), ...binaryRels], {
    cwd: repoRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"],
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    // The tail only: the wrapper may first rebuild its checker (cargo
    // output), and the resolver's own explanation comes last.
    const explanation = result.stderr.trim().split("\n").slice(-30).join("\n");
    throw new Error(
      `the binary resolver could not resolve every rootfs package output (exit ${result.status}):\n` +
        `${explanation}\n  Build the packages locally (./run.sh setup) before building the rootfs.`,
    );
  }
  const paths = result.stdout.split("\n").filter((line) => line.length > 0);
  if (paths.length !== binaryRels.length) {
    throw new Error(`the binary resolver answered ${paths.length} path(s) for ${binaryRels.length} output(s)`);
  }
  return binaryRels.map((binaryRel, index) => {
    const path = paths[index];
    if (!isAbsolute(path)) throw new Error(`the binary resolver answered a relative path for ${binaryRel}: ${path}`);
    if (!requireRegularFile(path, binaryRel, "resolved artifact")) {
      throw new Error(`the binary resolver answered a missing file for ${binaryRel}: ${path}`);
    }
    return path;
  });
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

/**
 * The retained original of each output, as the resolver finds it. Rust checks
 * each one against the program's own reference before installing it.
 */
async function findOriginals(outputs, { binariesDir, resolverMode }) {
  // A package build hands its originals over itself; prepare-rootfs reads that.
  if (process.env.WASM_POSIX_DEP_OUT_DIR !== undefined) return [];
  const projection = binariesDir &&
    statSync(resolve(repoRoot, binariesDir, ".kandelo/source-only-program-projection-v1.json"), { throwIfNoEntry: false });
  const marker = Buffer.from("kandelo.original-program");
  const candidates = outputs.filter((output) =>
    resolverMode || projection || readFileSync(output.path).includes(marker));
  if (candidates.length === 0) return [];
  if (projection) {
    process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
    process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = resolve(repoRoot, binariesDir);
  }
  const { register } = await import("tsx/esm/api");
  const loader = register({ namespace: "kandelo-rootfs-originals" });
  let resolveProgramOriginalWasmArtifact;
  try {
    ({ resolveProgramOriginalWasmArtifact } = await loader.import("../host/src/binary-resolver.ts", import.meta.url));
  } finally {
    await loader.unregister();
  }
  const inputs = [];
  for (const output of candidates) {
    const key = `WASM_POSIX_DEP_${output.package.replaceAll("-", "_").toUpperCase()}_DIR`;
    const original = resolveProgramOriginalWasmArtifact(output.binary, output.package, output.path, process.env[key]);
    if (original === null) continue;
    const program = readFileSync(output.path);
    inputs.push({
      packageName: output.package,
      resolverPath: output.binary,
      executablePath: output.path,
      executableSize: program.byteLength,
      executableSha256: sha256Hex(program),
      original: {
        packageName: original.packageName,
        path: realpathSync(original.path),
        relPath: original.relPath,
        sourceArtifact: original.sourceArtifact,
        cacheKey: original.cacheKey,
        mode: original.mode,
        size: original.size,
        sha256: original.sha256,
      },
    });
  }
  return inputs;
}

try {
  const args = parseArgs(process.argv.slice(2));
  if (args === "help") {
    process.stdout.write(usage());
    process.exit(0);
  }
  const binariesDir = args["--binaries-dir"];
  const declared = packageOutputs(args["--xtask"], resolve(repoRoot, args["--packages"]));
  const binaries = declared.map((output) => output.binary);
  const answers = binariesDir === undefined
    ? resolveThroughResolver(binaries)
    : binaries.map((binaryRel) => resolveFromSelectedTree(binaryRel, binariesDir));
  // Canonical paths: prepare-rootfs reads each output without following links.
  const outputs = declared.map((output, index) => ({ ...output, path: realpathSync(answers[index]) }));
  writeFileSync(resolve(repoRoot, args["--out"]), `${JSON.stringify({
    schema: 1,
    kind: "kandelo-rootfs-package-sources",
    // One entry per resolver path: an output may be installed at several paths.
    sources: [...new Map(outputs.map((output) => [output.binary, output.path]))]
      .map(([resolverPath, path]) => ({ resolverPath, path })),
  }, null, 2)}\n`);
  if (args["--original-inputs-out"] !== undefined) {
    const inputs = await findOriginals(outputs, { binariesDir, resolverMode: binariesDir === undefined });
    writeFileSync(resolve(repoRoot, args["--original-inputs-out"]), `${JSON.stringify({
      schema: 1,
      kind: "kandelo-dependency-original-inputs",
      consumerPackage: process.env.WASM_POSIX_DEP_NAME ?? "rootfs",
      inputs,
    }, null, 2)}\n`);
  }
  process.stdout.write(`resolved ${outputs.length} rootfs package output(s)\n`);
} catch (e) {
  const msg = e instanceof Error ? e.message : String(e);
  process.stderr.write(`resolve-rootfs-package-sources: ${msg}\n`);
  process.exit(1);
}
