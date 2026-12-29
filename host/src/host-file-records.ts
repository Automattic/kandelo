// What the host reports to the kernel about its files: errno values and the
// stat records of crates/shared.
//
// WHY its own module: the kernel Worker writes these for a call on the
// channel, and a process Worker's in-thread kernel for one it runs itself
// (direct/host-lookup-imports.ts). kernel.ts is not in the process Worker's
// bundle, whose every byte costs memory in each process.

import {
  STRUCT_SIZE_WASM_STAT,
  STRUCT_SIZE_WASM_STATFS,
  WASM_STAT_BLKSIZE_OFFSET,
  WASM_STAT_BLKSIZE_UNKNOWN,
  WASM_STAT_BLOCKS_OFFSET,
  WASM_STAT_BLOCKS_UNKNOWN,
  WASM_STAT_RDEV_OFFSET,
} from "./generated/abi";
import type { ComponentWalk, StatfsResult, StatResult } from "./types";

/** Names of errors, as Node gives them in `code`, and their negative errno values. */
export const NEG_ERRNO_BY_NAME: Readonly<Record<string, number>> = {
  EPERM: -1,
  ENOENT: -2,
  ESRCH: -3,
  EINTR: -4,
  EIO: -5,
  ENXIO: -6,
  E2BIG: -7,
  ENOEXEC: -8,
  EBADF: -9,
  ECHILD: -10,
  EAGAIN: -11,
  EWOULDBLOCK: -11,
  ENOMEM: -12,
  EACCES: -13,
  EFAULT: -14,
  EBUSY: -16,
  EEXIST: -17,
  EXDEV: -18,
  ENODEV: -19,
  ENOTDIR: -20,
  EISDIR: -21,
  EINVAL: -22,
  ENFILE: -23,
  EMFILE: -24,
  ENOTTY: -25,
  ETXTBSY: -26,
  EFBIG: -27,
  ENOSPC: -28,
  // Kandelo has no quotas of its own: none left is no space left.
  EDQUOT: -28,
  ESPIPE: -29,
  EROFS: -30,
  EMLINK: -31,
  EPIPE: -32,
  ERANGE: -34,
  EDEADLK: -35,
  ENAMETOOLONG: -36,
  ENOSYS: -38,
  ENOTEMPTY: -39,
  ELOOP: -40,
  ENOMSG: -42,
  EIDRM: -43,
  ENODATA: -61,
  EOVERFLOW: -75,
  ENOTSOCK: -88,
  EDESTADDRREQ: -89,
  EMSGSIZE: -90,
  EPROTOTYPE: -91,
  ENOPROTOOPT: -92,
  EPROTONOSUPPORT: -93,
  EOPNOTSUPP: -95,
  ENOTSUP: -95,
  EAFNOSUPPORT: -97,
  EADDRINUSE: -98,
  EADDRNOTAVAIL: -99,
  ENETUNREACH: -101,
  ECONNABORTED: -103,
  ECONNRESET: -104,
  EISCONN: -106,
  ENOTCONN: -107,
  ESHUTDOWN: -108,
  ETIMEDOUT: -110,
  ECONNREFUSED: -111,
  EALREADY: -114,
  EINPROGRESS: -115,
};

/** What a browser's storage throws. Firefox has an exception of its own for a full device. */
const NEG_ERRNO_BY_EXCEPTION: Readonly<Record<string, number>> = {
  QuotaExceededError: -28,
  NS_ERROR_FILE_NO_DEVICE_SPACE: -28,
  NotFoundError: -2,
};

/**
 * The negative errno value of a failure, -EIO for one that says nothing.
 *
 * WHY a numeric `code` is not looked at: a `DOMException` has a number there
 * that is no errno. A full browser storage would be `EINVAL`.
 */
export function negErrno(err: unknown): number {
  if (err && typeof err === "object" && "code" in err) {
    const { code } = err;
    if (typeof code === "string") {
      const mapped = NEG_ERRNO_BY_NAME[code];
      if (mapped !== undefined) return mapped;
    }
  }
  if (err && typeof err === "object" && "errno" in err) {
    const errno = (err as { errno: unknown }).errno;
    if (typeof errno === "number" && Number.isInteger(errno) && errno !== 0) {
      return errno < 0 ? errno : -errno;
    }
  }
  if (err && typeof err === "object" && "name" in err && typeof err.name === "string") {
    const mapped = NEG_ERRNO_BY_EXCEPTION[err.name];
    if (mapped !== undefined) return mapped;
  }
  // A plain Error whose message begins with the name of an errno.
  if (err instanceof Error) {
    const name = /^([A-Z][A-Z0-9_]*)\b/.exec(err.message)?.[1];
    if (name !== undefined) {
      const mapped = NEG_ERRNO_BY_NAME[name];
      if (mapped !== undefined) return mapped;
    }
  }
  return -5; // EIO
}

