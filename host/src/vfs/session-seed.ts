import { constants, cpSync, lstatSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import type { HostMount } from "./host-directories";

/** A host directory that a boot gets a private copy of. */
export interface NodeSessionSeedTree {
  /** Absolute host path to a directory nothing changes until `init()` resolves. */
  sourcePath: string;
  /** Absolute guest path the copy is mounted at. */
  destinationPath: string;
}

/**
 * Copy each tree into the boot's private session directory. The guest owns
 * the copies; nothing is written back.
 */
export function copySessionSeedTrees(
  seeds: readonly NodeSessionSeedTree[],
  sessionDir: string,
): HostMount[] {
  return seeds.map(({ sourcePath, destinationPath }, index) => {
    if (!isAbsolute(sourcePath) || !lstatSync(sourcePath).isDirectory()) {
      throw new Error(`session seed source must be the absolute path of a directory: ${sourcePath}`);
    }
    const hostPath = join(sessionDir, `seed-${index}`);
    cpSync(sourcePath, hostPath, {
      recursive: true,
      preserveTimestamps: true,
      // A clone where the file system has them. Unlike a hard link, either
      // one is the guest's own file.
      mode: constants.COPYFILE_FICLONE,
      filter: (source) => {
        const entry = lstatSync(source);
        if (entry.isDirectory() || entry.isFile()) return true;
        throw new Error(`session seed source contains a symlink or unsupported special entry: ${source}`);
      },
    });
    return { mountPoint: destinationPath, hostPath, nosuid: true };
  });
}
