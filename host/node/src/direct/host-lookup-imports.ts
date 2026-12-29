// Host directories of an in-thread kernel: the kernel's host_* imports that
// find and change names in them and use files there, served in the process
// Worker.
//
// WHY here and not on the channel: a stat or a read of a host file is a few
// microseconds of work, and the round trip to the kernel Worker costs many
// times that. Programs do both all the time: a compiler tries every include
// directory, and each Homebrew command loads 500 files.
//
// WHY JavaScript: only the host can reach the native file system, and Node
// offers it to every Worker of its process (Implementation Language
// Contract). The kernel still owns the path: it asks for one plain name in a
// directory it holds, or a run of names with no symlink between them.
//
// A handle made here for a directory on the way to a name stays here: the
// kernel closes it before its syscall ends (`HostIO::host_open_step`). A
// file's handle comes from the table that all Workers share
// (vfs/host-file-table.ts), since the file outlives the call.

import * as fs from "node:fs";
import { hostFilePositionForNodeRead, hostFilePositionToSafeNumber } from "../../../src/file-offset";
import { OPEN_FLAGS, STRUCT_SIZE_WASM_STAT } from "../../../src/generated/abi";
import { encodeComponentWalk, encodeWasmStat, negErrno } from "../../../src/host-file-records";
import type { StatResult } from "../../../src/types";
import { HostFileTable, type OpenHostFile } from "../vfs/host-file-table";
import { HostChanges } from "../vfs/host-changes";
import { hostError, type HostMountRoot } from "../../../src/vfs/host-lookups";
import type { HostLookupImports, LentKernelMemory } from "../../../src/direct/direct-kernel-instance";

const EFAULT = -14;
const EINVAL = -22;
const EOVERFLOW = -75;
/** The kernel Worker must do it; nothing was done here. */
const ELSEWHERE = -38; // ENOSYS
/** The first handle made here: far above any the kernel Worker gives out. */
const FIRST_HANDLE = 2 ** 40;

class ProgramDirectories extends HostChanges {
  constructor(private readonly roots: readonly HostMountRoot[]) {
    super(FIRST_HANDLE, roots);
  }

  /** Open an entry as a file, or create it. Returns its handle. */
  openShared(files: HostFileTable, directory: number, name: string, flags: number, mode: number): number {
    // Before the open, which may create the file.
    if (files.room === undefined) return ELSEWHERE;
    const { mount } = this.directory(directory);
    const { fd } = this.openFile(directory, name, flags, mode);
    const handle = files.add(fd, this.roots.findIndex((root) => root.mount === mount), true);
    if (handle !== undefined) return handle;
    fs.closeSync(fd);
    throw hostError("EMFILE", "the descriptor's number is too high");
  }

  fchmod({ fd, mount }: OpenHostFile, mode: number): boolean {
    return this.changeFileMode(this.roots[mount]!.mount, fd, mode);
  }

  fstat({ fd, mount }: OpenHostFile): StatResult {
    return this.report(this.roots[mount]!.mount, fs.fstatSync(fd, { bigint: true }));
  }
}

function position(low: number, high: number): bigint {
  return (BigInt(high | 0) << 32n) | BigInt(low >>> 0);
}

