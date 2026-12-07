#!/usr/bin/env node
import { createHash } from "node:crypto";
import {
  constants,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { spawnSync } from "node:child_process";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

import { parseManifest, parseManifestSection } from "../tools/mkrootfs/src/manifest.ts";
import { validateManifestEntries } from "../tools/mkrootfs/src/validate.ts";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const canonicalManifest = "images/vfs/MANIFEST";

function usage() {
  return [
    "Usage: node scripts/generate-rootfs-package-manifest.mjs [options]",
    "",
    "Options:",
    "  --packages <path>  package fragment (default: rootfs-packages in images/vfs/MANIFEST)",
    "  --print-packages   list the packages that own entries in the fragment",
    "  --binaries-dir <path>",
    "                     resolve outputs only from this artifact tree",
    "  --stage-resolver-binaries <path>",
    "                     copy exact direct-dependency outputs into this new",
    "                     artifact tree, then resolve outputs only from it",
    "  --resolved-output-map <path>",
    "                     consume exact embedded paths or lazy references",
    "                     without consulting an artifact tree",
    "  --original-inputs <path>",
    "                     consume versioned resolver-owned original bindings",
    "  --default-install <lazy|eager>",
    "                     override the configured default for outputs without",
    "                     an explicit package or output install mode",
    "  --out <path>       generated mkrootfs manifest fragment (required)",
    "  --help             print this message",
    "",
    "Without --binaries-dir, --stage-resolver-binaries or --resolved-output-map,",
    "every output is resolved by scripts/resolve-binary.sh, the resolver the",
    "hosts serve lazy outputs from.",
    "",
  ].join("\n");
}

function parseArgs(argv) {
  let packages = canonicalManifest;
  let printPackages = false;
  let binariesDir;
  let stageResolverBinaries;
  let resolvedOutputMap;
  let originalInputs;
  let defaultInstall;
  let out;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") return "help";
    if (arg === "--packages") {
      packages = argv[++i];
      if (!packages) throw new Error("--packages requires a value");
      continue;
    }
    if (arg === "--print-packages") {
      printPackages = true;
      continue;
    }
    if (arg === "--out") {
      out = argv[++i];
      if (!out) throw new Error("--out requires a value");
      continue;
    }
    if (arg === "--binaries-dir") {
      binariesDir = argv[++i];
      if (!binariesDir) throw new Error("--binaries-dir requires a value");
      continue;
    }
    if (arg === "--stage-resolver-binaries") {
      stageResolverBinaries = argv[++i];
      if (!stageResolverBinaries) {
        throw new Error("--stage-resolver-binaries requires a value");
      }
      continue;
    }
    if (arg === "--resolved-output-map") {
      resolvedOutputMap = argv[++i];
      if (!resolvedOutputMap) {
        throw new Error("--resolved-output-map requires a value");
      }
      continue;
    }
    if (arg === "--default-install") {
      defaultInstall = argv[++i];
      if (!defaultInstall) {
        throw new Error("--default-install requires a value");
      }
      if (defaultInstall !== "lazy" && defaultInstall !== "eager") {
        throw new Error(
          '--default-install must be either "lazy" or "eager"',
        );
      }
      continue;
    }
    if (arg === "--original-inputs") {
      originalInputs = argv[++i];
      if (!originalInputs) throw new Error("--original-inputs requires a value");
      continue;
    }
    throw new Error(`unknown argument: ${arg}`);
  }
  if (!out && !printPackages) throw new Error("--out is required");
  if ([binariesDir, stageResolverBinaries, resolvedOutputMap].filter(Boolean).length > 1) {
    throw new Error(
      "--binaries-dir, --stage-resolver-binaries, and --resolved-output-map are mutually exclusive",
    );
  }
  return {
    packages,
    printPackages,
    binariesDir,
    stageResolverBinaries,
    resolvedOutputMap,
    originalInputs,
    defaultInstall,
    out,
  };
}

function stripComment(line) {
  let inString = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (ch === '"' && line[i - 1] !== "\\") inString = !inString;
    if (ch === "#" && !inString) return line.slice(0, i);
  }
  return line;
}

