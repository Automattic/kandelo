import type { VfsImageFilesystem } from "../lib/vfs-image-filesystem";
/**
 * Build-script helpers for VFS images. Pure memfs operations are re-exported
 * from images/vfs/lib/image-helpers.ts so demo runtime code can share them.
 * The Node-only helpers (host-disk walk, build time) live here.
 */
import {
  readFileSync,
  readdirSync,
  readlinkSync,
  lstatSync,
} from "fs";
import { join, relative } from "path";
import { KANDELO_REFERENCE_EPOCH_SECONDS } from "../../../host/src/generated/abi";

export {
  writeVfsFile,
  writeVfsBinary,
  ensureDirRecursive,
} from "../lib/image-helpers";

import {
  writeVfsBinary,
  ensureDirRecursive,
} from "../lib/image-helpers";

export interface WalkOptions {
  exclude?: (relPath: string) => boolean;
  preserveMode?: boolean;
  preserveSymlinks?: true;
}

/**
 * Walk a host directory and write all files into the VFS under mountPrefix.
 * Any host-read or VFS-write failure aborts the build. Product images must not
 * silently omit an entry; callers that intentionally exclude content must do
 * so through `exclude`.
 *
 * Unexcluded symlinks must be preserved explicitly. Silently omitting a
 * representable entry would produce an incomplete product image.
 * Returns the number of files written.
 */
export function walkAndWrite(
  fs: VfsImageFilesystem,
  rootDir: string,
  mountPrefix: string,
  opts?: WalkOptions,
): number {
  let count = 0;
  ensureDirRecursive(fs, mountPrefix);

  function walk(dir: string) {
    for (const name of readdirSync(dir)) {
      const full = join(dir, name);
      const rel = relative(rootDir, full);
      const mountPath = mountPrefix + "/" + rel;

      const lstat = lstatSync(full);
      if (opts?.exclude?.(rel)) continue;
      if (lstat.isSymbolicLink()) {
        if (!opts?.preserveSymlinks) {
          throw new Error(
            `VFS image source symlink requires preserveSymlinks or an explicit exclude: ${full}`,
          );
        }
        ensureDirRecursive(fs, mountPath.slice(0, mountPath.lastIndexOf("/")) || "/");
        fs.symlink(readlinkSync(full), mountPath);
        count++;
      } else if (lstat.isDirectory()) {
        ensureDirRecursive(fs, mountPath);
        if (opts?.preserveMode) fs.chmod(mountPath, lstat.mode & 0o7777);
        walk(full);
      } else if (lstat.isFile()) {
        const data = readFileSync(full);
        writeVfsBinary(
          fs,
          mountPath,
          new Uint8Array(data),
          opts?.preserveMode ? lstat.mode & 0o7777 : 0o644,
        );
        count++;
      } else {
        throw new Error(`Unsupported VFS image source entry: ${full}`);
      }
    }
  }

  walk(rootDir);
  return count;
}

const MAX_SOURCE_DATE_EPOCH_SECONDS = Math.floor(
  Number.MAX_SAFE_INTEGER / 1000,
);

/**
 * Resolve reproducible build time from SOURCE_DATE_EPOCH.
 *
 * Unset means Kandelo's reference instant, not Unix epoch 0: an image whose
 * files all carry mtime 0 is reproducible but reads as "no timestamp" to the
 * software inside it (PHP's opcache will not cache such a file).
 */
export function sourceDateEpochMilliseconds(
  value: string | undefined,
): number {
  if (value === undefined) return KANDELO_REFERENCE_EPOCH_SECONDS * 1000;
  if (!/^(?:0|[1-9][0-9]*)$/.test(value)) {
    throw new Error(`SOURCE_DATE_EPOCH must be a non-negative whole second: ${value}`);
  }
  const seconds = Number(value);
  if (!Number.isSafeInteger(seconds) || seconds > MAX_SOURCE_DATE_EPOCH_SECONDS) {
    throw new Error(`SOURCE_DATE_EPOCH exceeds the supported timestamp range: ${value}`);
  }
  return seconds * 1000;
}
