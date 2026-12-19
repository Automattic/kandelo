import {
  chmodSync,
  fchmodSync,
  fstatSync,
  lstatSync,
  lutimesSync,
  statSync,
  utimesSync,
  type BigIntStats,
} from "node:fs";
import { join } from "node:path";
import { ACCESS_MODES, FILE_MODES } from "../generated/abi";
import type { StatResult } from "../types";

const MODE_CHANGE_MASK = FILE_MODES.S_MODE_BITS;
const UID_GID_UNCHANGED = 0xffffffff;
const SET_ID_BITS = FILE_MODES.S_ISUID | FILE_MODES.S_ISGID;
const EXECUTE_BITS =
  FILE_MODES.S_IXUSR | FILE_MODES.S_IXGRP | FILE_MODES.S_IXOTH;
const READABLE_BITS =
  FILE_MODES.S_IRUSR | FILE_MODES.S_IRGRP | FILE_MODES.S_IROTH;
const WRITABLE_BITS =
  FILE_MODES.S_IWUSR | FILE_MODES.S_IWGRP | FILE_MODES.S_IWOTH;
const MAX_SAFE_INTEGER = BigInt(Number.MAX_SAFE_INTEGER);
const MIN_SAFE_INTEGER = BigInt(Number.MIN_SAFE_INTEGER);
const NANOSECONDS_PER_MILLISECOND = 1_000_000n;
const UTIME_NOW = 0x3fffffff;
const UTIME_OMIT = 0x3ffffffe;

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
const S_IFREG = FILE_MODES.S_IFREG;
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

