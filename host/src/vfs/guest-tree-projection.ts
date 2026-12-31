/**
 * Project a directory tree out of a guest filesystem into a new native
 * directory, so the tree can be mounted back as a host-backed `extraMounts`
 * entry (`NodeKernelHost` option `seedFromImage`).
 *
 * A host-backed mount presents every existing entry as owned by the mount's
 * `uid`/`gid` and keeps the native permission bits, so the projection keeps
 * exactly what the mount can present again: directories, regular files and
 * symbolic links (targets verbatim), with their permission bits. It refuses
 * anything the mount would present differently: an entry owned by someone
 * else, set-user-ID and set-group-ID bits, devices, FIFOs and sockets.
 *
 * The tree is copied into a staging directory beside the destination and
 * renamed into place only when complete, so the destination either does not
 * exist or holds the whole tree.
 */
import {
  chmodSync, closeSync, mkdirSync, mkdtempSync, openSync, renameSync, rmSync, symlinkSync, writeSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";

import { MAX_VFS_FILE_RANGE_BYTES } from "./file-range";
import type { VfsDirEntrySnapshot } from "./vfs";

const S_IFMT = 0o170000;
const S_IFDIR = 0o040000;
const S_IFREG = 0o100000;
const S_IFLNK = 0o120000;
const S_ISUID = 0o4000;
const S_ISGID = 0o2000;

/** The guest filesystem reads a projection needs (`NodeKernelHost` has both). */
export interface GuestTreeReader {
  readDirFromVfs(path: string): Promise<VfsDirEntrySnapshot[] | null>;
  readFileRangeFromVfs(path: string, offset: number, length: number): Promise<Uint8Array | null>;
}

export interface GuestTreeProjection {
  directories: number;
  files: number;
  symlinks: number;
  bytes: number;
}

/**
 * Copy the guest tree at `guestPath` to `hostPath`, which must not exist yet
 * (its parent must). Every entry, `guestPath` included, must be owned by
 * `owner`, the owner the mount will present.
 */
export async function projectGuestTree(
  reader: GuestTreeReader,
  guestPath: string,
  hostPath: string,
  owner: { uid: number; gid: number },
): Promise<GuestTreeProjection> {
  const rootMode = checkedMode(guestPath, await guestDirectory(reader, guestPath), owner);
  const staging = mkdtempSync(join(dirname(hostPath), `.${basename(hostPath)}.projecting-`));
  const counts: GuestTreeProjection = { directories: 0, files: 0, symlinks: 0, bytes: 0 };
  // Directory modes are applied last, deepest first, so a read-only
  // directory can still be filled.
  const directoryModes: Array<[string, number]> = [[staging, rootMode]];
  try {
    const walk = async (guest: string, native: string): Promise<void> => {
      const entries = await reader.readDirFromVfs(guest);
      if (entries === null) throw new Error(`${guest} disappeared while it was projected`);
      for (const entry of entries) {
        if (entry.name === "." || entry.name === "..") continue;
        const from = guest === "/" ? `/${entry.name}` : `${guest}/${entry.name}`;
        const to = join(native, entry.name);
        const mode = checkedMode(from, entry, owner);
        try {
          switch (entry.mode & S_IFMT) {
            case S_IFDIR:
              mkdirSync(to, 0o700);
              directoryModes.push([to, mode]);
              counts.directories++;
              await walk(from, to);
              break;
            case S_IFLNK:
              symlinkSync(entry.target ?? "", to);
              counts.symlinks++;
              break;
            case S_IFREG:
              await copyFile(reader, from, to, entry.size);
              chmodSync(to, mode);
              counts.files++;
              counts.bytes += entry.size;
              break;
          }
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code === "EEXIST") {
            throw new Error(
              `cannot project ${from}: another entry in ${guest} has the same name on the host; `
              + "the host directory must be on a case-sensitive file system",
            );
          }
          throw error;
        }
      }
    };
    await walk(guestPath, staging);
    for (const [path, mode] of directoryModes.reverse()) chmodSync(path, mode);
    renameSync(staging, hostPath);
  } catch (error) {
    makeRemovable(directoryModes);
    rmSync(staging, { recursive: true, force: true });
    throw error;
  }
  return counts;
}

async function guestDirectory(reader: GuestTreeReader, guestPath: string): Promise<VfsDirEntrySnapshot> {
  if (!guestPath.startsWith("/") || guestPath === "/" || guestPath.endsWith("/")) {
    throw new Error(`cannot project ${JSON.stringify(guestPath)}: name an absolute guest directory other than /`);
  }
  const parent = guestPath.slice(0, guestPath.lastIndexOf("/")) || "/";
  const name = guestPath.slice(guestPath.lastIndexOf("/") + 1);
  const entry = (await reader.readDirFromVfs(parent))?.find((candidate) => candidate.name === name);
  if (entry === undefined || (entry.mode & S_IFMT) !== S_IFDIR) {
    throw new Error(`cannot project ${guestPath}: it is not a directory in the guest image`);
  }
  return entry;
}

/** The native permission bits for `entry`, or why the mount cannot present it. */
function checkedMode(path: string, entry: VfsDirEntrySnapshot, owner: { uid: number; gid: number }): number {
  const type = entry.mode & S_IFMT;
  if (type !== S_IFDIR && type !== S_IFREG && type !== S_IFLNK) {
    throw new Error(`cannot project ${path}: a host-backed mount holds only directories, files and symbolic links`);
  }
  if (entry.uid !== owner.uid || entry.gid !== owner.gid) {
    throw new Error(
      `cannot project ${path}: it is owned by ${entry.uid}:${entry.gid}, `
      + `but the mount presents every entry as owned by ${owner.uid}:${owner.gid}`,
    );
  }
  if (type !== S_IFLNK && (entry.mode & (S_ISUID | S_ISGID)) !== 0) {
    throw new Error(`cannot project ${path}: a host-backed mount does not keep set-user-ID or set-group-ID bits`);
  }
  return entry.mode & 0o1777;
}

async function copyFile(reader: GuestTreeReader, guest: string, native: string, size: number): Promise<void> {
  const fd = openSync(native, "wx", 0o600);
  try {
    let offset = 0;
    while (offset < size) {
      const bytes = await reader.readFileRangeFromVfs(guest, offset, Math.min(MAX_VFS_FILE_RANGE_BYTES, size - offset));
      if (bytes === null || bytes.byteLength === 0) break;
      // A disk that is nearly full takes less than it is given.
      for (let done = 0; done < bytes.byteLength;) done += writeSync(fd, bytes, done);
      offset += bytes.byteLength;
    }
    if (offset !== size) throw new Error(`${guest} changed while it was projected`);
  } finally {
    closeSync(fd);
  }
}

/** Let a failed projection's staging directory be removed. */
function makeRemovable(directoryModes: ReadonlyArray<[string, number]>): void {
  for (const [path] of directoryModes) {
    try { chmodSync(path, 0o700); } catch { /* not created, or already gone */ }
  }
}
