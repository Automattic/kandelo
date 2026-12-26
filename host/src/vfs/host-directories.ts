/**
 * Directories of the Node host, for the kernel to mount.
 *
 * The kernel owns every path: it routes mounts, follows symlinks and steps
 * over `..`, then names one entry of a directory it holds a handle to. This
 * file performs that one operation on the native entry. The kernel also keeps
 * what guests set on these files (mode, owner, times) and every file position.
 */

import * as fs from "node:fs";
import * as nodePath from "node:path";
import { hostFilePositionForNodeRead, hostFilePositionToSafeNumber } from "../file-offset";
import { DIRENT_TYPES, AT_FLAGS, OPEN_FLAGS } from "../generated/abi";
import { backendPathconf } from "../pathconf";
import {
  nativeEntryInode,
  nativeStat,
  setNativeTimes,
  stampNativeStatusChange,
} from "../platform/native-metadata";
import { DEFAULT_STATFS_BLOCK_SIZE, DEFAULT_STATFS_NAMELEN } from "../statfs";
import type {
  ComponentWalk,
  HostFileOffset,
  HostFiles,
  MountRootAttributes,
  NetworkIO,
  PathconfValue,
  PlatformIO,
  StatResult,
  StatfsResult,
} from "../types";
import { NodeTimeProvider } from "./time";
import { ST_NOSUID, type TimeProvider } from "./types";

/**
 * The native mode of a file the guest creates. The kernel keeps the guest's
 * own mode, and the host must be able to open the file again.
 */
const NATIVE_FILE_MODE = 0o600;
/** Directories whose identity is remembered; reaching it starts afresh. */
const KNOWN_DIRECTORY_LIMIT = 4096;

/** A native directory and where the guest finds it. */
export interface HostMount {
  /** Absolute guest path. */
  mountPoint: string;
  hostPath: string;
  /** Ignore set-user-ID and set-group-ID mode bits on this mount. */
  nosuid?: boolean;
  /** Advisory: nothing enforces it on writes. */
  readonly?: boolean;
  /** The owner guests see on every entry they have not changed. Root if unset. */
  uid?: number;
  gid?: number;
  /**
   * Native files also keep the guest's permission bits, because the native
   * directory outlives this mount: the CI image's /usr/local becomes the
   * next image layer.
   */
  nativePermissions?: boolean;
  /** The mode and owner guests see on the mounted directory itself. */
  rootAttributes?: MountRootAttributes;
}

interface Identity {
  dev: bigint;
  ino: bigint;
}

interface Directory {
  kind: "directory";
  mount: HostMount;
  path: string;
  /** What the path named when it was opened. A mount's root is not checked. */
  identity: Identity | null;
  /** Opened on first use: most directories are only walked through. */
  cursor?: fs.Dir;
}

interface File {
  kind: "file";
  mount: HostMount;
  directory: string;
  path: string;
  fd: number;
  writable: boolean;
  /** A second descriptor that appends, once one was needed. */
  appender?: number;
}

function hostError(code: string, message: string): Error & { code: string } {
  return Object.assign(new Error(`${code}: ${message}`), { code });
}

function sameFile(a: Identity, b: Identity): boolean {
  return a.dev === b.dev && a.ino === b.ino;
}

/** Translate open flags as the kernel numbers them to this platform's. */
export function translateOpenFlags(flags: number): number {
  const names = [
    "O_WRONLY", "O_RDWR", "O_CREAT", "O_EXCL", "O_TRUNC", "O_APPEND", "O_NONBLOCK",
    "O_DIRECTORY", "O_NOFOLLOW", "O_NOCTTY",
  ] as const;
  // Windows lacks some of them.
  const native = fs.constants as Partial<Record<(typeof names)[number], number>>;
  return names.reduce((all, name) => (flags & OPEN_FLAGS[name] ? all | (native[name] ?? 0) : all), 0);
}

