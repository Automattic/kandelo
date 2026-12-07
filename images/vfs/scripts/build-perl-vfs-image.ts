/**
 * Build a pre-built VFS image containing Perl 5.40.3 stdlib for the
 * browser demo.
 *
 * Produces: apps/browser-demos/public/perl.kandelo-disk, or the path given as
 * the first argument (a resolver build passes one under its work root).
 *
 * Usage: npx tsx images/vfs/scripts/build-perl-vfs-image.ts [output]
 */
import { readFileSync, readdirSync, lstatSync, statSync, existsSync } from "node:fs";
import { join, resolve } from "node:path";
import { registerManifestLazyFile } from "../../../tools/mkrootfs/src/lazy-file.ts";
import { loadManifestFiles } from "../../../tools/mkrootfs/src/manifest-files.ts";
import { validateManifestEntries } from "../../../tools/mkrootfs/src/validate.ts";
import { fileURLToPath, pathToFileURL } from "node:url";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import {
  writeVfsBinary,
  ensureDir,
  exactVfsImageMetadata,
  saveImage,
  type ExactVfsImageAbi,
} from "./vfs-image-helpers";
import { ensureSourceExtract } from "./source-extract-helper";

const SCRIPT_DIR = new URL(".", import.meta.url).pathname;
const REPO_ROOT = join(SCRIPT_DIR, "..", "..", "..");
// Prefer the local Perl source-build tree if present; otherwise download
// + extract the upstream tarball. The directory layout matches:
// `bash packages/registry/perl/build-perl.sh` extracts into perl-src/.
const LEGACY_SRC = join(REPO_ROOT, "packages", "registry", "perl", "perl-src");
const OUT_FILE = join(REPO_ROOT, "apps", "browser-demos", "public", "perl.kandelo-disk");

// Directories to exclude entirely
const EXCLUDE_DIRS = new Set([
  "t", "test", "tests", ".git", "blib", "hints", "eg", "demo",
  "benchmark", "benchmarks", "corpus", "xt",
]);

// File patterns to exclude
const EXCLUDE_PATTERNS = [
  /\.t$/,       // test files
  /\.pod$/,     // documentation
  /\.bs$/,      // bootstrap files
  /\.o$/,       // object files
  /\.c$/,       // C source
  /\.h$/,       // C headers
  /\.xs$/,      // XS source
  /Makefile$/,
  /Makefile\.PL$/,
  /MANIFEST$/,
  /META\.json$/,
  /META\.yml$/,
  /Changes$/,
  /ChangeLog$/,
  /README/,
  /LICENSE/,
  /COPYING$/,
  /\.gitignore$/,
];

function shouldInclude(name: string): boolean {
  if (EXCLUDE_PATTERNS.some(p => p.test(name))) return false;
  // Include .pm, .pl, .ph files and Config_* files
  return /\.(pm|pl|ph)$/.test(name) || /^Config_/.test(name);
}

function scanDir(
  privlib: string,
  fileMap: Map<string, Uint8Array>,
  dir: string,
  prefix: string,
): void {
  let entries: string[];
  try {
    entries = readdirSync(dir);
  } catch { return; }

  for (const entry of entries) {
    const fullPath = join(dir, entry);

    // Skip symlinks
    try {
      if (lstatSync(fullPath).isSymbolicLink()) continue;
    } catch { continue; }

    const stat = statSync(fullPath);
    if (stat.isDirectory()) {
      if (EXCLUDE_DIRS.has(entry)) continue;
      scanDir(privlib, fileMap, fullPath, prefix ? `${prefix}/${entry}` : entry);
    } else if (stat.isFile() && shouldInclude(entry)) {
      let data: Buffer | Uint8Array = readFileSync(fullPath);

      // Patch: warnings.pm line 620 does `delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)}`
      // which triggers a "panic: del_backref, svp=0" crash in the wasm32 Perl build.
      // The delete is a space optimization that removes internal constants after use --
      // commenting it out is harmless (those constants just stay in the stash).
      if (entry === "warnings.pm" && !prefix) {
        const text = data.toString("utf8");
        const patched = text.replace(
          "delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)};",
          "# delete @warnings::{qw(NORMAL FATAL MESSAGE LEVEL)}; # patched for wasm32",
        );
        if (patched !== text) {
          data = Buffer.from(patched, "utf8");
          console.log("  Patched warnings.pm (del_backref workaround)");
        }
      }

      const vfsPath = `${privlib}/${prefix ? prefix + "/" : ""}${entry}`;
      fileMap.set(vfsPath, new Uint8Array(data));
    }
  }
}