function parseValue(raw) {
  const value = raw.trim();
  if (value.startsWith("[") && value.endsWith("]")) {
    const inner = value.slice(1, -1).trim();
    if (!inner) return [];
    return inner
      .split(",")
      .map((part) => part.trim())
      .filter((part) => part.length > 0)
      .map((part) => parseValue(part));
  }
  if (value.startsWith('"') && value.endsWith('"')) {
    return value.slice(1, -1).replace(/\\"/g, '"').replace(/\\\\/g, "\\");
  }
  if (/^[0-9]+$/.test(value)) return Number(value);
  throw new Error(`unsupported TOML value: ${raw}`);
}

function parsePackagesToml(text) {
  const root = {
    default_install: "lazy",
    lazy_url_prefix: "",
    packages: [],
  };
  let currentPackage = null;
  let currentOutput = null;

  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const line = stripComment(lines[i]).trim();
    if (!line) continue;

    if (line === "[[packages]]") {
      currentPackage = { outputs: [] };
      root.packages.push(currentPackage);
      currentOutput = null;
      continue;
    }
    if (line === "[[packages.outputs]]") {
      if (!currentPackage) {
        throw new Error(`line ${i + 1}: [[packages.outputs]] before [[packages]]`);
      }
      currentOutput = {};
      currentPackage.outputs.push(currentOutput);
      continue;
    }

    const match = /^([A-Za-z0-9_]+)\s*=\s*(.+)$/.exec(line);
    if (!match) throw new Error(`line ${i + 1}: expected key = value`);
    const [, key] = match;
    let raw = match[2];
    if (raw.trim().startsWith("[") && !raw.trim().endsWith("]")) {
      const startLine = i + 1;
      while (++i < lines.length) {
        const next = stripComment(lines[i]).trim();
        raw += ` ${next}`;
        if (next.endsWith("]")) break;
      }
      if (!raw.trim().endsWith("]")) {
        throw new Error(`line ${startLine}: unterminated array`);
      }
    }
    const target = currentOutput ?? currentPackage ?? root;
    target[key] = parseValue(raw);
  }

  return root;
}

function readPackageFragment(path) {
  const text = readFileSync(path, "utf8");
  // External callers may still pass a TOML mapping to --packages. The shipped
  // base image uses the same flat declarations as the other image builders.
  if (path.endsWith(".toml")) return parsePackagesToml(text);

  const entries = path === resolve(repoRoot, canonicalManifest)
    ? parseManifestSection(text, "rootfs-packages", path)
    : parseManifest(text, path);
  validateManifestEntries(entries);
  const packages = new Map();
  const files = new Map();
  for (const entry of entries) {
    if (entry.kind === "node" && entry.type === "l") continue;
    if (entry.kind !== "node" || entry.type !== "f" || !entry.artifact || !entry.package) {
      throw new Error(`${path} line ${entry.lineNumber}: expected a package-owned artifact`);
    }
    let pkg = packages.get(entry.package);
    if (!pkg) {
      pkg = { name: entry.package, outputs: [] };
      packages.set(entry.package, pkg);
    }
    const output = {
      binary: entry.artifact,
      source_artifact: entry.artifactSource,
      output: entry.id,
      path: entry.path,
      mode: entry.mode.toString(8).padStart(4, "0"),
      uid: entry.uid,
      gid: entry.gid,
      lazy_url: entry.lazyUrl,
      install: entry.lazyUrl === undefined ? "eager" : undefined,
      aliases: [],
    };
    pkg.outputs.push(output);
    files.set(entry.path, { owner: entry.package, output });
  }
  for (const entry of entries) {
    if (entry.kind !== "node" || entry.type !== "l") continue;
    const file = files.get(entry.target);
    if (!file || entry.package !== file.owner ||
        entry.uid !== file.output.uid || entry.gid !== file.output.gid) {
      throw new Error(`${path} line ${entry.lineNumber}: alias must match its artifact's package and ownership`);
    }
    file.output.aliases.push(entry.path);
  }
  return { default_install: "lazy", packages: [...packages.values()] };
}

function asArray(value, name) {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.some((v) => typeof v !== "string")) {
    throw new Error(`${name} must be an array of strings`);
  }
  return value;
}

