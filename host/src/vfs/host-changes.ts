// Changes in host directories, one entry at a time: creating, renaming and
// removing names, and setting modes and times. The kernel Worker's host side
// (`HostDirectories`) and a process Worker's in-thread kernel
// (direct/host-lookup-imports.ts) both use it, so an entry is the same
// whichever of them made it.
//
// WHY JavaScript: only the host can reach the native file system
// (Implementation Language Contract).

import * as fs from "node:fs";
import { nativePath } from "../program/file-name";
import { AT_FLAGS, OPEN_FLAGS } from "../generated/abi";
import { setNativeTimes, stampNativeStatusChange } from "../platform/native-metadata";
import { HostLookups, NATIVE_FILE_MODE, translateOpenFlags, type HostMount } from "./host-lookups";

export class HostChanges<Open extends { kind: "file" } = never> extends HostLookups<Open> {
  /** Open one entry of a directory as a file, or create it. The kernel appends itself. */
  protected openFile(directory: number, name: string, flags: number, mode: number): { path: string; fd: number } {
    const path = this.child(directory, name);
    const { mount } = this.directory(directory);
    const native = translateOpenFlags((flags & ~OPEN_FLAGS.O_APPEND) | OPEN_FLAGS.O_NOFOLLOW);
    const fd = fs.openSync(nativePath(path), native, NATIVE_FILE_MODE);
    // Only an exclusive open tells that this call made the file.
    if ((flags & OPEN_FLAGS.O_CREAT) === 0 || (flags & OPEN_FLAGS.O_EXCL) === 0) return { path, fd };
    try {
      // The process's umask may have taken the owner's own access away.
      fs.fchmodSync(fd, NATIVE_FILE_MODE);
      if (mount.nativePermissions) this.changeFileMode(mount, fd, mode);
      return { path, fd };
    } catch (error) {
      fs.closeSync(fd);
      throw error;
    }
  }

  /** `fchmod` of an open file. */
  protected changeFileMode(mount: HostMount, fd: number, mode: number): boolean {
    return this.changeMode(mount, fs.fstatSync(fd, { bigint: true }), mode, (native) => fs.fchmodSync(fd, native));
  }

  fchmodat(directory: number, name: string, mode: number): boolean {
    const path = nativePath(this.child(directory, name));
    const { mount } = this.directory(directory);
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
  protected changeMode(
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
    // The guest's own mode may shut this program out.
    fs.mkdirSync(nativePath(this.child(directory, name)), { mode: (mode & 0o777) | 0o700 });
    if (this.directory(directory).mount.nativePermissions) this.fchmodat(directory, name, mode);
  }

  unlinkat(directory: number, name: string, flags: number): void {
    const path = nativePath(this.child(directory, name));
    if ((flags & AT_FLAGS.AT_REMOVEDIR) !== 0) fs.rmdirSync(path);
    else fs.unlinkSync(path);
  }

  renameat(oldDirectory: number, oldName: string, newDirectory: number, newName: string): void {
    fs.renameSync(nativePath(this.child(oldDirectory, oldName)), nativePath(this.child(newDirectory, newName)));
  }

  linkat(oldDirectory: number, oldName: string, newDirectory: number, newName: string): void {
    fs.linkSync(nativePath(this.child(oldDirectory, oldName)), nativePath(this.child(newDirectory, newName)));
  }

  /** `target` is opaque data stored verbatim; only `name` names an entry. */
  symlinkat(target: string, directory: number, name: string): void {
    fs.symlinkSync(nativePath(target), nativePath(this.child(directory, name)));
  }

  utimensatAt(
    directory: number,
    name: string,
    atimeSec: number,
    atimeNsec: number,
    mtimeSec: number,
    mtimeNsec: number,
  ): void {
    setNativeTimes(nativePath(this.child(directory, name)), atimeSec, atimeNsec, mtimeSec, mtimeNsec);
  }
}
