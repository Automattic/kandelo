import {
  chmodSync,
  fchmodSync,
  lstatSync,
  lutimesSync,
  utimesSync,
  type BigIntStats,
} from "node:fs";
import { join } from "node:path";
import { FILE_MODES } from "../generated/abi";
import type { StatResult } from "../types";

const SET_ID_BITS = FILE_MODES.S_ISUID | FILE_MODES.S_ISGID;
const MAX_SAFE_INTEGER = BigInt(Number.MAX_SAFE_INTEGER);
const MIN_SAFE_INTEGER = BigInt(Number.MIN_SAFE_INTEGER);
const NANOSECONDS_PER_MILLISECOND = 1_000_000n;

function overflow(field: string): Error & { code: string } {
  const error = new Error(
    `EOVERFLOW: ${field} is not exactly representable as a JavaScript number`,
  ) as Error & { code: string };
  error.code = "EOVERFLOW";
  return error;
}

function checkedNumber(value: bigint, field: string): number {
  if (value < MIN_SAFE_INTEGER || value > MAX_SAFE_INTEGER) {
    throw overflow(field);
  }
  return Number(value);
}

function checkedMilliseconds(valueNs: bigint, field: string): number {
  const wholeMilliseconds = valueNs / NANOSECONDS_PER_MILLISECOND;
  if (
    wholeMilliseconds < MIN_SAFE_INTEGER ||
    wholeMilliseconds > MAX_SAFE_INTEGER
  ) {
    throw overflow(field);
  }
  const fractionalMilliseconds = valueNs % NANOSECONDS_PER_MILLISECOND;
  return Number(wholeMilliseconds) + Number(fractionalMilliseconds) / 1_000_000;
}

const S_IFMT = FILE_MODES.S_IFMT;
const S_IFDIR = FILE_MODES.S_IFDIR;
const S_IFLNK = FILE_MODES.S_IFLNK;

/**
 * The native inode of a directory entry, for `d_ino`. Node's `Dirent` has no
 * inode, so read it the way `lstat` will: the entry itself, not a symlink's
 * target. An entry removed since the directory was read reports 0, which
 * readers treat as the deleted entry it now is.
 */
export function nativeEntryInode(directory: string, name: string): bigint {
  try {
    return lstatSync(join(directory, name), { bigint: true }).ino;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return 0n;
    throw error;
  }
}

/**
 * Windows has no POSIX permission model: `fs.statSync` reports every entry as
 * `0o666` (writable) or `0o444` (read-only), with no owner/group/other split
 * and no execute/search bit on directories, and `chmod` cannot set an execute
 * bit on a directory or otherwise express POSIX bits. Two things break for a
 * guest process that drops privileges (e.g. a php-fpm worker running as a
 * non-root uid):
 *
 *   - Directory lookup enforces `X_OK` on every path component, so with no
 *     search bit the worker can't traverse any host-backed directory.
 *   - The worker often has to *write* into the mount (WordPress writes its
 *     SQLite database, uploads, and cache under the mounted tree). Hosts grant
 *     this by `chmod`-ing those directories world-writable — a no-op on Windows
 *     that never reaches the kernel either, so the intent is invisible to it.
 *
 * This is a host-platform boundary, not a POSIX gap in the kernel: Windows ACLs
 * don't map to POSIX bits, so the kernel can't enforce them anyway. Represent
 * host-backed entries as world-accessible — `0o777` directories, `0o666` files
 * — so a privilege-dropped guest can both traverse and write the sandbox it was
 * given, while still honoring the one attribute Windows does expose by mapping
 * read-only entries to `0o555`/`0o444`. Type bits come from the native mode, and
 * a genuine host-level read-only file still fails its write at the native fs
 * layer. A guest `chmod` or `chown` still overrides what this reports.
 */
// `typeof process` rather than a bare `process.platform`: if a browser bundle
// ever reaches this module (it sits under `vfs/host-fs`, which the `vfs`
// barrel re-exports), `process` is not defined there and a top-level read
// would throw `ReferenceError` during module evaluation, killing the worker
// before the kernel boots. `false` is also the honest answer there: a browser
// host has no native filesystem whose Windows ACLs would need synthesizing.
const SYNTHESIZE_POSIX_MODE =
  typeof process !== "undefined" && process.platform === "win32";

