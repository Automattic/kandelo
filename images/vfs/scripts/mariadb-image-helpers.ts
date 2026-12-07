import type { VfsImageFilesystem } from "../../../host/src/vfs/vfs-image-filesystem";
import { installProductManifest, readProductManifest } from "./product-manifest";

export const MARIADB_UID = 101;
export const MARIADB_GID = 101;
export const MARIADB_DATA_MODE = 0o775;
export const MARIADB_DATA_DIRS = readProductManifest("mariadb-writable").flatMap(entry =>
  entry.kind === "node" && entry.type === "d" && entry.uid === MARIADB_UID ? [entry.path] : []);

/**
 * Create the writable filesystem state used by mariadbd after --user=mysql
 * drops the process to uid/gid 101. The group-writable 0775 mode keeps the
 * ownership contract explicit without making database state world-writable;
 * /tmp retains ordinary POSIX sticky-directory semantics.
 */
export function prepareMariadbWritableDirectories(fs: VfsImageFilesystem): void {
  installProductManifest(fs, "mariadb-writable");
}