export function modeAfterRegularFileMutation(
  mode: number,
  kind: "content" | "ownership",
): number {
  if ((mode & S_IFMT) !== S_IFREG) return mode;
  // WHY: Kandelo has no System V mandatory-locking interpretation for a
  // non-executable S_ISGID bit. POSIX permits clearing both bits after content
  // mutation, so both audited mutation kinds deliberately share one policy.
  switch (kind) {
    case "content":
    case "ownership":
      return mode & ~SET_ID_BITS;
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
 *     that also never reaches this overlay, so the intent is invisible here.
 *
 * This is a host-platform boundary, not a POSIX gap in the kernel: Windows ACLs
 * don't map to POSIX bits, so the kernel can't enforce them anyway. Represent
 * host-backed entries as world-accessible — `0o777` directories, `0o666` files
 * — so a privilege-dropped guest can both traverse and write the sandbox it was
 * given, while still honoring the one attribute Windows does expose by mapping
 * read-only entries to `0o555`/`0o444`. Type bits come from the native mode, and
 * a genuine host-level read-only file still fails its write at the native fs
 * layer. Guest `chmod`/`chown` continue to override through the overlay.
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
  /** Read the entry's native status. */
  stat(): BigIntStats;
}

/** Native access to the entry at `nativePath`, following a final symlink. */
export function pathAccess(nativePath: string): NativeStatusAccess {
  return {
    chmod: nativeMode => chmodSync(nativePath, nativeMode),
    stat: () => statSync(nativePath, { bigint: true }),
  };
}

/** Native access to the entry open as `fd`. */
export function descriptorAccess(fd: number): NativeStatusAccess {
  return {
    chmod: nativeMode => fchmodSync(fd, nativeMode),
    stat: () => fstatSync(fd, { bigint: true }),
  };
}

/**
 * Have the host file system record a status change of the entry `s`
 * describes, without changing the entry, and return its status afterward.
 *
 * WHY: a guest chmod or chown lives only in the metadata overlay, but it
 * still changes the file's ctime. The host file system stamps mtime and
 * atime with its own clock, often to the nanosecond; `Date.now()` is a
 * different clock, truncated to the millisecond. A ctime from `Date.now()`
 * can land before the mtime of a file created earlier, which no Unix shows:
 * macOS, Linux and the BSDs stamp every timestamp from one clock. A native
 * chmod to the entry's own permission bits changes nothing but its ctime,
 * which the host file system then stamps from that clock.
 *
 * Returns undefined, leaving the caller to stamp the change itself, where
 * that chmod could change more than the ctime or doesn't stamp it: a
 * symlink (Linux has no lchmod; a chmod would reach the target), an entry
 * with a set-ID bit (an unprivileged chmod can clear S_ISGID), a Windows
 * host, or a chmod the host refuses.
 */
export function stampNativeStatusChange(
  s: BigIntStats,
  native: NativeStatusAccess,
): BigIntStats | undefined {
  const nativeMode = checkedNumber(s.mode, "st_mode");
  if (
    SYNTHESIZE_POSIX_MODE ||
    (nativeMode & S_IFMT) === S_IFLNK ||
    (nativeMode & SET_ID_BITS) !== 0
  ) {
    return undefined;
  }
  try {
    native.chmod(nativeMode & 0o7777);
    return native.stat();
  } catch {
    return undefined;
  }
}

interface VirtualMetadata {
  mode?: number;
  uid?: number;
  gid?: number;
  atimeMs?: number;
  mtimeMs?: number;
  nativeAtimeMs?: number;
  nativeMtimeMs?: number;
  nativeCtimeMs?: number;
  ctimeMs?: number;
}

/**
 * Metadata overlay for Node-backed files.
 *
 * The host filesystem stores bytes and directory entries, but guest chmod/chown
 * must not mutate native permission or ownership bits. Entries are keyed by the
 * native dev/ino pair so path and fd operations observe the same virtual inode.
 */
export class NativeMetadataOverlay {
  private readonly entries = new Map<string, VirtualMetadata>();

  constructor(
    private readonly defaultUid = 0,
    private readonly defaultGid = 0,
  ) {}

  toStatResult(s: BigIntStats): StatResult {
    const nativeAtimeMs = checkedMilliseconds(s.atimeNs, "st_atime");
    const nativeMtimeMs = checkedMilliseconds(s.mtimeNs, "st_mtime");
    const nativeCtimeMs = checkedMilliseconds(s.ctimeNs, "st_ctime");
    const metadata = this.entries.get(this.key(s));
    if (metadata !== undefined) {
      this.reconcileNativeTimes(
        metadata,
        nativeAtimeMs,
        nativeMtimeMs,
        nativeCtimeMs,
      );
    }
    const nativeMode = checkedNumber(s.mode, "st_mode");
    // On hosts that don't expose POSIX permission bits (Windows), replace the
    // native permission bits with synthesized ones so a privilege-dropped guest
    // can traverse and write host-backed mounts. Type bits are untouched, and a
    // guest chmod (metadata.mode) still wins.
    const baseMode = SYNTHESIZE_POSIX_MODE
      ? synthesizePosixMode(nativeMode)
      : nativeMode;
    return {
      dev: s.dev,
      ino: s.ino,
      mode: metadata?.mode === undefined
        ? baseMode
        : (baseMode & ~MODE_CHANGE_MASK) | (metadata.mode & MODE_CHANGE_MASK),
      nlink: checkedNumber(s.nlink, "st_nlink"),
      uid: metadata?.uid ?? this.defaultUid,
      gid: metadata?.gid ?? this.defaultGid,
      size: checkedNumber(s.size, "st_size"),
      rdev: s.rdev,
      blksize: s.blksize === undefined ? undefined : checkedNumber(s.blksize, "st_blksize"),
      blocks: s.blocks,
      atimeMs: metadata?.atimeMs ?? nativeAtimeMs,
      mtimeMs: metadata?.mtimeMs ?? nativeMtimeMs,
      ctimeMs: metadata?.ctimeMs === undefined
        ? nativeCtimeMs
        : Math.max(metadata.ctimeMs, nativeCtimeMs),
    };
  }

  /**
   * Record a guest chmod. `changed` is the entry's native status once the
   * host file system has recorded the change (see `stampNativeStatusChange`):
   * for a file the guest just created, its status at creation. Without it,
   * the change is stamped with `Date.now()`.
   */
  chmod(s: BigIntStats, mode: number, changed?: BigIntStats): void {
    const metadata = this.metadataFor(s);
    metadata.mode = mode & MODE_CHANGE_MASK;
    this.recordStatusChange(metadata, changed);
  }

  /** Record a guest chown. `changed` is as for `chmod`. */
  chown(s: BigIntStats, uid: number, gid: number, changed?: BigIntStats): void {
    const metadata = this.metadataFor(s);
    if (uid !== UID_GID_UNCHANGED) metadata.uid = uid;
    if (gid !== UID_GID_UNCHANGED) metadata.gid = gid;
    const mode = this.modeFor(s, metadata);
    const nextMode = modeAfterRegularFileMutation(mode, "ownership");
    if (nextMode !== mode) {
      metadata.mode = nextMode & MODE_CHANGE_MASK;
    }
    this.recordStatusChange(metadata, changed);
  }

  utimensat(
    nativePath: string,
    atimeSec: number,
    atimeNsec: number,
    mtimeSec: number,
    mtimeNsec: number,
    noFollow = false,
  ): void {
    if (atimeNsec === UTIME_OMIT && mtimeNsec === UTIME_OMIT) return;

    const statPath = noFollow ? lstatSync : statSync;
    const before = statPath(nativePath, { bigint: true });
    const current = this.toStatResult(before);
    const nowMs = Date.now();
    const timestampMs = (seconds: number, nanos: number, currentMs: number) => {
      if (nanos === UTIME_OMIT) return currentMs;
      if (nanos === UTIME_NOW) return nowMs;
      return seconds * 1000 + Math.floor(nanos / 1_000_000);
    };
    const atimeMs = timestampMs(atimeSec, atimeNsec, current.atimeMs);
    const mtimeMs = timestampMs(mtimeSec, mtimeNsec, current.mtimeMs);
    // Node interprets negative numeric seconds as its current-time sentinel.
    // The string form accepts explicit seconds with either sign.
    const nativeTime = (milliseconds: number) =>
      milliseconds < 0 ? String(milliseconds / 1000) : milliseconds / 1000;
    const setTimes = noFollow ? lutimesSync : utimesSync;
    setTimes(nativePath, nativeTime(atimeMs), nativeTime(mtimeMs));

    const nativeAfter = statPath(nativePath, { bigint: true });
    const nativeAtimeMs = checkedMilliseconds(nativeAfter.atimeNs, "st_atime");
    const nativeMtimeMs = checkedMilliseconds(nativeAfter.mtimeNs, "st_mtime");
    const nativeCtimeMs = checkedMilliseconds(nativeAfter.ctimeNs, "st_ctime");
    const metadata = this.metadataFor(before);
    metadata.atimeMs = atimeMs;
    metadata.mtimeMs = mtimeMs;
    metadata.nativeAtimeMs = nativeAtimeMs;
    metadata.nativeMtimeMs = nativeMtimeMs;
    metadata.nativeCtimeMs = nativeCtimeMs;
    metadata.ctimeMs = Math.max(metadata.ctimeMs ?? 0, nativeCtimeMs);
  }

  noteNativeContentChange(s: BigIntStats): void {
    this.prepareNativeContentChange(s)();
  }

  /**
   * Finish every fallible identity/mode allocation before native bytes change.
   * The returned synchronous commit only mutates an already-owned metadata
   * object, so an open/ftruncate failure can leave guest mode untouched.
   */
  prepareNativeContentChange(s: BigIntStats): () => void {
    let metadata = this.entries.get(this.key(s));
    const mode = this.modeFor(s, metadata);
    const nextMode = modeAfterRegularFileMutation(mode, "content");
    if (metadata === undefined && nextMode === mode) return () => {};
    metadata ??= this.metadataFor(s);
    return () => {
      if (nextMode !== mode) metadata.mode = nextMode & MODE_CHANGE_MASK;
      this.clearTimeOverrides(metadata);
    };
  }

  forget(s: BigIntStats): void {
    this.entries.delete(this.key(s));
  }

  access(s: BigIntStats, amode: number): void {
    const mode = this.toStatResult(s).mode;
    if (
      (amode & ACCESS_MODES.R_OK) !== 0 &&
      (mode & READABLE_BITS) === 0
    ) {
      throw new Error("EACCES");
    }
    if (
      (amode & ACCESS_MODES.W_OK) !== 0 &&
      (mode & WRITABLE_BITS) === 0
    ) {
      throw new Error("EACCES");
    }
    if (
      (amode & ACCESS_MODES.X_OK) !== 0 &&
      (mode & EXECUTE_BITS) === 0
    ) {
      throw new Error("EACCES");
    }
  }

  private metadataFor(s: BigIntStats): VirtualMetadata {
    const key = this.key(s);
    let metadata = this.entries.get(key);
    if (metadata === undefined) {
      metadata = {};
      this.entries.set(key, metadata);
    }
    return metadata;
  }

  private modeFor(s: BigIntStats, metadata?: VirtualMetadata): number {
    const nativeMode = checkedNumber(s.mode, "st_mode");
    if (metadata?.mode === undefined) return nativeMode;
    return (nativeMode & ~MODE_CHANGE_MASK) |
      (metadata.mode & MODE_CHANGE_MASK);
  }

  private reconcileNativeTimes(
    metadata: VirtualMetadata,
    nativeAtimeMs: number,
    nativeMtimeMs: number,
    nativeCtimeMs: number,
  ): void {
    if (metadata.nativeCtimeMs === undefined) return;

    const nativeMetadataChanged = nativeCtimeMs !== metadata.nativeCtimeMs;
    if (
      nativeMetadataChanged ||
      (metadata.nativeAtimeMs !== undefined && nativeAtimeMs !== metadata.nativeAtimeMs)
    ) {
      delete metadata.atimeMs;
      delete metadata.nativeAtimeMs;
    }
    if (
      nativeMetadataChanged ||
      (metadata.nativeMtimeMs !== undefined && nativeMtimeMs !== metadata.nativeMtimeMs)
    ) {
      delete metadata.mtimeMs;
      delete metadata.nativeMtimeMs;
    }

    if (metadata.atimeMs === undefined && metadata.mtimeMs === undefined) {
      delete metadata.nativeCtimeMs;
    }
  }

  private recordStatusChange(
    metadata: VirtualMetadata,
    changed: BigIntStats | undefined,
  ): void {
    if (changed === undefined) {
      metadata.ctimeMs = Date.now();
      return;
    }
    // The native ctime is the change time now. It moved for this change, not
    // for another native writer, so time overrides from utimensat still hold.
    if (metadata.nativeCtimeMs !== undefined) {
      metadata.nativeCtimeMs = checkedMilliseconds(changed.ctimeNs, "st_ctime");
    }
  }

  private clearTimeOverrides(metadata: VirtualMetadata): void {
    delete metadata.atimeMs;
    delete metadata.mtimeMs;
    delete metadata.nativeAtimeMs;
    delete metadata.nativeMtimeMs;
    delete metadata.nativeCtimeMs;
  }

  private key(s: BigIntStats): string {
    return `${s.dev}:${s.ino}`;
  }
}
