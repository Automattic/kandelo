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
  setNativeTimes,
  stampNativeStatusChange,
} from "../platform/native-metadata";
import { DEFAULT_STATFS_BLOCK_SIZE, DEFAULT_STATFS_NAMELEN } from "../statfs";
import type {
  HostFileOffset,
  HostFiles,
  MountRootAttributes,
  NetworkIO,
  PathconfValue,
  PlatformIO,
  StatResult,
  StatfsResult,
} from "../types";
import { HOST_FILES_OF_PROGRAMS, HOST_FILES_OF_WORKER } from "../generated/abi";
import type { HostFileTable } from "./host-file-table";
import { hostError, HostLookups, NATIVE_FILE_MODE, sameFile, type HostDirectory, type HostMount, type HostMountRoot } from "./host-lookups";
import { NodeTimeProvider } from "./time";
import { ST_NOSUID, type TimeProvider } from "./types";

export { translateOpenFlags, type HostMount } from "./host-lookups";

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

function ofProgram(handle: number): boolean {
  return handle >= HOST_FILES_OF_PROGRAMS && handle < HOST_FILES_OF_WORKER;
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

/** Files that programs' Workers open and use without the kernel Worker. */
export interface ProgramFiles {
  table: HostFileTable;
  /**
   * Close a file that a program's Worker opened: `table.close(handle)`, and
   * then the descriptor. WHY not here: Node warns when a Worker closes a
   * descriptor that it did not open.
   */
  close(handle: number): void;
}

export class HostDirectories extends HostLookups<File> implements PlatformIO, HostFiles {
  network?: NetworkIO;
  private readonly mounts: HostMount[];
  /** The roots the kernel was given, for {@link lookupRoots}. */
  private roots: HostMountRoot[] = [];

  constructor(
    mounts: readonly HostMount[],
    private readonly time: TimeProvider,
    private readonly programFiles?: ProgramFiles,
  ) {
    // The numbers stay clear of the standard descriptors.
    super(100);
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
    this.roots = this.mounts.map((mount) => ({
      handle: this.issue({ kind: "directory", mount, path: mount.hostPath, identity: null }),
      mount,
    }));
    return this.roots.map(({ handle, mount }) => ({
      prefix: mount.mountPoint,
      handle,
      attributes: mount.rootAttributes,
    }));
  }

  lookupRoots(): readonly HostMountRoot[] {
    return this.roots;
  }

  get openFiles(): HostFileTable["memory"] | undefined {
    return this.programFiles?.table.memory;
  }

  /** Give a file the kernel Worker opened a handle, one all Workers know if there is room. */
  private issueFile(file: File): number {
    const mount = this.roots.findIndex((root) => root.mount === file.mount);
    const handle = this.programFiles?.table.add(file.fd, mount, false);
    if (handle === undefined) return this.issue(file);
    this.handles.set(handle, file);
    return handle;
  }

  protected override entry(handle: number): HostDirectory | File {
    if (!ofProgram(handle)) return super.entry(handle);
    const open = this.programFiles?.table.get(handle);
    if (open === undefined) return super.entry(handle);
    const { mount } = this.roots[open.mount]!;
    // Programs open files only to read, so nothing asks for the native path.
    const directory = process.platform === "linux" ? `/proc/self/fd/${open.fd}` : mount.hostPath;
    return { kind: "file", mount, directory, path: directory, fd: open.fd, writable: false };
  }

  private file(handle: number): File {
    const entry = this.entry(handle);
    if (entry.kind !== "file") throw hostError("EBADF", "a directory has no bytes");
    return entry;
  }

  openat(directoryHandle: number, name: string, flags: number, mode: number): number {
    if ((flags & OPEN_FLAGS.O_DIRECTORY) !== 0) return this.openDirectory(directoryHandle, name);
    const parent = this.directory(directoryHandle);
    // Only an exclusive open tells that this call made the file.
    const created = (flags & OPEN_FLAGS.O_CREAT) !== 0 && (flags & OPEN_FLAGS.O_EXCL) !== 0;
    const { path, fd } = this.openFile(directoryHandle, name, flags);
    const file: File = {
      kind: "file",
      mount: parent.mount,
      directory: parent.path,
      path,
      fd,
      writable: (flags & OPEN_FLAGS.O_ACCMODE) !== OPEN_FLAGS.O_RDONLY,
    };
    const handle = this.issueFile(file);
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

  override close(handle: number): number {
    const entry = this.entry(handle);
    if (entry.kind === "directory") return super.close(handle);
    if (ofProgram(handle)) {
      this.programFiles!.close(handle);
      return 0;
    }
    this.handles.delete(handle);
    this.programFiles?.table.close(handle);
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
    const directory = this.directory(handle);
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
  constructor(programFiles?: ProgramFiles) {
    super(
      [
        { mountPoint: "/", hostPath: "/", nosuid: true },
        ...(process.platform === "win32" ? windowsDriveMounts() : []),
      ],
      new NodeTimeProvider(),
      programFiles,
    );
  }
}
