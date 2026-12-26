import type {
  HostFileOffset,
  MountRootAttributes,
  PathconfValue,
  StatResult,
  StatfsResult,
} from "../types";
import type { RealtimeClockBinding } from "./time";
import { STATFS_FLAGS } from "../generated/abi";

/** POSIX statfs(2) flag for filesystems that ignore set-ID mode bits. */
export const ST_NOSUID = STATFS_FLAGS.ST_NOSUID;

export type MountSetIdCapability =
  | { kind: "nosuid" }
  | {
      kind: "trusted-root-product";
      guestWritable: false;
      stableExecutableIdentity: true;
    };

export interface DirEntry {
  name: string;
  type: number;
  /**
   * The entry's file serial number (POSIX `d_ino`): the `st_ino` lstat
   * reports for it. Zero reads as a deleted entry to readers such as bash's
   * glob, which skip it.
   */
  ino: number | bigint;
}

export interface FileSystemBackend {
  /** Materialize deferred path backing before synchronous file I/O. */
  preparePath?(path: string): Promise<boolean>;
  // File handle operations
  open(path: string, flags: number, mode: number): number;
  close(handle: number): number;
  read(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset,
    length: number,
  ): number;
  write(
    handle: number,
    buffer: Uint8Array,
    offset: HostFileOffset,
    length: number,
  ): number;
  /** Write at the end of the file as the host's own `O_APPEND` does. */
  append(handle: number, buffer: Uint8Array, length: number): number;
  fstat(handle: number): StatResult;
  fpathconf(handle: number, name: number): PathconfValue;
  ftruncate(handle: number, length: number): void;
  fsync(handle: number): void;
  /** {@link chmod} for an open handle. */
  fchmod(handle: number, mode: number): boolean;

  // Path operations (paths are mount-relative, already resolved)
  stat(path: string): StatResult;
  lstat(path: string): StatResult;
  /**
   * Optional: `lstat` of each plain name in turn below the directory `path`,
   * each in the directory the name before it named, stopping after a
   * non-directory or at the first failure (`stopped`). A backend offers it
   * when it can do this with less work than one `lstat` per joined path.
   */
  lstatChain?(path: string, names: readonly string[]): LstatChain;
  statfs(path: string): StatfsResult;
  pathconf(path: string, name: number): PathconfValue;
  mkdir(path: string, mode: number): void;
  rmdir(path: string): void;
  unlink(path: string): void;
  rename(oldPath: string, newPath: string): void;
  link(existingPath: string, newPath: string): void;
  symlink(target: string, path: string): void;
  readlink(path: string): string;
  /**
   * A guest gave the entry this mode. Returns whether the native change time
   * is now the time of that change.
   */
  chmod(path: string, mode: number): boolean;
  utimensat(path: string, atimeSec: number, atimeNsec: number, mtimeSec: number, mtimeNsec: number, noFollow?: boolean): void;

  // Directory iteration
  opendir(path: string): number;
  /** A thrown error must leave the next directory entry unconsumed. */
  readdir(handle: number): DirEntry | null;
  closedir(handle: number): void;

}

export type VfsChangeKind = "modify" | "delete";

/**
 * A name in this filesystem changed. `modify` fires when a handle opened for
 * writing closes or a rename gives the name new content; `delete` fires when
 * a name is unlinked or renamed away. Writes through a memory mapping do not
 * pass through a handle and are not reported. Notifications are bounded hints
 * to re-read current state. An overflow reports a watched prefix as modified.
 */
export interface VfsChangeEvent {
  kind: VfsChangeKind;
  path: string;
  t: number;
}

export type VfsChangeListener = (event: VfsChangeEvent) => void;

export interface TimeProvider {
  readonly workerRealtimeClock?: RealtimeClockBinding;
  clockGettime(clockId: number): { sec: number; nsec: number };
}

export interface MountConfig {
  mountPoint: string;
  backend: FileSystemBackend;
  readonly?: boolean;
  /** Ignore set-user-ID and set-group-ID mode bits on this mount. */
  nosuid?: boolean;
  /** The mode and owner guests see on the mounted directory itself. */
  rootAttributes?: MountRootAttributes;
  /** @deprecated Private product authority is not used by the VFS router. */
  setIdCapability?: MountSetIdCapability;
}

/** What [`FileSystemBackend.lstatChain`] found. */
export interface LstatChain {
  stats: StatResult[];
  /** The error looking up the name after the last of `stats` failed with. */
  stopped?: unknown;
}
