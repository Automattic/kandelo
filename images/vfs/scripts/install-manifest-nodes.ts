import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { ensureDirRecursive, symlink, writeVfsBinary } from "../../../host/src/vfs/image-helpers";
import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import type { ManifestEntry } from "../../../tools/mkrootfs/src/manifest.ts";
import { validateManifestEntries } from "../../../tools/mkrootfs/src/validate.ts";

const repoRoot = fileURLToPath(new URL("../../..", import.meta.url));

/** Apply a static overlay in MANIFEST order, keeping inherited directories. */
export function installManifestNodes(
  fs: VfsImageFilesystem,
  entries: readonly ManifestEntry[],
  includes: (owner: string) => boolean = () => true,
  resolveArtifact?: (artifact: string, owner: string) => string | Uint8Array,
): void {
  validateManifestEntries([...entries]);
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