function nativeStatfs(path: string): Omit<StatfsResult, "flags"> {
  const native = fs.statfsSync(path);
  const count = (value: number) =>
    Number.isFinite(value) && value > 0 ? Math.min(Math.floor(value), Number.MAX_SAFE_INTEGER) : 0;
  const bsize = count(native.bsize) || DEFAULT_STATFS_BLOCK_SIZE;
  return {
    type: native.type >>> 0,
    bsize,
    blocks: count(native.blocks),
    bfree: count(native.bfree),
    bavail: count(native.bavail),
    files: count(native.files),
    ffree: count(native.ffree),
    fsid: 0,
    namelen: DEFAULT_STATFS_NAMELEN,
    frsize: bsize,
  };
}

function direntType(entry: fs.Dirent): number {
  if (entry.isFile()) return DIRENT_TYPES.DT_REG;
  if (entry.isDirectory()) return DIRENT_TYPES.DT_DIR;
  if (entry.isSymbolicLink()) return DIRENT_TYPES.DT_LNK;
  if (entry.isFIFO()) return DIRENT_TYPES.DT_FIFO;
  if (entry.isSocket()) return DIRENT_TYPES.DT_SOCK;
  if (entry.isCharacterDevice()) return DIRENT_TYPES.DT_CHR;
  if (entry.isBlockDevice()) return DIRENT_TYPES.DT_BLK;
  return DIRENT_TYPES.DT_UNKNOWN;
}

export class HostDirectories implements PlatformIO, HostFiles {
  network?: NetworkIO;
  private readonly mounts: HostMount[];
  /**
   * One table for both kinds: the kernel closes a directory with the call it
   * uses for a file. The numbers stay clear of the standard descriptors.
   */
  private readonly handles = new Map<number, Directory | File>();
  private nextHandle = 100;
  /** What each directory path named when it was last reached from its parent. */
  private readonly known = new Map<string, Identity>();

  constructor(mounts: readonly HostMount[], private readonly time: TimeProvider) {
    this.mounts = mounts.map((mount) => {
      const hostPath = nodePath.resolve(mount.hostPath);
      return { ...mount, hostPath: fs.existsSync(hostPath) ? fs.realpathSync(hostPath) : hostPath };
    });
  }

  get workerRealtimeClock(): TimeProvider["workerRealtimeClock"] {
    return this.time.workerRealtimeClock;
  }

  clockGettime(clockId: number): { sec: number; nsec: number } {
    return this.time.clockGettime(clockId);
  }

  foreignMountRoots(): { prefix: string; handle: number; attributes?: MountRootAttributes }[] {
    return this.mounts.map((mount) => ({
      prefix: mount.mountPoint,
      handle: this.issue({ kind: "directory", mount, path: mount.hostPath, identity: null }),
      attributes: mount.rootAttributes,
    }));
  }

  private issue(entry: Directory | File): number {
    const handle = this.nextHandle++;
    this.handles.set(handle, entry);
    return handle;
  }

  private entry(handle: number): Directory | File {
    const entry = this.handles.get(handle);
    if (entry === undefined) throw hostError("EBADF", `no file has the handle ${handle}`);
    return entry;
  }

  private file(handle: number): File {
    const entry = this.entry(handle);
    if (entry.kind !== "file") throw hostError("EBADF", "a directory has no bytes");
    return entry;
  }

  /**
   * The native status of a directory, once it is still the one that was
   * opened.
   *
   * WHY: Node has no `openat`, so each operation gives the native system a
   * whole path, which it resolves again. If another program on the host has
   * since put something else in the place of a directory along it, such as a
   * symlink out of the mount, the path reaches something else. Then this
   * finds another file, or none. The window between the check and the
   * operation stays; a host with `openat` has none.
   */
  private verified(directory: Directory): fs.BigIntStats {
    const stat = fs.lstatSync(directory.path, { bigint: true });
    if (directory.identity !== null && !sameFile(stat, directory.identity)) {
      throw hostError("ENOENT", `the directory was replaced: ${directory.path}`);
    }
    return stat;
  }

  /** The native path of one entry of an open directory. */
  private child(handle: number, name: string): string {
    const directory = this.entry(handle);
    if (directory.kind !== "directory") throw hostError("ENOTDIR", "the handle is not a directory");
    if (directory.identity !== null) this.verified(directory);
    return this.join(directory.path, name);
  }

  private join(directory: string, name: string): string {
    if (name === ".") return directory;
    if (name === "" || name === ".." || name.includes("/") || name.includes(nodePath.sep)) {
      throw hostError("EINVAL", `not a plain name: ${name}`);
    }
    return directory.endsWith(nodePath.sep) ? directory + name : directory + nodePath.sep + name;
  }

