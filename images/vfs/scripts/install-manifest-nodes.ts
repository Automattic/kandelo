import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { ensureDirRecursive, symlink, writeVfsBinary } from "../../../host/src/vfs/image-helpers";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import type { ManifestEntry, ManifestNode } from "../lib/manifest-entries.ts";

// WHY TypeScript: installs manifest declarations into an in-process image
// for TypeScript tests: through product-manifest.ts and its fixture helpers,
// the shell's profile scripts (shell-lazy-archives.ts), and tests that lay
// out a filesystem directly. Image builds install declarations with
// `cargo xtask vfs-image build`. Removal condition: those tests build their
// fixtures with the Rust builder.

const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));

/** Apply a static overlay in MANIFEST order, keeping inherited directories. */
export function installManifestNodes(
  fs: VfsImageFilesystem,
  entries: readonly ManifestEntry[],
  includes: (owner: string) => boolean = () => true,
  resolveArtifact?: (artifact: string, owner: string) => string | Uint8Array,
): void {
  validateManifestEntries(entries);
  for (const entry of entries) {
    if (entry.package && !includes(entry.package)) continue;
    if (entry.kind !== "node") {
      throw new Error(`${entry.source} line ${entry.lineNumber}: expected a static node`);
    }
    if (entry.requires && !entry.requires.every(includes)) continue;
    if (entry.materialize) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: static overlay cannot materialize an inherited lazy file`);
    }
    if (entry.archiveMember !== undefined || entry.group !== undefined) {
      throw new Error(`${entry.source} line ${entry.lineNumber}: archive membership and named groups must be resolved before installing static nodes`);
    }
    const { path, uid, gid, mode } = entry;
    if (entry.type === "d") {
      ensureDirRecursive(fs, path);
      if (uid || gid) fs.chown(path, uid, gid);
      if (entry.chmod || mode !== 0o755 || uid || gid) fs.chmod(path, mode);
    } else if (entry.inherit === "required") {
      throw new Error(`inherit=required needs the Rust overlay builder: ${path}`);
    } else if (entry.type === "l") {
      symlink(fs, entry.target!, path);
    } else if (entry.type === "f" && !entry.lazyUrl) {
      const source = entry.src ? resolve(repoRoot, entry.src)
        : entry.artifact && entry.package ? resolveArtifact?.(entry.artifact, entry.package)
          : undefined;
      if (!source) throw new Error(`${entry.source} line ${entry.lineNumber}: eager file needs a resolvable source`);
      writeVfsBinary(fs, path, typeof source === "string" ? readFileSync(source) : source, mode);
      if (uid || gid) fs.chown(path, uid, gid);
      if (uid || gid || (mode & 0o6000)) fs.chmod(path, mode);
    } else {
      throw new Error(`${entry.source} line ${entry.lineNumber}: static overlay entry needs a directory, symlink, or src= file`);
    }
  }
}

/**
 * Refuse aliased, duplicate, or nested-below-a-file node paths before the
 * image is touched, citing manifest lines. Rust has checked every declaration
 * it parsed; this covers the nodes product-manifest.ts adds while expanding a
 * staged tree, which Rust never sees, against each other and the declarations.
 */
function validateManifestEntries(entries: readonly ManifestEntry[]): void {
  // Filesystem path resolution collapses repeated separators plus "." and
  // ".." components. Reject aliases here rather than letting validation
  // reason about a raw spelling while later writes operate on a different
  // canonical inode.
  for (const entry of entries) {
    if (entry.kind !== "node") continue;
    validateCanonicalAbsoluteVfsPath(
      entry.path,
      `manifest path ${JSON.stringify(entry.path)} (line ${entry.lineNumber})`,
    );
  }

  const seen = new Map<string, ManifestNode>();
  for (const e of entries) {
    if (e.kind !== "node") continue;
    const prior = seen.get(e.path);
    if (prior) {
      throw new Error(
        `duplicate manifest path "${e.path}" — declared on ${manifestLocation(prior)} and ${manifestLocation(e)}`,
      );
    }
    seen.set(e.path, e);
  }
  for (const node of seen.values()) {
    for (const ancestor of ancestorPaths(node.path)) {
      if (ancestor === node.path) continue;
      const parent = seen.get(ancestor);
      if (parent && parent.type !== "d") {
        throw new Error(
          `manifest path "${node.path}" (${manifestLocation(node)}) descends through ` +
          `manifest ${nodeTypeName(parent)} "${ancestor}" (${manifestLocation(parent)})`,
        );
      }
    }
  }
}

function nodeTypeName(node: ManifestNode): string {
  switch (node.type) {
    case "d": return "directory";
    case "f": return "file";
    case "l": return "symlink";
  }
}

function ancestorPaths(path: string): string[] {
  const parts = path.split("/").filter(Boolean);
  const ancestors = ["/"];
  let current = "";
  for (let i = 0; i < parts.length - 1; i++) {
    current += `/${parts[i]}`;
    ancestors.push(current);
  }
  return ancestors;
}

function validateCanonicalAbsoluteVfsPath(
  path: string,
  context: string,
): void {
  let valid = path.startsWith("/") && !path.includes("\0") && !path.includes("\\");
  if (valid && path !== "/") {
    const segments = path.slice(1).split("/");
    valid = segments.every(
      (segment) => segment !== "" && segment !== "." && segment !== "..",
    );
  }
  if (!valid) {
    throw new Error(`${context} is not a canonical absolute POSIX path`);
  }
}

function manifestLocation(entry: ManifestEntry): string {
  return entry.source ? `${entry.source} line ${entry.lineNumber}` : `line ${entry.lineNumber}`;
}
