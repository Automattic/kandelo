/**
 * HostFileSystem — a Node.js passthrough FileSystemBackend.
 *
 * All paths are sandboxed under `rootPath`; any attempt to escape
 * via `../` or symlinks resolving outside the root is rejected.
 */

import * as fs from "node:fs";
import * as nodePath from "node:path";
import type {
  HostFileOffset,
  PathconfValue,
  StatResult,
  StatfsResult,
} from "../types";
import { hostFilePositionForNodeRead, hostFilePositionToSafeNumber } from "../file-offset";
import {
  descriptorAccess,
  NativeMetadataOverlay,
  nativeEntryInode,
  pathAccess,
  stampNativeStatusChange,
  type NativeStatusAccess,
} from "../platform/native-metadata";
import { backendPathconf } from "../pathconf";
import {
  DIRENT_TYPES,
  OPEN_FLAGS,
} from "../generated/abi";
import { NodeTimeProvider } from "./time";
import {
  ST_NOSUID,
  type FileSystemBackend,
  type DirEntry,
  type LstatChain,
  type MountConfig,
} from "./types";
import { VirtualPlatformIO } from "./vfs";
import { DEFAULT_STATFS_BLOCK_SIZE, DEFAULT_STATFS_NAMELEN } from "../statfs";

/**
 * The native mode of a file the guest creates. The guest's own mode lives in
 * the metadata overlay, and the host must be able to open the file again.
 */
const NATIVE_FILE_MODE = 0o600;
/** Directories one mount remembers having walked; reaching it starts afresh. */
const WALKED_DIRECTORY_LIMIT = 4096;

interface HostFileSystemOptions {
  uid?: number;
  gid?: number;
  /**
   * Native files also keep the guest's permission bits, because the native
   * directory outlives this mount: the CI image's /usr/local becomes the
   * next image layer.
   */
  nativePermissions?: boolean;
}

/**
 * Append names to a canonical directory: one name, or a walked key of
 * names joined by `/`, none empty, `.` or `..`. `path.join` would give the
 * same path after normalizing it again, which costs more per component
 * than the lookup's own bookkeeping.
 */
function joinNative(directory: string, names: string): string {
  return directory.endsWith(nodePath.sep) ? directory + names : directory + nodePath.sep + names;
}

/**
 * Translate Linux/POSIX open flags (as used by musl libc) to the
 * platform-native flag values that Node.js `fs.openSync` expects.
 * The numeric values differ between Linux and macOS/BSD.
 */
export function translateOpenFlags(linuxFlags: number): number {
  let native = 0;

  // Access mode (bottom 2 bits)
  if (linuxFlags & OPEN_FLAGS.O_RDWR) native |= fs.constants.O_RDWR;
  else if (linuxFlags & OPEN_FLAGS.O_WRONLY) native |= fs.constants.O_WRONLY;
  // else O_RDONLY = 0

  if (linuxFlags & OPEN_FLAGS.O_CREAT) native |= fs.constants.O_CREAT;
  if (linuxFlags & OPEN_FLAGS.O_EXCL) native |= fs.constants.O_EXCL;
  if (linuxFlags & OPEN_FLAGS.O_TRUNC) native |= fs.constants.O_TRUNC;
  if (linuxFlags & OPEN_FLAGS.O_APPEND) native |= fs.constants.O_APPEND;
  if (linuxFlags & OPEN_FLAGS.O_NONBLOCK) native |= fs.constants.O_NONBLOCK;
  if (linuxFlags & OPEN_FLAGS.O_DIRECTORY && fs.constants.O_DIRECTORY)
    native |= fs.constants.O_DIRECTORY;
  if (linuxFlags & OPEN_FLAGS.O_NOFOLLOW && fs.constants.O_NOFOLLOW)
    native |= fs.constants.O_NOFOLLOW;
  if (linuxFlags & OPEN_FLAGS.O_NOCTTY && fs.constants.O_NOCTTY)
    native |= fs.constants.O_NOCTTY;
  // O_LARGEFILE and O_CLOEXEC have no Node.js equivalent; ignored.

  return native;
}