export function hostLookupImports(
  kernel: LentKernelMemory,
  roots: readonly HostMountRoot[],
  openFiles?: SharedArrayBuffer,
): HostLookupImports {
  const directories = new ProgramDirectories(roots);
  const files = openFiles && new HostFileTable(openFiles);
  /** Reads go through it: it is not shared memory, which some file systems' reads refuse. */
  let staging = new Uint8Array(0);
  const decoder = new TextDecoder();
  const encoder = new TextEncoder();
  const statBytes = new Uint8Array(STRUCT_SIZE_WASM_STAT);
  const statView = new DataView(statBytes.buffer);
  /**
   * What `look` returns for the name at `pointer`, or the errno it failed
   * with. Nothing may be thrown into the kernel: it holds its lock.
   */
  const lookUp = (pointer: number, length: number, look: (name: string) => number): number => {
    try {
      const name = kernel.read(pointer, length);
      return name === undefined ? EFAULT : look(decoder.decode(name));
    } catch (error) {
      return negErrno(error);
    }
  };
  /** `lookUp` of a call that names two entries. */
  const lookUpTwo = (
    first: number, firstLength: number, second: number, secondLength: number,
    change: (first: string, second: string) => void,
  ): number => lookUp(first, firstLength, (one) => lookUp(second, secondLength, (two) => (change(one, two), 0)));
  /**
   * What `use` returns for an open file, or the errno it failed with. The
   * kernel Worker serves the files that the table lacks.
   */
  const withFile = (handle: bigint, use: (file: OpenHostFile) => number): number => {
    const file = files?.get(Number(handle));
    if (file === undefined) return ELSEWHERE;
    try {
      return use(file);
    } catch (error) {
      return negErrno(error);
    }
  };
  return {
    host_openat: (dir, name, nameLength, flags, mode) => BigInt(lookUp(name, nameLength, (entry) => {
      if ((flags & OPEN_FLAGS.O_DIRECTORY) !== 0) return directories.openDirectory(Number(dir), entry);
      if (files === undefined) return ELSEWHERE;
      return directories.openShared(files, Number(dir), entry, flags, mode);
    })),
    host_close: (handle) => {
      try {
        if (files?.get(Number(handle)) === undefined) return directories.close(Number(handle));
        const fd = files.close(Number(handle));
        if (fd !== undefined) fs.closeSync(fd);
        return 0;
      } catch (error) {
        return negErrno(error);
      }
    },
    host_pread: (handle, buffer, length, offsetLow, offsetHigh) => withFile(handle, ({ fd }) => {
      if (staging.length < length) staging = new Uint8Array(Math.max(length, 64 * 1024));
      const count = fs.readSync(fd, staging, 0, length, hostFilePositionForNodeRead(position(offsetLow, offsetHigh), length));
      return kernel.write(buffer, staging.subarray(0, count)) ? count : EFAULT;
    }),
    host_pwrite: (handle, buffer, length, offsetLow, offsetHigh) => withFile(handle, ({ fd }) => {
      const bytes = kernel.read(buffer, length);
      return bytes === undefined ? EFAULT
        : fs.writeSync(fd, bytes, 0, length, hostFilePositionToSafeNumber(position(offsetLow, offsetHigh)));
    }),
    host_fstat: (handle, stat) => withFile(handle, (file) => {
      encodeWasmStat(statView, directories.fstat(file));
      return kernel.write(stat, statBytes) ? 0 : EFAULT;
    }),
    host_fstatat: (dir, name, nameLength, flags, stat) => lookUp(name, nameLength, (entry) => {
      encodeWasmStat(statView, directories.fstatat(Number(dir), entry, flags));
      return kernel.write(stat, statBytes) ? 0 : EFAULT;
    }),
    host_lstat_components: (dir, names, namesLength, stats, statsLength, outcome) =>
      lookUp(names, namesLength, (joined) => {
        const capacity = Math.floor(statsLength / STRUCT_SIZE_WASM_STAT);
        const walk = directories.lstatComponents(Number(dir), joined.split("/").slice(0, capacity));
        const found = encodeComponentWalk(walk, capacity);
        return kernel.write(stats, found.stats) && kernel.write(outcome, found.outcome) ? found.count : EFAULT;
      }),
    host_readlinkat: (dir, name, nameLength, target, targetLength) => lookUp(name, nameLength, (entry) => {
      const bytes = encoder.encode(directories.readlinkat(Number(dir), entry)).subarray(0, targetLength);
      return kernel.write(target, bytes) ? bytes.length : EFAULT;
    }),
    host_mkdirat: (dir, name, nameLength, mode) =>
      lookUp(name, nameLength, (entry) => (directories.mkdirat(Number(dir), entry, mode), 0)),
    host_unlinkat: (dir, name, nameLength, flags) =>
      lookUp(name, nameLength, (entry) => (directories.unlinkat(Number(dir), entry, flags), 0)),
    host_renameat: (oldDir, oldName, oldLength, newDir, newName, newLength) =>
      lookUpTwo(oldName, oldLength, newName, newLength, (from, to) =>
        directories.renameat(Number(oldDir), from, Number(newDir), to)),
    host_linkat: (oldDir, oldName, oldLength, newDir, newName, newLength) =>
      lookUpTwo(oldName, oldLength, newName, newLength, (from, to) =>
        directories.linkat(Number(oldDir), from, Number(newDir), to)),
    host_symlinkat: (target, targetLength, dir, name, nameLength) =>
      lookUpTwo(target, targetLength, name, nameLength, (text, entry) =>
        directories.symlinkat(text, Number(dir), entry)),
    // 0 when the native file system recorded the time of the change, else 1.
    host_fchmodat: (dir, name, nameLength, mode) =>
      lookUp(name, nameLength, (entry) => directories.fchmodat(Number(dir), entry, mode) ? 0 : 1),
    host_fchmod: (handle, mode) => withFile(handle, (file) => directories.fchmod(file, mode) ? 0 : 1),
    host_utimensat: (dir, name, nameLength, atimeSec, atimeNsec, mtimeSec, mtimeNsec) =>
      lookUp(name, nameLength, (entry) => (directories.utimensatAt(
        Number(dir), entry, Number(atimeSec), Number(atimeNsec), Number(mtimeSec), Number(mtimeNsec)), 0)),
    host_ftruncate: (handle, length) => withFile(handle, ({ fd }) => {
      if (length < 0n) return EINVAL;
      if (length > BigInt(Number.MAX_SAFE_INTEGER)) return EOVERFLOW;
      return fs.ftruncateSync(fd, Number(length)), 0;
    }),
  };
}