function modeString(mode) {
  if (typeof mode === "string" && /^[0-7]+$/.test(mode)) {
    return mode.padStart(4, "0");
  }
  const numeric = mode ?? 0o755;
  if (!Number.isInteger(numeric) || numeric < 0) {
    throw new Error(`mode must be a non-negative integer`);
  }
  return numeric.toString(8).padStart(4, "0");
}

function requireString(obj, key, context) {
  const value = obj[key];
  if (typeof value !== "string" || value.length === 0) {
    throw new Error(`${context}: ${key} is required`);
  }
  if (/\s/.test(value)) {
    throw new Error(`${context}: ${key} must not contain whitespace`);
  }
  return value;
}

function requireBinaryPath(obj, context) {
  const value = requireString(obj, "binary", context);
  const segments = value.split("/");
  if (
    value.startsWith("/") ||
    value.includes("\\") ||
    /[\u0000-\u001f\u007f]/.test(value) ||
    /^[A-Za-z]:\//.test(value) ||
    segments.some((segment) => segment === "" || segment === "." || segment === "..") ||
    value.normalize("NFC") !== value
  ) {
    throw new Error(
      `${context}: binary must be a canonical NFC relative POSIX path without control characters`,
    );
  }
  try {
    for (const segment of segments) encodeURIComponent(segment);
  } catch {
    throw new Error(`${context}: binary contains ill-formed Unicode`);
  }
  return value;
}

function resolveWithin(root, binaryRel) {
  const candidate = resolve(root, binaryRel);
  const fromRoot = relative(root, candidate);
  if (
    fromRoot === "" ||
    fromRoot === ".." ||
    fromRoot.startsWith(`..${sep}`) ||
    isAbsolute(fromRoot)
  ) {
    throw new Error(`binary path escapes its artifact tree: ${binaryRel}`);
  }
  return candidate;
}

function portableArtifactPath(value, context) {
  if (
    typeof value !== "string" ||
    value.length === 0 ||
    value.startsWith("/") ||
    value.includes("\\") ||
    /[\u0000-\u001f\u007f]/.test(value) ||
    value.split("/").some((segment) => segment === "" || segment === "." || segment === "..") ||
    value.normalize("NFC") !== value
  ) {
    throw new Error(
      `${context} must be a canonical NFC relative POSIX path without control characters`,
    );
  }
  return value;
}

function dependencyEnvKey(packageName) {
  return `WASM_POSIX_DEP_${packageName.toUpperCase().replaceAll("-", "_")}_DIR`;
}

function requireFreshDirectory(path, context) {
  try {
    lstatSync(path);
  } catch (e) {
    if (e?.code === "ENOENT") {
      mkdirSync(path, { recursive: true });
      return;
    }
    throw e;
  }
  throw new Error(`${context} already exists; refusing to reuse staged artifacts: ${path}`);
}

function requireResolverDependencyRoot(packageName) {
  const envName = dependencyEnvKey(packageName);
  const configured = process.env[envName];
  if (!configured) {
    throw new Error(
      `package ${packageName}: ${envName} is required when staging resolver binaries`,
    );
  }
  if (!isAbsolute(configured) || resolve(configured) !== configured) {
    throw new Error(`package ${packageName}: ${envName} must be a normalized absolute path`);
  }
  const linkStat = lstatSync(configured);
  if (!linkStat.isDirectory() || linkStat.isSymbolicLink()) {
    throw new Error(
      `package ${packageName}: ${envName} must name a real directory, not a link`,
    );
  }
  return configured;
}