function asSafeInteger(value: number | bigint | undefined): number {
  if (typeof value === "bigint") {
    if (value <= 0n) return 0;
    const max = BigInt(Number.MAX_SAFE_INTEGER);
    return Number(value > max ? max : value);
  }
  if (value === undefined || !Number.isFinite(value) || value <= 0) return 0;
  return Math.min(Math.floor(value), Number.MAX_SAFE_INTEGER);
}

function nativeStatfs(path: string): StatfsResult {
  const statfs = fs.statfsSync(path, { bigint: false });
  const bsize = asSafeInteger(statfs.bsize) || DEFAULT_STATFS_BLOCK_SIZE;
  return {
    type: statfs.type >>> 0,
    bsize,
    blocks: asSafeInteger(statfs.blocks),
    bfree: asSafeInteger(statfs.bfree),
    bavail: asSafeInteger(statfs.bavail),
    files: asSafeInteger(statfs.files),
    ffree: asSafeInteger(statfs.ffree),
    fsid: 0,
    namelen: DEFAULT_STATFS_NAMELEN,
    frsize: bsize,
    flags: ST_NOSUID,
  };
}

export class HostFileSystem implements FileSystemBackend {
  private rootPath: string;
  private guestMountPoint: string;
  /**
   * For each file open for writing, a second descriptor that appends, or the
   * path to open one from.
   */
  private readonly appenders = new Map<number, { fd: number } | { path: string }>();
  private dirHandles = new Map<number, fs.Dir>();
  private nextDirHandle = 1;
  private metadata: NativeMetadataOverlay;
  private readonly nativePermissions: boolean;
  /**
   * Directories `safePath` has walked, by mount-relative path, with the
   * identity each had. A path is recorded only when every component of it
   * is a directory and none is `..` or a symlink, so the native directory is
   * `rootPath` joined with that same path.
   */
  private readonly walkedDirectories = new Map<string, { dev: bigint; ino: bigint }>();

  constructor(
    rootPath: string,
    guestMountPoint = "/",
    options: HostFileSystemOptions = {},
  ) {
    const resolvedRoot = nodePath.resolve(rootPath);
    this.rootPath = fs.existsSync(resolvedRoot)
      ? fs.realpathSync(resolvedRoot)
      : resolvedRoot;
    this.guestMountPoint = this.normalizeGuestMountPoint(guestMountPoint);
    this.metadata = new NativeMetadataOverlay(
      options.uid ?? 0,
      options.gid ?? 0,
    );
    this.nativePermissions = options.nativePermissions === true;
  }

  /**
   * Record a guest chmod, and with `nativePermissions` write it natively too.
   *
   * WHY: guest permission bits normally live only in the metadata overlay, so
   * a host mount never changes native modes, and a file the guest creates is
   * owner-only natively. When the native directory is what the guest leaves
   * behind, that loses every mode the guest set once the kernel exits. The
   * owner keeps read and write, and search on directories, so the host can
   * still open what the guest made; set-id and sticky bits stay guest-only.
   */
  private chmodEntry(
    s: fs.BigIntStats,
    mode: number,
    native: NativeStatusAccess,
    created = false,
  ): void {
    if (this.nativePermissions) {
      const directory =
        (Number(s.mode) & fs.constants.S_IFMT) === fs.constants.S_IFDIR;
      native.chmod((mode & 0o777) | (directory ? 0o700 : 0o600));
      this.metadata.chmod(s, mode, native.stat());
      return;
    }
    // A new entry's native ctime is its creation time, the change time of the
    // mode it was created with.
    this.metadata.chmod(s, mode, created ? s : stampNativeStatusChange(s, native));
  }

  /** Flush the host directory that stores persistence files on Linux or macOS. */
  flushRootDirectory(): void {
    const handle = fs.openSync(this.rootPath, fs.constants.O_RDONLY | fs.constants.O_DIRECTORY | fs.constants.O_NOFOLLOW);
    try { fs.fsyncSync(handle); }
    finally { fs.closeSync(handle); }
  }