  private remember(path: string, stat: fs.BigIntStats): Identity {
    const identity = { dev: stat.dev, ino: stat.ino };
    if (this.known.size >= KNOWN_DIRECTORY_LIMIT) this.known.clear();
    this.known.set(path, identity);
    return identity;
  }

  /**
   * The real owner on the host is not exposed: guests see the mount's own,
   * so tools that compare it with their user (git's "dubious ownership"
   * check) see a match.
   */
  private report(mount: HostMount, stat: fs.BigIntStats): StatResult {
    return { ...nativeStat(stat), uid: mount.uid ?? 0, gid: mount.gid ?? 0 };
  }

  openat(directoryHandle: number, name: string, flags: number, mode: number): number {
    const parent = this.entry(directoryHandle);
    if (parent.kind !== "directory") throw hostError("ENOTDIR", "the handle is not a directory");
    if ((flags & OPEN_FLAGS.O_DIRECTORY) !== 0) {
      if (name === ".") return this.issue({ ...parent, cursor: undefined });
      const path = this.join(parent.path, name);
      const stat = fs.lstatSync(path, { bigint: true });
      if (stat.isSymbolicLink()) throw hostError("ELOOP", `the entry is a symbolic link: ${path}`);
      if (!stat.isDirectory()) throw hostError("ENOTDIR", `not a directory: ${path}`);
      // A directory that is still what it was when reached from its parent
      // needs no second look at the parent.
      let identity = this.known.get(path);
      if (identity === undefined || !sameFile(stat, identity)) {
        this.verified(parent);
        identity = this.remember(path, stat);
      }
      return this.issue({ kind: "directory", mount: parent.mount, path, identity });
    }
    const path = this.child(directoryHandle, name);
    // Only an exclusive open tells that this call made the file.
    const created = (flags & OPEN_FLAGS.O_CREAT) !== 0 && (flags & OPEN_FLAGS.O_EXCL) !== 0;
    const fd = fs.openSync(
      path,
      translateOpenFlags((flags & ~OPEN_FLAGS.O_APPEND) | OPEN_FLAGS.O_NOFOLLOW),
      NATIVE_FILE_MODE,
    );
    const file: File = {
      kind: "file",
      mount: parent.mount,
      directory: parent.path,
      path,
      fd,
      writable: (flags & OPEN_FLAGS.O_ACCMODE) !== OPEN_FLAGS.O_RDONLY,
    };
    const handle = this.issue(file);
    try {
      if ((flags & OPEN_FLAGS.O_APPEND) !== 0) this.appender(file);
      if (created) {
        // The process's umask may have taken the owner's own access away.
        fs.fchmodSync(fd, NATIVE_FILE_MODE);
        if (parent.mount.nativePermissions) this.fchmod(handle, mode);
      }
      return handle;
    } catch (error) {
      this.close(handle);
      throw error;
    }
  }

  close(handle: number): number {
    const entry = this.entry(handle);
    this.handles.delete(handle);
    if (entry.kind === "directory") {
      entry.cursor?.closeSync();
      return 0;
    }
    if (entry.appender !== undefined) fs.closeSync(entry.appender);
    fs.closeSync(entry.fd);
    return 0;
  }

  read(handle: number, buffer: Uint8Array, offset: HostFileOffset, length: number): number {
    return fs.readSync(this.file(handle).fd, buffer, 0, length, hostFilePositionForNodeRead(offset, length));
  }

  write(handle: number, buffer: Uint8Array, offset: HostFileOffset, length: number): number {
    // Node's synchronous write API cannot represent a bigint position.
    return fs.writeSync(this.file(handle).fd, buffer, 0, length, hostFilePositionToSafeNumber(offset));
  }

  append(handle: number, buffer: Uint8Array, length: number): number {
    const file = this.file(handle);
    const fd = this.appender(file);
    // A file renamed or removed before its first append has no name to open.
    // Write at the end it has now.
    return fd === undefined
      ? fs.writeSync(file.fd, buffer, 0, length, fs.fstatSync(file.fd).size)
      : fs.writeSync(fd, buffer, 0, length, null);
  }