export function synthesizePosixMode(nativeMode: number): number {
  const type = nativeMode & S_IFMT;
  // Node sets the owner-write bit (0o200) only when the entry is not
  // read-only; use it to carry the read-only attribute across.
  const writable = (nativeMode & 0o200) !== 0;
  let perms: number;
  if (type === S_IFDIR) perms = writable ? 0o777 : 0o555;
  else if (type === S_IFLNK) perms = 0o777;
  else perms = writable ? 0o666 : 0o444;
  return type | perms;
}

/** Native access to an entry, for recording a status change on it. */
export interface NativeStatusAccess {
  /** Set the entry's native permission bits. */
  chmod(nativeMode: number): void;
}

/** Native access to the entry at `nativePath`, following a final symlink. */
export function pathAccess(nativePath: string): NativeStatusAccess {
  return {
    chmod: nativeMode => chmodSync(nativePath, nativeMode),
  };
}

/** Native access to the entry open as `fd`. */
export function descriptorAccess(fd: number): NativeStatusAccess {
  return {
    chmod: nativeMode => fchmodSync(fd, nativeMode),
  };
}

/**
 * Have the host file system record a status change of the entry `s`
 * describes, without changing the entry. Returns whether it did.
 *
 * WHY: a guest chmod or chown lives only in the kernel, but it still changes
 * the file's ctime. The host file system stamps mtime and atime with its own
 * clock, often to the nanosecond; the kernel's clock is another one. A ctime
 * from it can land before the mtime of a file created earlier, which no Unix
 * shows: macOS, Linux and the BSDs stamp every timestamp from one clock. A
 * native chmod to the entry's own permission bits changes nothing but its
 * ctime, which the host file system then stamps from that clock.
 *
 * Returns false, leaving the kernel to stamp the change, where that chmod
 * could change more than the ctime or doesn't stamp it: a symlink (Linux has
 * no lchmod; a chmod would reach the target), an entry with a set-ID bit (an
 * unprivileged chmod can clear S_ISGID), a Windows host, or a chmod the host
 * refuses.
 */
export function stampNativeStatusChange(s: BigIntStats, native: NativeStatusAccess): boolean {
  const nativeMode = checkedNumber(s.mode, "st_mode");
  if (
    SYNTHESIZE_POSIX_MODE ||
    (nativeMode & S_IFMT) === S_IFLNK ||
    (nativeMode & SET_ID_BITS) !== 0
  ) {
    return false;
  }
  try {
    native.chmod(nativeMode & 0o7777);
    return true;
  } catch {
    return false;
  }
}

/** A native status in the form the kernel reads, with the native owner. */
export function nativeStat(s: BigIntStats): StatResult {
  const mode = checkedNumber(s.mode, "st_mode");
  return {
    dev: s.dev,
    ino: s.ino,
    // Hosts without POSIX permission bits get ones that let a guest that
    // dropped its privileges use the mount.
    mode: SYNTHESIZE_POSIX_MODE ? synthesizePosixMode(mode) : mode,
    nlink: checkedNumber(s.nlink, "st_nlink"),
    uid: Number(s.uid),
    gid: Number(s.gid),
    size: checkedNumber(s.size, "st_size"),
    rdev: s.rdev,
    blksize: s.blksize === undefined ? undefined : checkedNumber(s.blksize, "st_blksize"),
    blocks: s.blocks,
    atimeMs: checkedMilliseconds(s.atimeNs, "st_atime"),
    mtimeMs: checkedMilliseconds(s.mtimeNs, "st_mtime"),
    ctimeMs: checkedMilliseconds(s.ctimeNs, "st_ctime"),
  };
}

/** Set both times of the entry at `nativePath`, as exactly as Node can. */
export function setNativeTimes(
  nativePath: string,
  atimeSec: number,
  atimeNsec: number,
  mtimeSec: number,
  mtimeNsec: number,
  noFollow: boolean,
): void {
  // Node reads a negative number as the present time. The string form takes
  // explicit seconds with either sign.
  const native = (seconds: number, nanoseconds: number) => {
    const time = seconds + Math.floor(nanoseconds / 1_000_000) / 1000;
    return time < 0 ? String(time) : time;
  };
  const setTimes = noFollow ? lutimesSync : utimesSync;
  setTimes(nativePath, native(atimeSec, atimeNsec), native(mtimeSec, mtimeNsec));
}