function stageResolverOutputs(config, stageDir) {
  const stageRoot = resolve(repoRoot, stageDir);
  requireFreshDirectory(stageRoot, "resolver binary staging directory");

  const packageNames = new Set();
  const stagedPaths = new Set();
  for (const pkg of config.packages) {
    const packageName = requireString(pkg, "name", "package");
    if (packageNames.has(packageName)) {
      throw new Error(`duplicate rootfs package: ${packageName}`);
    }
    packageNames.add(packageName);
    if (!Array.isArray(pkg.outputs) || pkg.outputs.length === 0) {
      throw new Error(`package ${packageName}: at least one output is required`);
    }

    const dependencyRoot = requireResolverDependencyRoot(packageName);
    const realDependencyRoot = realpathSync(dependencyRoot);
    for (const output of pkg.outputs) {
      const binaryRel = requireBinaryPath(output, `package ${packageName} output`);
      const sourceArtifact = portableArtifactPath(
        output.source_artifact ?? binaryRel.split("/").at(-1),
        `package ${packageName} output ${binaryRel}: source_artifact`,
      );
      const sourcePath = resolveWithin(dependencyRoot, sourceArtifact);
      const sourceStat = lstatSync(sourcePath);
      if (!sourceStat.isFile() || sourceStat.isSymbolicLink()) {
        throw new Error(
          `package ${packageName}: resolver artifact must be a regular file, not a link: ` +
            `${sourceArtifact}`,
        );
      }
      const realSourcePath = realpathSync(sourcePath);
      resolveWithin(realDependencyRoot, relative(realDependencyRoot, realSourcePath));

      if (stagedPaths.has(binaryRel)) {
        throw new Error(`duplicate staged rootfs binary path: ${binaryRel}`);
      }
      stagedPaths.add(binaryRel);
      const destination = resolveWithin(stageRoot, binaryRel);
      mkdirSync(dirname(destination), { recursive: true });
      copyFileSync(sourcePath, destination, constants.COPYFILE_EXCL);
    }
  }
  return stageRoot;
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function resolveFromSelectedTree(binaryRel, binariesDir) {
  const selectedRoot = resolve(repoRoot, binariesDir);
  const selected = resolveWithin(selectedRoot, binaryRel);
  if (requireRegularFileIfPresent(selected, binaryRel, "selected artifact tree")) return selected;
  throw new Error(
    `binary not found for rootfs package output: ${binaryRel}\n` +
      `  checked selected artifact tree: ${selected}\n` +
      `  Resolve the package into ${selectedRoot} before generating the manifest.`,
  );
}

/**
 * Ask the repository's binary resolver for every output at once.
 *
 * WHY THE RESOLVER, AND NOT A LOOKUP OF OUR OWN. The image records a digest
 * and size for each lazy output, and the host serves that output later by
 * asking the resolver (`tryResolveBinary` in the Node kernel worker's lazy
 * fetcher; the `@binaries/` Vite plugin in the browser). The recorded digest is
 * only correct if it describes the bytes the host will serve, so both answers
 * must come from ONE resolution process. This generator used to keep its own
 * (`local-binaries/<rel>`, then `binaries/<rel>`), while the resolver searches
 * the local-build tier (`local-binaries/source-only-v1`) first. The two
 * disagreed silently: a leftover `local-binaries/programs/wasm32/dash.wasm`
 * symlink from an old build made the image record a 640013-byte dash while the
 * host served the freshly built 506394-byte one, so every `/bin/sh` read
 * failed its digest with EIO. Even with no leftover, `binaries/` held a second
 * build of each package that lacked the local build's trailing custom
 * sections, so the image recorded a prefix of the served file.
 *
 * One call for all outputs: the resolver checks the program-package
 * projection's freshness once per call, not once per output.
 */
function resolveThroughResolver(binaryRels) {
  if (binaryRels.length === 0) return new Map();
  const result = spawnSync(
    "bash",
    [resolve(repoRoot, "scripts/resolve-binary.sh"), ...binaryRels],
    { cwd: repoRoot, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
  );
  if (result.error) throw result.error;
  if (result.status !== 0) {
    // The tail only: the resolver's wrapper may first rebuild its checker
    // (cargo output), and the resolver's own explanation comes last.
    const explanation = result.stderr.trim().split("\n").slice(-30).join("\n");
    throw new Error(
      `the binary resolver could not resolve every rootfs package output ` +
        `(exit ${result.status}):\n${explanation}\n` +
        `  Build the packages locally (./run.sh setup) before building the rootfs.`,
    );
  }
  const paths = result.stdout.split("\n").filter((line) => line.length > 0);
  if (paths.length !== binaryRels.length) {
    throw new Error(
      `the binary resolver answered ${paths.length} path(s) for ${binaryRels.length} output(s)`,
    );
  }
  const resolved = new Map();
  for (const [index, binaryRel] of binaryRels.entries()) {
    const path = paths[index];
    if (!isAbsolute(path)) {
      throw new Error(`the binary resolver answered a relative path for ${binaryRel}: ${path}`);
    }
    if (!requireRegularFileIfPresent(path, binaryRel, "resolved artifact")) {
      throw new Error(`the binary resolver answered a missing file for ${binaryRel}: ${path}`);
    }
    resolved.set(binaryRel, path);
  }
  return resolved;
}

function requireRegularFileIfPresent(path, binaryRel, treeName) {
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
    throw new Error(
      `binary in ${treeName} is not a usable regular file${detail}: ${binaryRel}\n  path: ${path}`,
    );
  }
  if (!targetStat.isFile()) {
    const kind = linkStat.isSymbolicLink() ? "symlink target" : "filesystem node";
    throw new Error(
      `binary in ${treeName} is not a regular file (${kind}): ${binaryRel}\n  path: ${path}`,
    );
  }
  return true;
}

function encodeBinaryUrlPath(binaryRel) {
  return binaryRel
    .split("/")
    .map((segment) => encodeURIComponent(segment))
    .join("/");
}

function manifestToken(value, context) {
  if (/\s/.test(value)) throw new Error(`${context} contains whitespace: ${value}`);
  return value;
}

function outputSelector(output, context) {
  const explicit = output.output;
  if (explicit !== undefined) return stableId(explicit, `${context}: output`);
  const binary = requireBinaryPath(output, context);
  const name = binary.split("/").at(-1);
  const dot = name.lastIndexOf(".");
  return stableId(dot > 0 ? name.slice(0, dot) : name, `${context}: derived output`);
}

function resolvedPackageInputId(packageName, selector) {
  const parts = [packageName, "output", selector];
  const stem = ["package", ...parts].join("-");
  if (Buffer.byteLength(stem) <= 128) return stem;
  const identity = canonicalJson({ kind: "package-output", parts });
  const suffix = createHash("sha256").update(identity).digest("hex").slice(0, 16);
  const prefix = stem.slice(0, 128 - suffix.length - 1).replace(/[-._]+$/, "");
  return `${prefix}-${suffix}`;
}

function readResolvedOutputMap(path) {
  const absolute = resolve(path);
  if (!isAbsolute(path) || absolute !== path) {
    throw new Error("resolved output map must be a normalized absolute path");
  }
  const metadata = lstatSync(absolute);
  if (!metadata.isFile() || metadata.isSymbolicLink()) {
    throw new Error("resolved output map must be a regular nonsymlink file");
  }
  if (metadata.size > 4 * 1024 * 1024) {
    throw new Error("resolved output map exceeds 4 MiB");
  }
  const text = readFileSync(absolute, "utf8");
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    throw new Error(`resolved output map is invalid JSON: ${error.message}`);
  }
  if (canonicalJson(parsed) !== text) {
    throw new Error("resolved output map is not canonical JSON");
  }
  exactKeys(parsed, ["kind", "outputs", "schema"], "resolved output map");
  if (
    parsed.schema !== 1 ||
    parsed.kind !== "kandelo-rootfs-resolved-package-outputs" ||
    !Array.isArray(parsed.outputs) ||
    parsed.outputs.length > 4096
  ) {
    throw new Error("resolved output map protocol is unsupported");
  }
  const result = new Map();
  let previous = "";
  for (const [index, raw] of parsed.outputs.entries()) {
    if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
      throw new Error(`resolved package output ${index} must be an object`);
    }
    const materialization = raw.materialization;
    const expectedKeys = materialization === "embedded"
      ? ["bytes", "id", "materialization", "path", "sha256"]
      : materialization === "lazy-reference"
      ? ["bytes", "id", "materialization", "reference", "sha256"]
      : [];
    if (expectedKeys.length === 0) {
      throw new Error(`resolved package output ${index} has unsupported materialization`);
    }
    exactKeys(raw, expectedKeys, `resolved package output ${index}`);
    const id = stableId(raw.id, `resolved package output ${index} id`);
    if (id <= previous || result.has(id)) {
      throw new Error("resolved package outputs must be sorted by unique ID");
    }
    previous = id;
    const sha256 = lowercaseSha256(raw.sha256, `resolved package output ${id}`);
    if (!Number.isSafeInteger(raw.bytes) || raw.bytes <= 0) {
      throw new Error(`resolved package output ${id} bytes must be a positive safe integer`);
    }
    if (materialization === "lazy-reference") {
      if (
        typeof raw.reference !== "string" ||
        !raw.reference.startsWith("https://") ||
        /\s/.test(raw.reference) ||
        (!raw.reference.includes(`sha256:${sha256}`) &&
          !raw.reference.includes(`sha256=${sha256}`))
      ) {
        throw new Error(`resolved package output ${id} lazy reference is not immutable HTTPS`);
      }
    } else {
      if (
        typeof raw.path !== "string" ||
        !isAbsolute(raw.path) ||
        resolve(raw.path) !== raw.path ||
        /\s/.test(raw.path)
      ) {
        throw new Error(`resolved package output ${id} embedded path is not usable`);
      }
      const inputMetadata = lstatSync(raw.path);
      if (!inputMetadata.isFile() || inputMetadata.isSymbolicLink()) {
        throw new Error(`resolved package output ${id} is not a regular nonsymlink file`);
      }
      const contents = readFileSync(raw.path);
      if (
        contents.byteLength !== raw.bytes ||
        createHash("sha256").update(contents).digest("hex") !== sha256
      ) {
        throw new Error(`resolved package output ${id} bytes do not match identity`);
      }
    }
    result.set(id, Object.freeze({ ...raw }));
  }
  return result;
}