  /**
   * Resolve a mount-relative guest path to an absolute host path, ensuring it
   * stays within `rootPath`.
   *
   * This intentionally resolves components one at a time instead of using
   * `path.resolve()`. POSIX pathname resolution must look up an intermediate
   * component before a following `..` can step back out of it:
   * `existing/missing/../file` fails with ENOENT because `missing` is looked
   * up as a directory first. Lexical normalization would incorrectly collapse
   * that to `existing/file`.
   *
   * A host-backed tree can be changed externally or through another mount
   * of the same directory, so a prefix walked earlier is reused only after
   * one lstat of it shows the directory it was: a directory-to-symlink
   * replacement anywhere along it reaches a different file, or none, and the
   * walk starts again from the root. Without the reuse, the kernel's walk
   * of a guest path one component at a time would make every component
   * repeat the walk of all the components before it.
   *
   * Native symlink targets are stored as guest strings. When following a
   * symlink whose target is absolute and still inside this mount, translate it
   * back to a mount-relative path before continuing. This preserves readlink(2)
   * output while allowing stat/open/chmod to follow absolute in-guest links.
   */
  private safePath(relative: string, followFinal = true): string {
    return this.walk(relative, followFinal, false).path;
  }

  /** `safePath` of an entry that exists, with its status. */
  private locate(relative: string, followFinal = true): { path: string; stat: fs.BigIntStats } {
    const { path, stat } = this.walk(relative, followFinal, true);
    // The walk leaves a trailing slash on a non-directory, and a path that
    // ends in `..`, to the native call.
    return {
      path,
      stat: stat ?? (followFinal ? fs.statSync : fs.lstatSync)(path, { bigint: true }),
    };
  }

  private walk(
    relative: string,
    followFinal: boolean,
    mustExist: boolean,
  ): { path: string; stat?: fs.BigIntStats } {
    const near = this.fromWalkedDirectory(relative, followFinal, mustExist);
    if (near !== null) return near;
    const hadTrailingSlash = relative.length > 1 && /\/+$/.test(relative);
    let current = this.rootPath;
    let pending = this.pathParts(relative);
    let symlinkDepth = 0;
    let finalStat: fs.BigIntStats | undefined;
    // The mount-relative path of `current` while it is still one the walk
    // may record: every component a directory, none `..` or a symlink.
    let walked: string | null = "";
    while (pending.length > 0) {
      const part = pending.shift()!;
      if (part === ".") continue;
      if (part === "..") {
        if (current === this.rootPath) {
          throw new Error("EACCES: path traversal blocked");
        }
        current = nodePath.dirname(current);
        walked = null;
        continue;
      }

      const candidate = joinNative(current, part);
      const isFinal = pending.length === 0;
      const shouldFollow = !isFinal || followFinal;

      const lst = fs.lstatSync(candidate, { bigint: true, throwIfNoEntry: (mustExist || !isFinal) as false });
      if (lst === undefined) {
        current = candidate;
        break;
      }

      if (shouldFollow && lst.isSymbolicLink()) {
        if (++symlinkDepth > 40)
          throw new Error("ELOOP: too many symbolic links");
        const target = fs.readlinkSync(candidate, "utf8");
        if (target.startsWith("/")) {
          const mountRelative = this.guestAbsoluteToMountRelative(target);
          if (mountRelative === null) {
            throw new Error("EACCES: absolute symlink target escapes mount");
          }
          current = this.rootPath;
          pending = [...this.pathParts(mountRelative), ...pending];
        } else {
          pending = [...this.pathParts(target), ...pending];
        }
        walked = null;
        continue;
      }

      if (!isFinal && !lst.isDirectory()) {
        throw new Error("ENOTDIR: not a directory");
      }

      // `current` stays canonical without asking realpath(3): it starts at
      // the canonical root, `..` steps to its parent, and every component
      // appended here was just seen not to be a symlink. realpath would
      // re-examine each component of the whole host path for every
      // component of the guest path.
      current = candidate;
      if (isFinal) finalStat = lst;
      if (walked !== null && lst.isDirectory()) {
        walked = walked === "" ? part : `${walked}/${part}`;
        this.recordWalkedDirectory(walked, lst);
      }
    }

    if (
      hadTrailingSlash &&
      current !== this.rootPath &&
      !current.endsWith(nodePath.sep)
    ) {
      // Keep a final separator for native fs calls. POSIX requires a
      // trailing slash to resolve the preceding component as a directory; the
      // native call then returns ENOTDIR for regular files while still
      // permitting operations such as mkdir("new-dir/").
      current += nodePath.sep;
    }
    this.assertWithinRoot(current);
    return hadTrailingSlash && finalStat?.isDirectory() !== true
      ? { path: current }
      : { path: current, stat: finalStat };
  }