const MAX_U64 = (1n << 64n) - 1n;

function exactU64(value: number | bigint, field: string): bigint {
  if (typeof value === "bigint") {
    if (value >= 0n && value <= MAX_U64) return value;
  } else if (Number.isSafeInteger(value) && value >= 0) {
    return BigInt(value);
  }
  const error = new Error(
    `EOVERFLOW: ${field} is not exactly representable as an unsigned 64-bit value`,
  ) as Error & { code: string };
  error.code = "EOVERFLOW";
  throw error;
}

/** Encode `stat` as the kernel-host stat record at `offset` in `dv`. */
export function encodeWasmStat(dv: DataView, stat: StatResult, offset = 0): void {
  dv.setBigUint64(offset + 0, exactU64(stat.dev, "st_dev"), true);
  dv.setBigUint64(offset + 8, exactU64(stat.ino, "st_ino"), true);
  dv.setUint32(offset + 16, stat.mode, true);
  dv.setUint32(offset + 20, stat.nlink, true);
  dv.setUint32(offset + 24, stat.uid, true);
  dv.setUint32(offset + 28, stat.gid, true);
  dv.setBigUint64(offset + 32, BigInt(stat.size), true);

  const writeTimestamp = (field: number, milliseconds: number) => {
    const seconds = Math.floor(milliseconds / 1000);
    const nanoseconds = Math.floor((milliseconds - seconds * 1000) * 1_000_000);
    dv.setBigInt64(offset + field, BigInt(seconds), true);
    dv.setUint32(offset + field + 8, nanoseconds, true);
  };
  writeTimestamp(40, stat.atimeMs);
  writeTimestamp(56, stat.mtimeMs);
  writeTimestamp(72, stat.ctimeMs);
  dv.setBigUint64(offset + WASM_STAT_RDEV_OFFSET, exactU64(stat.rdev ?? 0n, "st_rdev"), true);
  dv.setUint32(offset + WASM_STAT_BLKSIZE_OFFSET, stat.blksize ?? WASM_STAT_BLKSIZE_UNKNOWN, true);
  dv.setBigUint64(offset + WASM_STAT_BLOCKS_OFFSET,
    exactU64(stat.blocks ?? WASM_STAT_BLOCKS_UNKNOWN, "st_blocks"), true);
}

/** The kernel-host record of a file system. What a backend cannot say is 0. */
export function encodeWasmStatfs(statfs: StatfsResult): Uint8Array {
  const bytes = new Uint8Array(STRUCT_SIZE_WASM_STATFS);
  const view = new DataView(bytes.buffer);
  const whole = (value: number): number => Number.isFinite(value) ? Math.max(0, Math.floor(value)) : 0;
  const u32 = (at: number, value: number): void => view.setUint32(at, whole(value), true);
  const u64 = (at: number, value: number): void =>
    view.setBigUint64(at, BigInt(Math.min(whole(value), Number.MAX_SAFE_INTEGER)), true);
  u32(0, statfs.type);
  u32(4, statfs.bsize);
  u64(8, statfs.blocks);
  u64(16, statfs.bfree);
  u64(24, statfs.bavail);
  u64(32, statfs.files);
  u64(40, statfs.ffree);
  u64(48, statfs.fsid);
  u32(56, statfs.namelen);
  u32(60, statfs.frsize);
  u32(64, statfs.flags);
  return bytes;
}

/** `host_lstat_components` outcome: anchor i64, stopping errno i32, 4 reserved bytes. */
export const HOST_COMPONENT_WALK_OUTCOME_SIZE = 16;

/** Encode what `host_lstat_components` reports, for at most `capacity` names. */
export function encodeComponentWalk(
  walk: ComponentWalk,
  capacity: number,
): { count: number; stats: Uint8Array; outcome: Uint8Array } {
  const count = Math.min(walk.stats.length, capacity);
  const stats = new Uint8Array(count * STRUCT_SIZE_WASM_STAT);
  const view = new DataView(stats.buffer);
  for (let index = 0; index < count; index++) {
    encodeWasmStat(view, walk.stats[index]!, index * STRUCT_SIZE_WASM_STAT);
  }
  const outcome = new Uint8Array(HOST_COMPONENT_WALK_OUTCOME_SIZE);
  const outcomeView = new DataView(outcome.buffer);
  outcomeView.setBigInt64(0, BigInt(walk.anchor), true);
  outcomeView.setInt32(8, walk.stopped === undefined ? 0 : -negErrno(walk.stopped), true);
  return { count, stats, outcome };
}