export interface PerlVfsImageBuildInputs {
  sourceDirectory: string;
  perl?: {
    reference: string;
    sha256: string;
    bytes: number;
  };
  outputPath: string;
  targetAbi?: ExactVfsImageAbi;
}

export async function buildPerlVfsImage(
  inputs: PerlVfsImageBuildInputs,
): Promise<void> {
  // Deduplication map: VFS path -> file data. Later sources override earlier.
  const entries = loadManifestFiles([
    fileURLToPath(new URL("../manifests/perl.kandelo-manifest", import.meta.url)),
  ]);
  validateManifestEntries(entries);
  const program = entries.find(entry => entry.kind === "node" && entry.type === "f");
  if (program?.kind !== "node" || !program.lazyUrl) throw new Error("Perl manifest is missing its program");
  const stdlib = entries.find(entry => entry.id === "stdlib");
  if (stdlib?.kind !== "node" || stdlib.type !== "d") throw new Error("Perl manifest is missing its stdlib directory");
  const privlib = stdlib.path;
  const fileMap = new Map<string, Uint8Array>();
  // 1. Core lib/ directory -- strict.pm, warnings.pm, Config.pm, etc.
  console.log("  Scanning lib/...");
  scanDir(privlib, fileMap, join(inputs.sourceDirectory, "lib"), "");

  // 2. cpan/*/lib/ -- bundled CPAN modules (Carp, Scalar::Util, List::Util, etc.)
  console.log("  Scanning cpan/*/lib/...");
  for (const mod of readdirSync(join(inputs.sourceDirectory, "cpan"))) {
    const libDir = join(inputs.sourceDirectory, "cpan", mod, "lib");
    if (existsSync(libDir)) {
      scanDir(privlib, fileMap, libDir, "");
    }
  }

  // 3. dist/*/lib/ -- core distributions (Cwd, Storable, Data::Dumper, etc.)
  console.log("  Scanning dist/*/lib/...");
  for (const mod of readdirSync(join(inputs.sourceDirectory, "dist"))) {
    const libDir = join(inputs.sourceDirectory, "dist", mod, "lib");
    if (existsSync(libDir)) {
      scanDir(privlib, fileMap, libDir, "");
    }
  }

  // 4. ext/*/lib/ -- core extensions (POSIX, File::Find, Fcntl, etc.)
  console.log("  Scanning ext/*/lib/...");
  for (const mod of readdirSync(join(inputs.sourceDirectory, "ext"))) {
    const libDir = join(inputs.sourceDirectory, "ext", mod, "lib");
    if (existsSync(libDir)) {
      scanDir(privlib, fileMap, libDir, "");
    }
  }

  // Create the image tree with the Rust writer
  const fs = KandeloImageFs.create();
  // The declared capacity the product's publication gate checks the artifact
  // against. The SharedArrayBuffer it used to come from was never anything but
  // the old constructor's first argument.
  fs.setImageCapacity(16 * 1024 * 1024);

  for (const entry of entries) {
    if (entry.kind === "node" && entry.type === "d") {
      fs.mkdirWithOwner(entry.path, entry.mode, entry.uid, entry.gid);
    }
  }

  // Write all deduped files to VFS
  console.log(`Writing ${fileMap.size} files to VFS...`);
  for (const [vfsPath, data] of fileMap) {
    // Ensure parent directories exist
    const parts = vfsPath.split("/").filter(Boolean);
    let current = "";
    for (let i = 0; i < parts.length - 1; i++) {
      current += "/" + parts[i];
      ensureDir(fs, current);
    }
    writeVfsBinary(fs, vfsPath, data, 0o644);
  }

  if (inputs.perl !== undefined) {
    // The exact-input Perl builder already supplies its resolved URI and
    // length. Preserve the reference representation of existing products.
    registerManifestLazyFile(fs, program, { url: inputs.perl.reference, size: inputs.perl.bytes });
  }

  // Save image
  await saveImage(fs, inputs.outputPath, inputs.targetAbi === undefined
    ? {}
    : {
        kernelAbi: inputs.targetAbi.version,
        metadata: exactVfsImageMetadata(
          inputs.targetAbi,
          "images/vfs/scripts/build-perl-vfs-image.ts",
        ),
      });
  console.log(`${fileMap.size} Perl stdlib files total`);
}

async function main(): Promise<void> {
  await buildPerlVfsImage({
    sourceDirectory: ensureSourceExtract("perl", REPO_ROOT, LEGACY_SRC),
    outputPath: process.argv[2] ? resolve(process.argv[2]) : OUT_FILE,
  });
}

const invokedPath = process.argv[1]
  ? pathToFileURL(resolve(process.argv[1])).href
  : "";
if (import.meta.url === invokedPath) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