  /**
   * Resolve `relative` from a directory walked before, itself or its parent,
   * if that is still the directory it was; `null` to walk from the root.
   *
   * WHY this needs no parsing: a recorded key holds only plain names joined by
   * `/`, so a spelling with an empty name, `.` or `..` above the last name
   * matches none. The kernel walks a path one directory at a time, so the
   * parent of what it asks for is nearly always recorded.
   */
  private fromWalkedDirectory(
    relative: string,
    followFinal: boolean,
    mustExist: boolean,
  ): { path: string; stat?: fs.BigIntStats } | null {
    if (relative === "/") return { path: this.rootPath };
    if (!relative.startsWith("/")) return null;
    const key = relative.slice(1);
    const itself = this.stillWalked(key);
    if (itself !== null) return itself;
    const slash = key.lastIndexOf("/");
    const name = key.slice(slash + 1);
    if (name === "" || name === "." || name === "..") return null;
    const parent = slash < 0 ? { path: this.rootPath } : this.stillWalked(key.slice(0, slash));
    if (parent === null) return null;
    const path = joinNative(parent.path, name);
    const stat = fs.lstatSync(path, { bigint: true, throwIfNoEntry: mustExist as false });
    if (stat === undefined) return { path };
    if (followFinal && stat.isSymbolicLink()) return null;
    if (stat.isDirectory()) this.recordWalkedDirectory(key, stat);
    return { path, stat };
  }

  /** A walked directory and its `lstat`, or `null` if it is not what it was. */
  private stillWalked(key: string): { path: string; stat: fs.BigIntStats } | null {
    const identity = this.walkedDirectories.get(key);
    if (identity === undefined) return null;
    const path = joinNative(this.rootPath, key);
    let stat: fs.BigIntStats | undefined;
    try {
      stat = fs.lstatSync(path, { bigint: true, throwIfNoEntry: false });
    } catch { /* treated as changed */ }
    if (stat !== undefined && stat.isDirectory() && stat.dev === identity.dev && stat.ino === identity.ino) {
      return { path, stat };
    }
    this.walkedDirectories.delete(key);
    return null;
  }

  private recordWalkedDirectory(key: string, stat: fs.BigIntStats): void {
    if (this.walkedDirectories.size >= WALKED_DIRECTORY_LIMIT) this.walkedDirectories.clear();
    this.walkedDirectories.set(key, { dev: stat.dev, ino: stat.ino });
  }

  private normalizeGuestMountPoint(mountPoint: string): string {
    if (!mountPoint.startsWith("/")) mountPoint = `/${mountPoint}`;
    return mountPoint !== "/" && mountPoint.endsWith("/")
      ? mountPoint.slice(0, -1)
      : mountPoint;
  }

  private pathParts(path: string): string[] {
    return path
      .replace(/^\/+/, "")
      .split("/")
      .filter((part) => part.length > 0 && part !== ".");
  }

  private guestAbsoluteToMountRelative(path: string): string | null {
    if (this.guestMountPoint === "/") return path;
    if (path === this.guestMountPoint) return "/";
    if (path.startsWith(`${this.guestMountPoint}/`)) {
      return path.slice(this.guestMountPoint.length) || "/";
    }
    return null;
  }

  /**
   * `safePath` builds every path from `rootPath` by normalizing joins, so a
   * path inside the root is spelled with the root as its prefix.
   */
  private assertWithinRoot(path: string): void {
    if (path === this.rootPath) return;
    const prefix = this.rootPath.endsWith(nodePath.sep) ? this.rootPath : this.rootPath + nodePath.sep;
    if (!path.startsWith(prefix)) {
      throw new Error("EACCES: path traversal blocked");
    }
  }

  private toStatResult(s: fs.BigIntStats): StatResult {
    // Normalize uid/gid to match Process::new's default euid (0).
    // The real macOS/Linux uid of the user running the kernel is not
    // exposed to guest programs — guest sees the sandbox as
    // self-owned, so tools that compare ownership against their own
    // euid (e.g. git's "dubious ownership" check) see a match.
    // chmod/chown are virtualized through the same overlay so host-backed
    // mounts never mutate native permission or ownership bits.
    return this.metadata.toStatResult(s);
  }