  /**
   * The descriptor that appends to an open file, if there can be one.
   *
   * WHY a second one: the kernel decides for each write whether it appends,
   * and on Linux a positioned write through an `O_APPEND` descriptor appends.
   */
  private appender(file: File): number | undefined {
    if (file.appender !== undefined || !file.writable) return file.appender;
    // Linux opens the file itself again. Elsewhere only its name can be, and
    // that may be another file by now.
    const path = process.platform === "linux" ? `/proc/self/fd/${file.fd}` : file.path;
    let fd: number;
    try {
      fd = fs.openSync(path, fs.constants.O_WRONLY | fs.constants.O_APPEND);
    } catch {
      return undefined;
    }
    if (!sameFile(fs.fstatSync(file.fd, { bigint: true }), fs.fstatSync(fd, { bigint: true }))) {
      fs.closeSync(fd);
      return undefined;
    }
    return (file.appender = fd);
  }

  fstat(handle: number): StatResult {
    const entry = this.entry(handle);
    return this.report(
      entry.mount,
      entry.kind === "directory" ? this.verified(entry) : fs.fstatSync(entry.fd, { bigint: true }),
    );
  }

  fstatfs(handle: number): StatfsResult {
    const entry = this.entry(handle);
    const flags = entry.mount.nosuid ? ST_NOSUID : 0;
    // Node has no `fstatfs`. The directory a file was opened in is on the
    // file's own file system, and if it is gone, the mount still answers.
    const path = entry.kind === "directory" ? entry.path : entry.directory;
    try {
      return { ...nativeStatfs(path), flags };
    } catch {
      return { ...nativeStatfs(entry.mount.hostPath), flags };
    }
  }

  fpathconf(handle: number, name: number): PathconfValue {
    this.fstat(handle);
    return backendPathconf(name, { supportsSymlinks: true, timestampResolutionNs: 1_000_000 });
  }

  ftruncate(handle: number, length: number): void {
    fs.ftruncateSync(this.file(handle).fd, length);
  }

  fsync(handle: number): void {
    const entry = this.entry(handle);
    // A directory holds no dirty bytes of its own to flush.
    if (entry.kind === "file") fs.fsyncSync(entry.fd);
  }

  fchmod(handle: number, mode: number): boolean {
    const entry = this.entry(handle);
    if (entry.kind === "directory") {
      return this.changeMode(entry.mount, this.verified(entry), mode, (native) => fs.chmodSync(entry.path, native));
    }
    const stat = fs.fstatSync(entry.fd, { bigint: true });
    return this.changeMode(entry.mount, stat, mode, (native) => fs.fchmodSync(entry.fd, native));
  }

  fchmodat(directory: number, name: string, mode: number): boolean {
    const path = this.child(directory, name);
    const { mount } = this.entry(directory);
    return this.changeMode(mount, fs.lstatSync(path, { bigint: true }), mode, (native) => fs.chmodSync(path, native));
  }

  /**
   * A guest gave an entry this mode. The kernel keeps it; with
   * `nativePermissions` the native entry gets it too. Returns whether the
   * entry's native change time is now the time of that change.
   *
   * WHY: a host mount normally never changes native modes, and a file the
   * guest creates is owner-only natively. When the native directory is what
   * the guest leaves behind, that loses every mode the guest set once the
   * kernel exits. The owner keeps read and write, and search on directories,
   * so the host can still open what the guest made; set-id and sticky bits
   * stay guest-only.
   */
  private changeMode(
    mount: HostMount,
    stat: fs.BigIntStats,
    mode: number,
    chmod: (native: number) => void,
  ): boolean {
    if (!mount.nativePermissions || stat.isSymbolicLink()) return stampNativeStatusChange(stat, chmod);
    chmod((mode & 0o777) | (stat.isDirectory() ? 0o700 : 0o600));
    return true;
  }

  fstatat(directory: number, name: string, flags: number): StatResult {
    const stat = fs.lstatSync(this.child(directory, name), { bigint: true });
    // The kernel follows symlinks itself. One here appeared under its walk.
    if ((flags & AT_FLAGS.AT_SYMLINK_NOFOLLOW) === 0 && stat.isSymbolicLink()) {
      throw hostError("ELOOP", `the entry is a symbolic link: ${name}`);
    }
    return this.report(this.entry(directory).mount, stat);
  }

