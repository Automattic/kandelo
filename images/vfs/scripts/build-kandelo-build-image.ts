/**
 * Compose the image package builds boot when they build inside Kandelo.
 *
 *   build-kandelo-build-image.ts <eager-rootfs.kandelo-disk> <kandelo-sdk.zip> <clang-dir> <out.kandelo-disk>
 *
 * The input rootfs must be the canonical rootfs built with every package
 * output installed eagerly (scripts/build-rootfs.sh --default-install eager).
 * The guest toolchain archive (kandelo-sdk.zip) is expanded under /usr, where
 * the shell would otherwise mount it lazily. The LLVM binary tools come from
 * the clang package's outputs (<clang-dir>), at the paths the shell gives
 * them. The MANIFEST fragments declare the guest paths and owner packages
 * for the interpreters, unpacking utilities and build tools. The resolver's
 * WASM_POSIX_DEP_<NAME>_DIR variables locate those packages' outputs.
 *
 * WHY eager rather than lazy: a lazy archive member is cached in the kernel's
 * linear memory when first read, together with the whole archive, and the
 * toolchain is about 195 MB uncompressed. An image-resident file is read from
 * the host on demand instead. Eager also means a recipe that boots this image
 * needs no lazy-asset binding: its only inputs are the kernel and this image.
 *
 * This is a build-time artifact for Node package builds; it is never served
 * to browsers.
 */
import { readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { ABI_VERSION } from "../../../host/src/generated/abi";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { ensureDir, writeVfsBinary } from "../../../host/src/vfs/image-helpers";
import { extractZipEntry, parseZipCentralDirectory } from "../../../host/src/vfs/zip";
import { loadManifestFile } from "../../../tools/mkrootfs/src/manifest-files.ts";
import { validateManifestEntries } from "../../../tools/mkrootfs/src/validate.ts";
import { DEV_TOOL_ARCHIVE_SPECS } from "../lib/init/shell-archive-manifests";
import { DEV_TOOL_BINARY_SPECS, displaceBasePlaceholders, LLVM_BINARY_TOOL_SPECS, shellLazySpecDependency, shellLazySpecDisplaces, type VfsBinarySpec } from "../lib/init/shell-program-manifests";
import { KandeloImageFs } from "../lib/kandelo-image-fs";
import { installManifestNodes } from "./install-manifest-nodes";
import { saveImage } from "./vfs-image-helpers";

/** Where the toolchain archive's entries land, as in the shell image. */
export const GUEST_TOOLCHAIN_PREFIX = "/usr/";

function exists(fs: VfsImageFilesystem, path: string): boolean {
  try {
    fs.lstat(path);
    return true;
  } catch {
    return false;
  }
}

/** Refuse a base image that still defers any file's bytes. */
function requireNothingDeferred(fs: KandeloImageFs): void {
  const { files, archives } = fs.lazyEntries();
  if (files.length > 0 || archives.length > 0) {
    const sample = files.slice(0, 5).map((file) => file.path).join(", ");
    throw new Error(
      `the build image base must be fully eager, but ${files.length} file(s) ` +
        `are still deferred (${sample}). Build it with ` +
        "scripts/build-rootfs.sh --default-install eager.",
    );
  }
}

/** Expand the guest toolchain archive into `fs` under /usr. */
export function installGuestToolchain(fs: KandeloImageFs, sdkZip: Uint8Array): void {
  requireNothingDeferred(fs);
  expandArchiveUnderUsr(fs, sdkZip, "toolchain archive");
}

/**
 * Expand a ZIP rooted at /usr into `fs`, resident. Directories may be shared
 * between archives; a file may not replace one already in the image.
 */
export function expandArchiveUnderUsr(fs: KandeloImageFs, zip: Uint8Array, label: string): void {
  expandArchive(fs, zip, label, GUEST_TOOLCHAIN_PREFIX);
}

function expandArchive(fs: KandeloImageFs, zip: Uint8Array, label: string, prefix: string): void {
  const entries = parseZipCentralDirectory(zip);

  // Directories first, so every member's parent exists before it is written.
  const ordered = [...entries].sort((a, b) =>
    Number(b.isDirectory) - Number(a.isDirectory) || a.fileName.localeCompare(b.fileName)
  );
  for (const entry of ordered) {
    const relative = entry.fileName.replace(/\/$/, "");
    if (relative === "" || relative.split("/").some((part) => part === ".." || part === ".")) {
      throw new Error(`${label} entry escapes ${prefix}: ${entry.fileName}`);
    }
    const path = `${prefix}${relative}`;
    const parent = path.slice(0, path.lastIndexOf("/"));
    for (let at = parent.indexOf("/", 1); at !== -1; at = parent.indexOf("/", at + 1)) {
      ensureDir(fs, parent.slice(0, at));
    }
    ensureDir(fs, parent);

    if (entry.isDirectory) {
      ensureDir(fs, path, entry.mode & 0o7777);
      fs.chmod(path, entry.mode & 0o7777);
      continue;
    }
    // A base file and a toolchain file at one path would leave the image
    // ambiguous about which bytes a tool runs; refuse rather than overwrite.
    if (exists(fs, path)) {
      throw new Error(`${label} would replace ${path}, which the image already provides`);
    }
    const bytes = extractZipEntry(zip, entry);
    if (entry.isSymlink) {
      fs.symlink(new TextDecoder("utf-8", { fatal: true }).decode(bytes), path);
      continue;
    }
    writeVfsBinary(fs, path, bytes, entry.mode & 0o7777);
    fs.chmod(path, entry.mode & 0o7777);
  }
}

/**
 * Write the LLVM binary tools resident, from the clang package's output
 * directory, replacing the rootfs placeholders each one names.
 */
export function installLlvmBinaryTools(fs: KandeloImageFs, clangDir: string): void {
  installBinarySpecs(fs, LLVM_BINARY_TOOL_SPECS, () => clangDir);
}

/** Install the resident source-unpacking tools from their exact package outputs. */
export function installArchiveTools(fs: KandeloImageFs, dependencyDir: (name: string) => string): void {
  const entries = loadManifestFile(fileURLToPath(new URL("../manifests/build-image.kandelo-manifest", import.meta.url)), "archive-tools");
  validateManifestEntries(entries);
  for (const entry of entries) {
    if (entry.kind !== "node" || !entry.package || (entry.type !== "f" && entry.type !== "l")) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned file or symlink`);
    }
    if (exists(fs, entry.path)) {
      throw new Error(`${entry.path} is already in the image; refusing to replace it`);
    }
  }
  installManifestNodes(fs, entries, undefined, (artifact, owner) => join(dependencyDir(owner), artifact));
}

/** The resolver's directory for a declared dependency (WASM_POSIX_DEP_<NAME>_DIR). */
export function dependencyDirFromEnv(name: string): string {
  const variable = `WASM_POSIX_DEP_${name.toUpperCase().replace(/[^A-Z0-9]/g, "_")}_DIR`;
  const dir = process.env[variable];
  if (!dir) throw new Error(`${variable} is required: declare ${name} in the build image's depends_on`);
  return dir;
}

/**
 * Write the GNU build tools resident (images/vfs/manifests/shell/shell.kandelo-manifest):
 * each package's ZIPs expanded under /usr and its programs at their paths.
 */
export function installDevTools(fs: KandeloImageFs, dependencyDir: (name: string) => string): void {
  for (const spec of DEV_TOOL_ARCHIVE_SPECS) {
    const zip = new Uint8Array(readFileSync(join(dependencyDir(spec.dependency), basename(spec.resolverPath))));
    expandArchiveUnderUsr(fs, zip, `${spec.dependency} archive ${basename(spec.resolverPath)}`);
  }
  installBinarySpecs(fs, DEV_TOOL_BINARY_SPECS, dependencyDir);
}

function installBinarySpecs(
  fs: KandeloImageFs,
  specs: readonly VfsBinarySpec[],
  dependencyDir: (name: string) => string,
): void {
  for (const spec of specs) {
    displaceBasePlaceholders(fs, shellLazySpecDisplaces(spec));
    if (exists(fs, spec.vfsPath)) {
      throw new Error(`${spec.vfsPath} is already in the image; refusing to replace it`);
    }
    const bytes = new Uint8Array(
      readFileSync(join(dependencyDir(shellLazySpecDependency(spec)), basename(spec.resolverPath))),
    );
    writeVfsBinary(fs, spec.vfsPath, bytes, 0o755);
    fs.chmod(spec.vfsPath, 0o755);
    for (const alias of spec.symlinks) {
      if (exists(fs, alias)) {
        throw new Error(`${alias} is already in the image; refusing to replace it`);
      }
      fs.symlink(spec.vfsPath, alias);
    }
  }
}

async function main(argv: string[]): Promise<void> {
  if (argv.length !== 4) {
    throw new Error(
      "usage: build-kandelo-build-image.ts <eager-rootfs.kandelo-disk> <kandelo-sdk.zip> <clang-dir> <out.kandelo-disk>",
    );
  }
  const [rootfsPath, sdkZipPath, clangDir, outPath] = argv;
  const epoch = process.env.SOURCE_DATE_EPOCH;
  if (epoch === undefined || !/^[0-9]+$/.test(epoch)) {
    throw new Error("SOURCE_DATE_EPOCH must be set to a non-negative integer");
  }

  const fs = KandeloImageFs.create();
  fs.loadImage(new Uint8Array(readFileSync(rootfsPath)));
  const baseAbi = fs.getImageMetadata()?.kernelAbi;
  if (baseAbi !== ABI_VERSION) {
    throw new Error(`rootfs was built for kernel ABI ${baseAbi}, this tree is ABI ${ABI_VERSION}`);
  }
  requireNothingDeferred(fs);
  const archives = loadManifestFile(fileURLToPath(new URL("../manifests/build-image.kandelo-manifest", import.meta.url)), "archives");
  validateManifestEntries(archives);
  for (const entry of archives) {
    if (entry.kind !== "archive" || !entry.package || entry.fmodePolicy !== "preserve") {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a package-owned eager archive that preserves modes`);
    }
    const source = entry.package === "kandelo-sdk-browser-bundle"
      ? sdkZipPath
      : join(dependencyDirFromEnv(entry.package), basename(entry.url));
    const prefix = entry.base === "/" ? "/" : `${entry.base}/`;
    expandArchive(fs, new Uint8Array(readFileSync(source)), entry.url, prefix);
  }
  installLlvmBinaryTools(fs, clangDir);
  installArchiveTools(fs, dependencyDirFromEnv);
  installDevTools(fs, dependencyDirFromEnv);
  await saveImage(fs, outPath, {
    metadata: {
      version: 1,
      kernelAbi: ABI_VERSION,
      createdBy: "build-kandelo-build-image",
    },
    // No materializeAll: requireNothingDeferred already refused a base with
    // deferred files, so every byte is resident in the tree being saved.
    normalizeTimestampsMs: Number(epoch) * 1000,
  });
}

const invokedPath = process.argv[1] === undefined ? "" : resolve(process.argv[1]);
if (invokedPath === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`build-kandelo-build-image: ${(error as Error).message}\n`);
    process.exit(1);
  });
}