  // ── File handle operations ───────────────────────────────────

  open(path: string, flags: number, mode: number): number {
    const noFollowFinal =
      (flags & OPEN_FLAGS.O_NOFOLLOW) !== 0 ||
      ((flags & OPEN_FLAGS.O_CREAT) !== 0 &&
        (flags & OPEN_FLAGS.O_EXCL) !== 0);
    const nativePath = this.safePath(path, !noFollowFinal);
    // Only an exclusive open tells that this call made the file.
    const created = (flags & OPEN_FLAGS.O_CREAT) !== 0 && (flags & OPEN_FLAGS.O_EXCL) !== 0;
    // WHY a second descriptor appends: the kernel decides for each write, and
    // on Linux a positioned write through an `O_APPEND` descriptor appends.
    const fd = fs.openSync(nativePath, translateOpenFlags(flags & ~OPEN_FLAGS.O_APPEND), NATIVE_FILE_MODE);
    try {
      if ((flags & OPEN_FLAGS.O_ACCMODE) !== OPEN_FLAGS.O_RDONLY) {
        this.appenders.set(fd, { path: nativePath });
        if ((flags & OPEN_FLAGS.O_APPEND) !== 0) this.appender(fd);
      }
      if (!created) return fd;
      // The process's umask may have taken the owner's own access away.
      fs.fchmodSync(fd, NATIVE_FILE_MODE);
      this.chmodEntry(fs.fstatSync(fd, { bigint: true }), mode, descriptorAccess(fd), true);
      return fd;
    } catch (error) {
      this.close(fd);
      throw error;
    }
  }

  close(handle: number): number {
    const appender = this.appenders.get(handle);
    this.appenders.delete(handle);
    if (appender !== undefined && "fd" in appender) fs.closeSync(appender.fd);
    fs.closeSync(handle);
    return 0;
  }

  /** The descriptor that appends to the file open as `handle`, if there can be one. */
  private appender(handle: number): number | null {
    const known = this.appenders.get(handle);
    if (known === undefined) return null;
    if ("fd" in known) return known.fd;
    // Linux opens the file itself again. Elsewhere only its name can be, and
    // that may be another file by now.
    const path = process.platform === "linux" ? `/proc/self/fd/${handle}` : known.path;
    let fd: number;
    try {
      fd = fs.openSync(path, fs.constants.O_WRONLY | fs.constants.O_APPEND);
    } catch {
      return null;
    }
    const [opened, named] = [handle, fd].map((each) => fs.fstatSync(each, { bigint: true }));
    if (opened!.dev !== named!.dev || opened!.ino !== named!.ino) {
      fs.closeSync(fd);
      return null;
    }
    this.appenders.set(handle, { fd });
    return fd;
  }

  append(handle: number, buffer: Uint8Array, length: number): number {
    const fd = this.appender(handle);
    // A file renamed or removed before its first append has no name to open.
    // Write at the end it has now.
    const written = fd === null
      ? fs.writeSync(handle, buffer, 0, length, fs.fstatSync(handle).size)
      : fs.writeSync(fd, buffer, 0, length, null);
    if (written > 0) {
      this.metadata.noteNativeContentChange(fs.fstatSync(handle, { bigint: true }));
    }
    return written;
  }

  read(handle: number, buffer: Uint8Array, offset: HostFileOffset, length: number): number {
    return fs.readSync(handle, buffer, 0, length, hostFilePositionForNodeRead(offset, length));
  }

  write(handle: number, buffer: Uint8Array, offset: HostFileOffset, length: number): number {
    // Node's synchronous write API cannot represent a bigint position.
    const written = fs.writeSync(handle, buffer, 0, length, hostFilePositionToSafeNumber(offset));
    if (written > 0) {
      this.metadata.noteNativeContentChange(fs.fstatSync(handle, { bigint: true }));
    }
    return written;
  }

  fstat(handle: number): StatResult {
    return this.toStatResult(fs.fstatSync(handle, { bigint: true }));
  }