function exactKeys(value, expected, context) {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${context} must be an object`);
  }
  const actual = Object.keys(value).sort();
  const sortedExpected = [...expected].sort();
  if (
    actual.length !== sortedExpected.length ||
    actual.some((key, index) => key !== sortedExpected[index])
  ) {
    throw new Error(`${context} has unknown or missing fields`);
  }
}

function stableId(value, context) {
  if (
    typeof value !== "string" ||
    !/^[a-z0-9][a-z0-9._-]{0,127}$/.test(value)
  ) {
    throw new Error(`${context} is not a stable identifier`);
  }
  return value;
}

function lowercaseSha256(value, context) {
  if (typeof value !== "string" || !/^[0-9a-f]{64}$/.test(value)) {
    throw new Error(`${context} SHA-256 is invalid`);
  }
  return value;
}

function canonicalJson(value) {
  return `${JSON.stringify(sortJson(value))}\n`;
}

function sortJson(value) {
  if (Array.isArray(value)) return value.map(sortJson);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value)
      .sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0)
      .map(([key, child]) => [key, sortJson(child)]),
  );
}

async function generateManifest(config, binariesDir, defaultInstall, resolvedOutputs, originalInputs) {
  const lines = [
    "# Generated by scripts/generate-rootfs-package-manifest.mjs; do not edit.",
    "",
  ];
  const installed = [];
  let originalFilesystem;
  let registerOriginal;
  let resolveOriginal;
  const selectedProjection = binariesDir && existsSync(resolve(repoRoot, binariesDir, ".kandelo/source-only-program-projection-v1.json"));
  async function registerOriginalForOutput(packageName, binaryRel, source, contents, path) {
    const hasReferenceMarker = contents.includes(Buffer.from("kandelo.original-program"));
    if (!originalInputs && !selectedProjection && !(binariesDir === undefined && resolvedOutputs === undefined) && !hasReferenceMarker) return;
    if (!originalFilesystem) {
      if (originalInputs) process.env.WASM_POSIX_DEP_ORIGINAL_INPUTS = resolve(originalInputs);
      else if (selectedProjection) {
        process.env.WASM_POSIX_RESOLUTION_POLICY = "source-only-v1";
        process.env.WASM_POSIX_SOURCE_ONLY_BINARY_ROOT = resolve(repoRoot, binariesDir);
      }
      const { register } = await import("tsx/esm/api");
      const loader = register({ namespace: "kandelo-rootfs-originals" });
      try {
        const { KandeloImageFs } = await loader.import("../images/vfs/lib/kandelo-image-fs.ts", import.meta.url);
        const { registerProgramOriginal, resolveProgramOriginalForImage } = await loader.import("../images/vfs/scripts/program-originals.ts", import.meta.url);
        originalFilesystem = KandeloImageFs.create();
        registerOriginal = registerProgramOriginal;
        resolveOriginal = resolveProgramOriginalForImage;
      } finally { await loader.unregister(); }
    }
    const original = resolveOriginal(binaryRel, packageName, source, contents);
    if (original === null && !binaryRel.endsWith(".wasm") && !hasReferenceMarker) return;
    registerOriginal(originalFilesystem, { resolverPath: binaryRel, dependency: packageName,
      executablePath: source, program: contents, vfsPath: path, resolveOriginal: () => original });
  }
  // Without an explicit input (a selected tree or a resolved-output map, the
  // package system's sealed modes), every output comes from the resolver --
  // the same one the hosts serve lazy outputs from. See
  // `resolveThroughResolver`.
  const resolverPaths = binariesDir === undefined && resolvedOutputs === undefined
    ? resolveThroughResolver(
      config.packages.flatMap((pkg) =>
        Array.isArray(pkg.outputs)
          ? pkg.outputs.map((output) =>
            requireBinaryPath(output, `package ${pkg.name} output`)
          )
          : []
      ),
    )
    : undefined;

  for (const pkg of config.packages) {
    const packageName = requireString(pkg, "name", "package");
    const packageInstall =
      pkg.install ?? defaultInstall ?? config.default_install ?? "lazy";
    if (!Array.isArray(pkg.outputs) || pkg.outputs.length === 0) {
      throw new Error(`package ${packageName}: at least one output is required`);
    }

    lines.push(`# ${packageName}`);
    for (const output of pkg.outputs) {
      const binaryRel = requireBinaryPath(output, `package ${packageName} output`);
      const path = requireString(output, "path", `package ${packageName} output ${binaryRel}`);
      const install = output.install ?? packageInstall;
      const mode = modeString(output.mode);
      const uid = output.uid ?? 0;
      const gid = output.gid ?? 0;
      const context = `package ${packageName} output ${binaryRel}`;
      const inputId = resolvedOutputs
        ? resolvedPackageInputId(
            stableId(packageName, "package name"),
            outputSelector(output, context),
          )
        : undefined;
      const resolved = inputId === undefined ? undefined : resolvedOutputs.get(inputId);
      if (inputId !== undefined && !resolved) {
        throw new Error(`rootfs package output ${inputId} is not resolved`);
      }
      if (resolved) resolvedOutputs.delete(inputId);
      const resolvedBinary = resolved
        ? undefined
        : resolverPaths?.get(binaryRel) ?? resolveFromSelectedTree(binaryRel, binariesDir);
      const source = resolved?.materialization === "embedded" ? resolved.path : resolvedBinary;
      const contents = source === undefined ? undefined : readFileSync(source);
      if (contents !== undefined) await registerOriginalForOutput(packageName, binaryRel, source, contents, path);
      else if (originalInputs) throw new Error("Original-aware rootfs generation requires local prepared bytes");

      if (resolved?.materialization === "lazy-reference") {
        if (install !== "lazy") {
          throw new Error(`rootfs package output ${inputId} must be embedded`);
        }
        // `resolved.sha256` is validated above and is the identity the lazy
        // reference itself embeds, so this records a fact the manifest already
        // depended on rather than computing a new one.
        lines.push(
          `${path} f ${mode} ${uid} ${gid} lazy_url=${manifestToken(resolved.reference, "lazy_url")} lazy_size=${resolved.bytes} lazy_sha256=${resolved.sha256}`,
        );
      } else if (resolved?.materialization === "embedded") {
        lines.push(
          `${path} f ${mode} ${uid} ${gid} src=${manifestToken(resolved.path, "src")}`,
        );
      } else if (install === "lazy") {
        const lazyUrl =
          output.lazy_url ?? `${config.lazy_url_prefix ?? ""}${encodeBinaryUrlPath(binaryRel)}`;
        // Hashed from the artifact this line already opened to measure. Until
        // now these files were fetched with LENGTH as their only check, and
        // several ship mode 4755 — so bytes of the same length from a
        // substituting host, a poisoned cache or a network position executed as
        // root inside the guest.
        //
        // The digest is only correct if this file is the file the host later
        // SERVES. In the default mode that holds because this file IS the
        // resolver's answer, and the hosts ask the same resolver
        // (`resolveThroughResolver` says why that had to be one process). In
        // the sealed package modes the file is the package system's own
        // dependency output, copied byte-for-byte (`stageResolverOutputs`),
        // which is what the local build also projects into the resolver's
        // first tier. If the two ever diverge, every lazy binary fails its
        // digest at first use: loud, which is the right failure.
        lines.push(
          `${path} f ${mode} ${uid} ${gid} lazy_url=${manifestToken(lazyUrl, "lazy_url")} lazy_size=${contents.byteLength} lazy_sha256=${sha256Hex(contents)}`,
        );
      } else if (install === "eager") {
        // Relative when the resolver answered inside the checkout (the
        // readable, historical spelling); absolute otherwise, e.g. a package
        // generation the resolver pinned outside it. mkrootfs resolves `src=`
        // against the repo root, which leaves an absolute path as it is.
        const fromRoot = relative(repoRoot, resolvedBinary);
        const src = fromRoot.startsWith("..") || isAbsolute(fromRoot)
          ? resolvedBinary
          : fromRoot;
        // The digest line is for the rootfs build's input stamp, which hashes
        // this fragment: `src=` names a PATH, and the local build rewrites the
        // file at a path in place, so a path alone would let a rebuilt binary
        // keep a stale image looking current. mkrootfs ignores comments.
        lines.push(`# ${path} sha256=${sha256Hex(contents)}`);
        lines.push(`${path} f ${mode} ${uid} ${gid} src=${manifestToken(src, "src")}`);
      } else {
        throw new Error(`package ${packageName} output ${binaryRel}: unsupported install=${install}`);
      }

      installed.push(path);
      for (const alias of asArray(output.aliases, `package ${packageName} output ${binaryRel} aliases`)) {
        lines.push(`${alias} l 0777 ${uid} ${gid} target=${path}`);
        installed.push(alias);
      }
    }
    lines.push("");
  }

  if (originalFilesystem) {
    lines.push("# Retained original programs");
    for (const original of originalFilesystem.lazyEntries().files) {
      const mode = modeString(originalFilesystem.lstat(original.path).mode & 0o7777);
      const digest = Buffer.from(original.digest).toString("hex");
      lines.push(`${original.path} f ${mode} 0 0 lazy_url=${manifestToken(original.uri, "original lazy_url")} lazy_size=${original.size} lazy_sha256=${digest}`);
      installed.push(original.path);
    }
    lines.push("");
  }

  if (resolvedOutputs?.size) {
    throw new Error(
      `unconsumed resolved package output(s): ${[...resolvedOutputs.keys()].join(", ")}`,
    );
  }

  return { manifest: lines.join("\n"), installed };
}

