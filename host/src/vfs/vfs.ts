export function vfsPathIsWithin(prefix: string, path: string): boolean {
  if (path === prefix) return true;
  const dir = prefix.endsWith("/") ? prefix : `${prefix}/`;
  return path.startsWith(dir);
}

export const MAX_VFS_WATCH_PREFIXES = 16;

/** Validate a watch name without resolving or taking ownership of guest paths. */
export function assertVfsWatchPrefix(prefix: string): void {
  if (!prefix.startsWith("/") || prefix.includes("\0") || prefix.includes("//")
    || (prefix.length > 1 && prefix.endsWith("/"))
    || prefix.split("/").some(part => part === "." || part === "..")
    || new TextEncoder().encode(prefix).length > 4096) {
    throw new TypeError("Filesystem watch needs a canonical absolute guest prefix");
  }
}

/** Ownership, type and size of one path, as `stat`/`lstat` reports them. */
export interface VfsPathStat {
  mode: number;
  size: number;
  uid: number;
  gid: number;
}

/** One directory entry, described without following a final symlink. */
export interface VfsDirEntrySnapshot extends VfsPathStat {
  name: string;
  /** Symlink target, present only when the entry is a symlink. */
  target?: string;
}