  fpathconf(handle: number, name: number): PathconfValue {
    // Validate the live descriptor. The remaining values are backend
    // capabilities and do not depend on a remembered path, so this remains
    // valid after the opened file is renamed or unlinked. Node exposes no
    // `fpathconf(3)` binding, so every other name is refused with ENOSYS and
    // the kernel answers it — see `backendPathconf`.
    this.fstat(handle);
    return backendPathconf(name, {
      supportsSymlinks: true,
      timestampResolutionNs: 1_000_000,
    });
  }

  ftruncate(handle: number, length: number): void {
    const before = fs.fstatSync(handle, { bigint: true });
    const commit = before.size === BigInt(length)
      ? null
      : this.metadata.prepareNativeContentChange(before);
    fs.ftruncateSync(handle, length);
    commit?.();
  }

  fsync(handle: number): void {
    fs.fsyncSync(handle);
  }

  fchmod(handle: number, mode: number): void {
    this.chmodEntry(
      fs.fstatSync(handle, { bigint: true }),
      mode,
      descriptorAccess(handle),
    );
  }

  fchown(handle: number, uid: number, gid: number): void {
    const s = fs.fstatSync(handle, { bigint: true });
    this.metadata.chown(s, uid, gid, stampNativeStatusChange(s, descriptorAccess(handle)));
  }

  // ── Path-based operations ───────────────────────────────────

  stat(path: string): StatResult {
    return this.toStatResult(this.locate(path).stat);
  }

  lstat(path: string): StatResult {
    return this.toStatResult(this.locate(path, false).stat);
  }

  /**
   * One native `lstat` per name: `path` is checked once, and every name
   * after it is a plain name looked up in a directory this walk just saw
   * was not a symlink, so the joined path cannot leave the mount.
   */
  lstatChain(path: string, names: readonly string[]): LstatChain {
    let current = this.safePath(path);
    let key = this.pathParts(path).join("/");
    const root = key === "" ? this.rootPath : nodePath.join(this.rootPath, key);
    // Record directories as walked only along a path with no symlink in it.
    let record = current === root;
    const stats: StatResult[] = [];
    for (const name of names) {
      const candidate = current.endsWith(nodePath.sep)
        ? current + name
        : current + nodePath.sep + name;
      let lst: fs.BigIntStats;
      try {
        lst = fs.lstatSync(candidate, { bigint: true });
      } catch (error) {
        return { stats, stopped: error };
      }
      stats.push(this.toStatResult(lst));
      if (!lst.isDirectory()) break;
      current = candidate;
      key = key === "" ? name : `${key}/${name}`;
      if (record) this.recordWalkedDirectory(key, lst);
    }
    return { stats };
  }

  statfs(path: string): StatfsResult {
    return nativeStatfs(this.safePath(path));
  }

  pathconf(path: string, name: number): PathconfValue {
    this.locate(path);
    return backendPathconf(name, {
      supportsSymlinks: true,
      timestampResolutionNs: 1_000_000,
    });
  }

  mkdir(path: string, mode: number): void {
    const nativePath = this.safePath(path, false);
    fs.mkdirSync(nativePath, { mode });
    this.chmodEntry(
      fs.statSync(nativePath, { bigint: true }),
      mode,
      pathAccess(nativePath),
      true,
    );
  }

  rmdir(path: string): void {
    const { path: nativePath, stat } = this.locate(path, false);
    this.walkedDirectories.clear();
    fs.rmdirSync(nativePath);
    this.metadata.forget(stat);
  }

  unlink(path: string): void {
    const { path: nativePath, stat } = this.locate(path, false);
    fs.unlinkSync(nativePath);
    if (stat.nlink <= 1n) this.metadata.forget(stat);
  }

  rename(oldPath: string, newPath: string): void {
    const { path: nativeNewPath, stat: replaced } = this.walk(newPath, false, false);
    const nativeOldPath = this.safePath(oldPath, false);
    this.walkedDirectories.clear();
    fs.renameSync(nativeOldPath, nativeNewPath);
    if (replaced !== undefined && replaced.nlink <= 1n)
      this.metadata.forget(replaced);
  }

