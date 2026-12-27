/**
 * Lookups in directories of the Node host: opening an entry, reading its
 * status and reading a symlink. They change nothing.
 *
 * WHY apart from `HostDirectories`: a process Worker's in-thread kernel looks
 * up host names itself (direct/host-lookup-imports.ts), with a table of its
 * own that starts from the same mounts. Everything that changes a host
 * directory stays with the kernel Worker.
 */

import * as fs from "node:fs";
import * as nodePath from "node:path";
import { AT_FLAGS, OPEN_FLAGS } from "../generated/abi";
import { nativeStat } from "../platform/native-metadata";
import type { ComponentWalk, MountRootAttributes, StatResult } from "../types";

/** Directories whose identity is remembered; reaching it starts afresh. */
const KNOWN_DIRECTORY_LIMIT = 4096;

/**
 * The native mode of a file the guest creates. The kernel keeps the guest's
 * own mode, and the host must be able to open the file again.
 */
export const NATIVE_FILE_MODE = 0o600;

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

/** A mount's root directory, and the handle the kernel names it by. */
export interface HostMountRoot {
  handle: number;
  mount: HostMount;
}

export interface Identity {
  dev: bigint;
  ino: bigint;
}

export interface HostDirectory {
  kind: "directory";
  mount: HostMount;
  path: string;
  /** What the path named when it was opened. A mount's root is not checked. */
  identity: Identity | null;
  /** Opened on first use: most directories are only walked through. */
  cursor?: fs.Dir;
}

export function hostError(code: string, message: string): Error & { code: string } {
  return Object.assign(new Error(`${code}: ${message}`), { code });
}

export function sameFile(a: Identity, b: Identity): boolean {
  return a.dev === b.dev && a.ino === b.ino;
}

/** What a walk stopped at when a name is not there: one error for them all. */
const NO_ENTRY = hostError("ENOENT", "no such entry");

/** `Open` is what else a subclass keeps in the table of handles. */
export class HostLookups<Open extends { kind: "file" } = never> {
  /**
   * One table for both kinds: the kernel closes a directory with the call it
   * uses for a file.
   */
  protected readonly handles = new Map<number, HostDirectory | Open>();
  /** What each directory path named when it was last reached from its parent. */
  private readonly known = new Map<string, Identity>();

  /** `nextHandle` is the first number of the handles given out from now on. */
  constructor(private nextHandle: number, roots: readonly HostMountRoot[] = []) {
    for (const { handle, mount } of roots) {
      this.handles.set(handle, { kind: "directory", mount, path: mount.hostPath, identity: null });
    }
  }

  protected issue(entry: HostDirectory | Open): number {
    const handle = this.nextHandle++;
    this.handles.set(handle, entry);
    return handle;
  }

  protected entry(handle: number): HostDirectory | Open {
    const entry = this.handles.get(handle);
    if (entry === undefined) throw hostError("EBADF", `no file has the handle ${handle}`);
    return entry;
  }

  protected directory(handle: number): HostDirectory {
    const entry = this.entry(handle);
    if (entry.kind !== "directory") throw hostError("ENOTDIR", "the handle is not a directory");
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
  protected verified(directory: HostDirectory): fs.BigIntStats {
    const stat = fs.lstatSync(directory.path, { bigint: true });
    if (directory.identity !== null && !sameFile(stat, directory.identity)) {
      throw hostError("ENOENT", `the directory was replaced: ${directory.path}`);
    }
    return stat;
  }

  /** The native path of one entry of an open directory. */
  protected child(handle: number, name: string): string {
    const directory = this.directory(handle);
    if (directory.identity !== null) this.verified(directory);
    return this.join(directory.path, name);
  }

  protected join(directory: string, name: string): string {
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
  protected report(mount: HostMount, stat: fs.BigIntStats): StatResult {
    return { ...nativeStat(stat), uid: mount.uid ?? 0, gid: mount.gid ?? 0 };
  }

  /** Open one entry of a directory, which must be a directory itself. */
  openDirectory(directoryHandle: number, name: string): number {
    const parent = this.directory(directoryHandle);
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

  /** Open one entry of a directory as a file. The kernel appends itself. */
  protected openFile(directory: number, name: string, flags: number): { path: string; fd: number } {
    const path = this.child(directory, name);
    const native = translateOpenFlags((flags & ~OPEN_FLAGS.O_APPEND) | OPEN_FLAGS.O_NOFOLLOW);
    return { path, fd: fs.openSync(path, native, NATIVE_FILE_MODE) };
  }

  close(handle: number): number {
    const entry = this.entry(handle);
    this.handles.delete(handle);
    if (entry.kind === "directory") entry.cursor?.closeSync();
    return 0;
  }

  fstatat(directory: number, name: string, flags: number): StatResult {
    const stat = fs.lstatSync(this.child(directory, name), { bigint: true });
    // The kernel follows symlinks itself. One here appeared under its walk.
    if ((flags & AT_FLAGS.AT_SYMLINK_NOFOLLOW) === 0 && stat.isSymbolicLink()) {
      throw hostError("ELOOP", `the entry is a symbolic link: ${name}`);
    }
    return this.report(this.directory(directory).mount, stat);
  }

  /**
   * One native `lstat` per name: each is looked up in a directory this walk
   * just saw was not a symlink.
   */
  lstatComponents(directory: number, names: readonly string[]): ComponentWalk {
    let path = this.child(directory, ".");
    const { mount } = this.directory(directory);
    const stats: StatResult[] = [];
    let stopped: unknown;
    let holder: { path: string; identity: Identity } | undefined;
    let next: typeof holder;
    for (const name of names) {
      if (name === ".") throw hostError("EINVAL", "not a plain name: .");
      const candidate = this.join(path, name);
      let stat: fs.BigIntStats | undefined;
      try {
        // Programs look up many names that are not there, and a thrown error
        // records a stack each time.
        stat = fs.lstatSync(candidate, { bigint: true, throwIfNoEntry: false });
        if (stat === undefined) stopped = NO_ENTRY;
      } catch (error) {
        stopped = error;
      }
      if (stat === undefined) break;
      stats.push(this.report(mount, stat));
      holder = next;
      if (!stat.isDirectory()) break;
      path = candidate;
      next = { path, identity: this.remember(path, stat) };
    }
    const anchor = holder === undefined ? -1 : this.issue({ kind: "directory", mount, ...holder });
    return { stats, stopped, anchor };
  }

  readlinkat(directory: number, name: string): string {
    return fs.readlinkSync(this.child(directory, name), "utf8");
  }
}
