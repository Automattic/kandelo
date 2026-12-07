import { ensureDirRecursive } from "../../../../host/src/vfs/image-helpers";
import type { VfsImageFilesystem } from "../../../../host/src/vfs/vfs-image-filesystem";
import { parseManifest } from "../../../../tools/mkrootfs/src/manifest";
import { validateManifestEntries } from "../../../../tools/mkrootfs/src/validate";
import manifest from "../../../../images/vfs/manifests/products/mariadb-writable.kandelo-manifest?raw";

const entries = parseManifest(manifest, "mariadb-writable.kandelo-manifest");
validateManifestEntries(entries);

const directories = entries.map(entry => {
  if (entry.kind !== "node" || entry.type !== "d" || entry.artifact) {
    throw new Error("The MariaDB writable layout must declare directories");
  }
  return entry;
});
const database = directories.find(entry => entry.path === "/var/lib/mysql");
if (!database) throw new Error("The MariaDB writable layout is missing /var/lib/mysql");

export const MARIADB_UID = database.uid;
export const MARIADB_GID = database.gid;
export const MARIADB_DATA_DIRS = directories
  .filter(entry => entry.uid === MARIADB_UID && entry.gid === MARIADB_GID)
  .map(entry => entry.path);

/** Restore writable storage when composing a browser machine from an image. */
export function prepareMariadbWritableDirectories(fs: VfsImageFilesystem): void {
  for (const { path, mode, uid, gid } of directories) {
    ensureDirRecursive(fs, path);
    if (uid || gid) fs.chown(path, uid, gid);
    fs.chmod(path, mode);
  }
}