  link(existingPath: string, newPath: string): void {
    // Resolve intermediate components ourselves, but leave the final source
    // component to native link(2). POSIX permits link() either to follow a
    // final symlink or to link the symlink inode; native hosts differ here.
    fs.linkSync(
      this.safePath(existingPath, false),
      this.safePath(newPath, false),
    );
  }

  symlink(target: string, path: string): void {
    fs.symlinkSync(target, this.safePath(path, false));
  }

  readlink(path: string): string {
    return fs.readlinkSync(this.safePath(path, false), "utf8");
  }

  chmod(path: string, mode: number): void {
    const { path: nativePath, stat } = this.locate(path);
    this.chmodEntry(stat, mode, pathAccess(nativePath));
  }

  chown(path: string, uid: number, gid: number): void {
    const { path: nativePath, stat: s } = this.locate(path);
    this.metadata.chown(s, uid, gid, stampNativeStatusChange(s, pathAccess(nativePath)));
  }

  lchown(path: string, uid: number, gid: number): void {
    const { path: nativePath, stat: s } = this.locate(path, false);
    // A symlink gets no native stamp (see stampNativeStatusChange), so
    // pathAccess following it never runs for one.
    this.metadata.chown(s, uid, gid, stampNativeStatusChange(s, pathAccess(nativePath)));
  }

  utimensat(
    path: string,
    atimeSec: number,
    atimeNsec: number,
    mtimeSec: number,
    mtimeNsec: number,
    noFollow = false,
  ): void {
    this.metadata.utimensat(
      this.safePath(path, !noFollow), atimeSec, atimeNsec, mtimeSec, mtimeNsec, noFollow,
    );
  }

  // ── Directory iteration ─────────────────────────────────────

  opendir(path: string): number {
    const dir = fs.opendirSync(this.safePath(path));
    const handle = this.nextDirHandle++;
    this.dirHandles.set(handle, dir);
    return handle;
  }

  readdir(handle: number): DirEntry | null {
    const dir = this.dirHandles.get(handle);
    if (!dir) throw new Error("Invalid dir handle");
    const entry = dir.readSync();
    if (!entry) return null;

    let dtype: number = DIRENT_TYPES.DT_UNKNOWN;
    if (entry.isFile())
      dtype = DIRENT_TYPES.DT_REG;
    else if (entry.isDirectory())
      dtype = DIRENT_TYPES.DT_DIR;
    else if (entry.isSymbolicLink())
      dtype = DIRENT_TYPES.DT_LNK;
    else if (entry.isFIFO())
      dtype = DIRENT_TYPES.DT_FIFO;
    else if (entry.isSocket())
      dtype = DIRENT_TYPES.DT_SOCK;
    else if (entry.isCharacterDevice())
      dtype = DIRENT_TYPES.DT_CHR;
    else if (entry.isBlockDevice()) dtype = DIRENT_TYPES.DT_BLK;

    return { name: entry.name, type: dtype, ino: nativeEntryInode(dir.path, entry.name) };
  }

  closedir(handle: number): void {
    const dir = this.dirHandles.get(handle);
    if (!dir) throw new Error("Invalid dir handle");
    dir.closeSync();
    this.dirHandles.delete(handle);
  }
}

/**
 * One mount per Windows drive. Guest paths are POSIX paths, so a caller names
 * `C:\Users` as `/C/Users`, with either case of the drive letter.
 */
export function windowsDriveMounts(
  driveExists: (root: string) => boolean = fs.existsSync,
): MountConfig[] {
  const mounts: MountConfig[] = [];
  for (const letter of "ABCDEFGHIJKLMNOPQRSTUVWXYZ") {
    const root = `${letter}:/`;
    if (!driveExists(root)) continue;
    const backend = new HostFileSystem(root, `/${letter}`);
    for (const name of [letter, letter.toLowerCase()]) {
      mounts.push({ mountPoint: `/${name}`, backend, nosuid: true });
    }
  }
  return mounts;
}

/** The host's whole file system as `/`, for a machine started without a root image. */
export class NodePlatformIO extends VirtualPlatformIO {
  constructor() {
    super(
      [
        { mountPoint: "/", backend: new HostFileSystem("/"), nosuid: true },
        ...(process.platform === "win32" ? windowsDriveMounts() : []),
      ],
      new NodeTimeProvider(),
    );
  }
}
