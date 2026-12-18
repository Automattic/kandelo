// Static validation over a parsed manifest, run before any FS work or
// archive ingestion: duplicate explicit paths inside the manifest itself
// (two node entries, of any type, that claim the same path) and paths below
// a manifest file or symlink. No deterministic resolution exists for either,
// so the build is refused with a line-numbered error.

import type {
  ManifestArchive,
  ManifestEntry,
  ManifestNode,
} from "./manifest.ts";
import type { ZipEntry } from "../../../host/src/vfs/zip";

export interface ArchiveBundle {
  archive: ManifestArchive;
  zipEntries: ZipEntry[];
}

/**
 * Validate the combined manifest before archives or the VFS are opened.
 * Throws on non-canonical node/base paths and duplicate node paths, citing
 * manifest line numbers in every diagnostic.
 */
export function validateManifestEntries(entries: ManifestEntry[]): void {
  // Filesystem path resolution collapses repeated separators plus "." and
  // ".." components.
  // Reject aliases here rather than letting validation reason about a raw
  // spelling while later writes operate on a different canonical inode.
  for (const entry of entries) {
    if (entry.kind === "node") {
      validateCanonicalAbsoluteVfsPath(
        entry.path,
        `manifest path ${JSON.stringify(entry.path)} (line ${entry.lineNumber})`,
      );
    } else {
      validateCanonicalAbsoluteVfsPath(
        entry.base,
        `archive "${entry.url}" (manifest line ${entry.lineNumber}) base ${JSON.stringify(entry.base)}`,
      );
    }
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

/** An archive that installs only directories is a packaging mistake. */
export function requireArchiveContent(entries: ZipEntry[], context: string): void {
  if (!entries.some(entry => !entry.isDirectory)) {
    throw new Error(`${context} contains no files or symlinks`);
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