  /**
   * One native `lstat` per name: each is looked up in a directory this walk
   * just saw was not a symlink.
   */
  lstatComponents(directory: number, names: readonly string[]): ComponentWalk {
    let path = this.child(directory, ".");
    const { mount } = this.entry(directory);
    const stats: StatResult[] = [];
    let stopped: unknown;
    let holder: { path: string; identity: Identity } | undefined;
    let next: typeof holder;
    for (const name of names) {
      if (name === ".") throw hostError("EINVAL", "not a plain name: .");
      const candidate = this.join(path, name);
      let stat: fs.BigIntStats;
      try {
        stat = fs.lstatSync(candidate, { bigint: true });
      } catch (error) {
        stopped = error;
        break;
      }
      stats.push(this.report(mount, stat));
      holder = next;
      if (!stat.isDirectory()) break;
      path = candidate;
      next = { path, identity: this.remember(path, stat) };
    }
    const anchor = holder === undefined ? -1 : this.issue({ kind: "directory", mount, ...holder });
    return { stats, stopped, anchor };
  }

  mkdirat(directory: number, name: string, mode: number): void {
    fs.mkdirSync(this.child(directory, name), { mode });
    if (this.entry(directory).mount.nativePermissions) this.fchmodat(directory, name, mode);
  }

  unlinkat(directory: number, name: string, flags: number): void {
    const path = this.child(directory, name);
    if ((flags & AT_FLAGS.AT_REMOVEDIR) !== 0) fs.rmdirSync(path);
    else fs.unlinkSync(path);
  }

  renameat(oldDirectory: number, oldName: string, newDirectory: number, newName: string): void {
    fs.renameSync(this.child(oldDirectory, oldName), this.child(newDirectory, newName));
  }

  linkat(oldDirectory: number, oldName: string, newDirectory: number, newName: string): void {
    fs.linkSync(this.child(oldDirectory, oldName), this.child(newDirectory, newName));
  }

  /** `target` is opaque data stored verbatim; only `name` names an entry. */
  symlinkat(target: string, directory: number, name: string): void {
    fs.symlinkSync(target, this.child(directory, name));
  }

  readlinkat(directory: number, name: string): string {
    return fs.readlinkSync(this.child(directory, name), "utf8");
  }

  utimensatAt(
    directory: number,
    name: string,
    atimeSec: number,
    atimeNsec: number,
    mtimeSec: number,
    mtimeNsec: number,
  ): void {
    setNativeTimes(this.child(directory, name), atimeSec, atimeNsec, mtimeSec, mtimeNsec);
  }

  readdir(handle: number): { name: string; type: number; ino: bigint } | null {
    const directory = this.entry(handle);
    if (directory.kind !== "directory") throw hostError("ENOTDIR", "the handle is not a directory");
    if (directory.cursor === undefined) {
      this.verified(directory);
      directory.cursor = fs.opendirSync(directory.path);
    }
    const entry = directory.cursor.readSync();
    if (entry === null) return null;
    return { name: entry.name, type: direntType(entry), ino: nativeEntryInode(directory.path, entry.name) };
  }
}

/**
 * One mount per Windows drive. Guest paths are POSIX paths, so a caller names
 * `C:\Users` as `/C/Users`, with either case of the drive letter.
 */
export function windowsDriveMounts(
  driveExists: (root: string) => boolean = fs.existsSync,
): HostMount[] {
  return [..."ABCDEFGHIJKLMNOPQRSTUVWXYZ"]
    .map((letter) => ({ letter, hostPath: `${letter}:/` }))
    .filter(({ hostPath }) => driveExists(hostPath))
    .flatMap(({ letter, hostPath }) =>
      [letter, letter.toLowerCase()].map((name) => ({ mountPoint: `/${name}`, hostPath, nosuid: true })));
}

/** The host's whole file system as `/`, for a machine started without a root image. */
export class NodePlatformIO extends HostDirectories {
  constructor() {
    super(
      [
        { mountPoint: "/", hostPath: "/", nosuid: true },
        ...(process.platform === "win32" ? windowsDriveMounts() : []),
      ],
      new NodeTimeProvider(),
    );
  }
}