try {
  const args = parseArgs(process.argv.slice(2));
  if (args === "help") {
    process.stdout.write(usage());
    process.exit(0);
  }

  const packagesPath = resolve(repoRoot, args.packages);
  const config = readPackageFragment(packagesPath);
  if (args.printPackages) {
    for (const pkg of config.packages) console.log(pkg.name);
    process.exit(0);
  }
  const outPath = resolve(repoRoot, args.out);
  const binariesDir = args.stageResolverBinaries
    ? stageResolverOutputs(config, args.stageResolverBinaries)
    : args.binariesDir;
  const resolvedOutputs = args.resolvedOutputMap
    ? readResolvedOutputMap(args.resolvedOutputMap)
    : undefined;
  const { manifest, installed } = await generateManifest(
    config,
    binariesDir,
    args.defaultInstall,
    resolvedOutputs,
    args.originalInputs ?? process.env.WASM_POSIX_DEP_ORIGINAL_INPUTS,
  );

  mkdirSync(dirname(outPath), { recursive: true });
  writeFileSync(outPath, manifest);
  process.stdout.write(
    `generated ${relative(repoRoot, outPath)} with ${installed.length} VFS path(s)\n`,
  );
  for (const path of installed) process.stdout.write(`  ${path}\n`);
} catch (e) {
  const msg = e instanceof Error ? e.message : String(e);
  process.stderr.write(`generate-rootfs-package-manifest: ${msg}\n`);
  process.exit(1);
}
